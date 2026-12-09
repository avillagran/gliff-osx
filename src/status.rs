//! Shared live server status used by the SSH server, the macOS menu bar tray,
//! and the `ssh <mac> status` diagnostic command.

use std::future::Future;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gliff_cua::{CuaConfig, CuaManager};

/// High-level lifecycle state of the embedded SSH server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    Starting,
    Listening,
    Error(String),
}

/// Metadata for one currently connected Gliff remote desktop session.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ActiveSession {
    pub id: u64,
    pub peer: String,
    pub user: String,
    pub output: String,
    pub started_at: Instant,
}

/// Immutable snapshot read by the macOS menu bar tray and status reporter.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct StatusSnapshot {
    pub listen_addr: String,
    pub state: ServerState,
    pub sessions: Vec<ActiveSession>,
    pub data_dir: PathBuf,
    pub log_path: Option<PathBuf>,
}

struct Inner {
    listen_addr: Mutex<String>,
    state: Mutex<ServerState>,
    sessions: Mutex<Vec<ActiveSession>>,
    next_session_id: AtomicU64,
    data_dir: PathBuf,
    log_path: Option<PathBuf>,
    cua: CuaManager,
    /// The SSH server's Tokio runtime, registered when the server starts.
    runtime: OnceLock<tokio::runtime::Handle>,
}

/// Thread-safe handle to the live `gliff-osx` server state.
#[derive(Clone)]
pub struct ServerStatus {
    inner: Arc<Inner>,
}

impl ServerStatus {
    pub fn new(
        listen_addr: String,
        data_dir: PathBuf,
        log_path: Option<PathBuf>,
        cua: CuaManager,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                listen_addr: Mutex::new(listen_addr),
                state: Mutex::new(ServerState::Starting),
                sessions: Mutex::new(Vec::new()),
                next_session_id: AtomicU64::new(1),
                data_dir,
                log_path,
                cua,
                runtime: OnceLock::new(),
            }),
        }
    }

    pub fn set_listening(&self, bound_addr: String) {
        *self
            .inner
            .listen_addr
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = bound_addr;
        *self.inner.state.lock().unwrap_or_else(|e| e.into_inner()) = ServerState::Listening;
        crate::tray::notify_status_changed(self);
    }

    #[allow(dead_code)]
    pub fn set_error(&self, msg: String) {
        *self.inner.state.lock().unwrap_or_else(|e| e.into_inner()) = ServerState::Error(msg);
        crate::tray::notify_status_changed(self);
    }

    pub fn register_session(&self, peer: String, user: String, output: String) -> SessionGuard {
        let id = self.inner.next_session_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut list = self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            list.push(ActiveSession {
                id,
                peer,
                user,
                output,
                started_at: Instant::now(),
            });
        }
        crate::tray::notify_status_changed(self);
        SessionGuard {
            status: self.clone(),
            id,
        }
    }

    pub fn active_session_count(&self) -> usize {
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    #[allow(dead_code)]
    pub fn snapshot(&self) -> StatusSnapshot {
        StatusSnapshot {
            listen_addr: self
                .inner
                .listen_addr
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            state: self
                .inner
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            sessions: self
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            data_dir: self.inner.data_dir.clone(),
            log_path: self.inner.log_path.clone(),
        }
    }

    /// The CUA manager shared by the SSH server and the menu bar tray, so a
    /// tray toggle or kill switch acts on the very sessions SSH is bridging.
    pub fn cua(&self) -> &CuaManager {
        &self.inner.cua
    }

    /// Register the SSH server's runtime, so work started outside it (the
    /// menu bar tray) runs there. Only the first registration counts.
    pub fn set_runtime(&self, handle: tokio::runtime::Handle) {
        let _ = self.inner.runtime.set(handle);
    }

    /// Run `fut` on the SSH server's runtime and block the calling thread
    /// until it finishes, at most `limit` when given. Tasks it spawns (the
    /// CUA daemon's log forwarder) live on with the server instead of dying
    /// with a throwaway runtime. Before a server registered its runtime, a
    /// short-lived one is used. Returns `None` when `fut` did not finish.
    ///
    /// Must not be called from inside an async context.
    #[allow(dead_code)]
    pub fn block_on_server<F, T>(&self, fut: F, limit: Option<Duration>) -> Option<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let bounded = async move {
            match limit {
                Some(limit) => tokio::time::timeout(limit, fut).await.ok(),
                None => Some(fut.await),
            }
        };
        let Some(handle) = self.inner.runtime.get() else {
            return match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt.block_on(bounded),
                Err(e) => {
                    tracing::error!(error = %e, "failed to create a fallback runtime");
                    None
                }
            };
        };
        let (tx, rx) = mpsc::sync_channel(1);
        handle.spawn(async move {
            let _ = tx.send(bounded.await);
        });
        // A little slack past `limit`, so a stalled server runtime cannot
        // hang the caller.
        let done = match limit {
            Some(limit) => rx.recv_timeout(limit + Duration::from_millis(500)).ok(),
            None => rx.recv().ok(),
        };
        done.flatten()
    }

    #[allow(dead_code)]
    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    #[allow(dead_code)]
    pub fn log_path(&self) -> PathBuf {
        self.inner
            .log_path
            .clone()
            .unwrap_or_else(|| self.inner.data_dir.join("gliff-osx.log"))
    }
}

/// RAII guard removing a session from [`ServerStatus`] when it terminates.
pub struct SessionGuard {
    status: ServerStatus,
    id: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        {
            let mut list = self
                .status
                .inner
                .sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            list.retain(|s| s.id != self.id);
        }
        crate::tray::notify_status_changed(&self.status);
    }
}

/// One-line CUA summary for `ssh <mac> status`, e.g.
/// `cua=enabled (mode=standard, active=1, driver=installed)`.
pub fn format_cua_status_line(cfg: &CuaConfig, installed: bool, active: usize) -> String {
    format!(
        "cua={} (mode={}, active={active}, driver={})",
        if cfg.enabled { "enabled" } else { "disabled" },
        cfg.permission_mode,
        if installed { "installed" } else { "missing" },
    )
}

/// Live CUA summary line read from the shared manager (cheap: no driver
/// process is spawned and no socket is probed).
pub fn cua_status_line(cua: &CuaManager) -> String {
    match cua.config() {
        Ok(cfg) => {
            let installed = gliff_cua::resolve_driver_binary(&cfg, cua.paths()).is_some();
            format_cua_status_line(&cfg, installed, cua.active_clients())
        }
        Err(e) => format!("cua=error ({e:#})"),
    }
}

/// Best-effort discovery of the machine's primary outbound LAN IPv4 address.
#[allow(dead_code)]
pub fn primary_local_ip() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    if ip.is_unspecified() || ip.is_loopback() {
        None
    } else {
        Some(ip.to_string())
    }
}

/// Extract the TCP port from a `host:port` bind string (defaults to `2222`).
pub fn parse_port(addr: &str) -> u16 {
    addr.rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(2222)
}

/// Build a ready-to-paste `~/.ssh/config` block for connecting to this Mac.
#[allow(dead_code)]
pub fn format_ssh_config(listen_addr: &str) -> String {
    let host_ip = primary_local_ip().unwrap_or_else(|| "<mac-ip-or-tailscale-host>".to_owned());
    let port = parse_port(listen_addr);
    let user = std::env::var("USER").unwrap_or_else(|_| "macos".to_owned());
    format!("Host mac\n  HostName {host_ip}\n  Port {port}\n  User {user}\n")
}

/// Locate an installed `Gliff.app` client bundle on macOS.
#[allow(dead_code)]
pub fn find_gliff_client_app() -> Option<PathBuf> {
    let candidates = [
        Some(PathBuf::from("/Applications/Gliff.app")),
        dirs::home_dir().map(|h| h.join("Applications").join("Gliff.app")),
    ];
    candidates.into_iter().flatten().find(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gliff_cua::{CuaPaths, HostOptions, PermissionMode};

    fn test_cua(dir: &Path) -> CuaManager {
        // Keep the daemon socket inside the temp dir too, never a shared host path.
        let runtime = dir.as_os_str().to_owned();
        let paths = CuaPaths::for_os("linux", Some(dir), |k| {
            (k == "XDG_RUNTIME_DIR").then(|| runtime.clone())
        });
        CuaManager::new(HostOptions::new(paths))
    }

    #[test]
    fn session_guard_tracks_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let st = ServerStatus::new(
            "0.0.0.0:2222".into(),
            tmp.path().to_path_buf(),
            None,
            test_cua(tmp.path()),
        );
        assert_eq!(st.active_session_count(), 0);
        {
            let _g1 = st.register_session("10.0.0.5".into(), "alice".into(), "DISPLAY1".into());
            assert_eq!(st.active_session_count(), 1);
            let _g2 = st.register_session("10.0.0.6".into(), "bob".into(), "ALL".into());
            assert_eq!(st.active_session_count(), 2);
            let snap = st.snapshot();
            assert_eq!(snap.sessions.len(), 2);
            assert_eq!(snap.sessions[0].output, "DISPLAY1");
            assert_eq!(snap.sessions[1].output, "ALL");
        }
        assert_eq!(st.active_session_count(), 0);
    }

    #[test]
    fn cua_sessions_show_up_with_the_other_clients() {
        let tmp = tempfile::tempdir().unwrap();
        let st = ServerStatus::new(
            "0.0.0.0:2222".into(),
            tmp.path().to_path_buf(),
            None,
            test_cua(tmp.path()),
        );
        {
            let _mcp = st.register_session("10.0.0.7".into(), "agent".into(), "CUA (MCP)".into());
            let snap = st.snapshot();
            assert_eq!(snap.sessions.len(), 1);
            assert_eq!(snap.sessions[0].output, "CUA (MCP)");
        }
        assert_eq!(st.active_session_count(), 0);
        assert_eq!(st.cua().paths().config_file, tmp.path().join("cua.json"));
    }

    #[test]
    fn cua_status_line_reflects_config_and_counts() {
        let mut cfg = CuaConfig::default();
        assert_eq!(
            format_cua_status_line(&cfg, false, 0),
            "cua=enabled (mode=standard, active=0, driver=missing)"
        );
        cfg.enabled = false;
        assert_eq!(
            format_cua_status_line(&cfg, false, 0),
            "cua=disabled (mode=standard, active=0, driver=missing)"
        );
        cfg.enabled = true;
        cfg.permission_mode = PermissionMode::Unrestricted;
        assert_eq!(
            format_cua_status_line(&cfg, true, 2),
            "cua=enabled (mode=unrestricted, active=2, driver=installed)"
        );
    }

    #[test]
    fn cua_status_line_reads_the_live_config_file() {
        let tmp = tempfile::tempdir().unwrap();
        let cua = test_cua(tmp.path());
        assert!(cua_status_line(&cua).starts_with("cua=enabled (mode=standard, active=0"));
        CuaConfig {
            enabled: false,
            permission_mode: PermissionMode::Unrestricted,
            ..CuaConfig::default()
        }
        .save(&cua.paths().config_file)
        .unwrap();
        assert!(cua_status_line(&cua).starts_with("cua=disabled (mode=unrestricted, active=0"));
    }

    #[test]
    fn parse_port_handles_ipv4_and_ipv6() {
        assert_eq!(parse_port("0.0.0.0:2222"), 2222);
        assert_eq!(parse_port("[::]:2200"), 2200);
        assert_eq!(parse_port("invalid"), 2222);
    }

    #[test]
    fn format_ssh_config_contains_expected_fields() {
        let cfg = format_ssh_config("0.0.0.0:2233");
        assert!(cfg.contains("Host mac\n"));
        assert!(cfg.contains("Port 2233\n"));
        assert!(cfg.contains("User "));
    }

    fn test_status(dir: &Path) -> ServerStatus {
        ServerStatus::new(
            "0.0.0.0:2222".into(),
            dir.to_path_buf(),
            None,
            test_cua(dir),
        )
    }

    #[test]
    fn block_on_server_falls_back_to_a_private_runtime() {
        let tmp = tempfile::tempdir().unwrap();
        let st = test_status(tmp.path());
        assert_eq!(st.block_on_server(async { 7 }, None), Some(7));
        assert_eq!(
            st.block_on_server(
                async { tokio::time::sleep(Duration::from_secs(5)).await },
                Some(Duration::from_millis(20))
            ),
            None
        );
    }

    #[test]
    fn block_on_server_runs_on_the_registered_runtime() {
        let tmp = tempfile::tempdir().unwrap();
        let st = test_status(tmp.path());
        let (handle_tx, handle_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let server = std::thread::Builder::new()
            .name("test-server-rt".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                handle_tx.send(rt.handle().clone()).unwrap();
                rt.block_on(async {
                    let _ = stop_rx.await;
                });
            })
            .unwrap();
        st.set_runtime(handle_rx.recv().unwrap());

        let thread_name = st.block_on_server(
            async {
                // A task spawned here belongs to the server runtime.
                tokio::spawn(async {}).await.unwrap();
                std::thread::current().name().map(str::to_owned)
            },
            Some(Duration::from_secs(5)),
        );
        assert_eq!(thread_name.flatten().as_deref(), Some("test-server-rt"));

        stop_tx.send(()).unwrap();
        server.join().unwrap();
    }
}
