//! `gliff-osx`: native macOS server speaking the Gliff remote desktop protocol
//! (4:4:4 AVC444 over Metal + VideoToolbox hardware H.264 with automatic CPU
//! fallback via OpenH264, ScreenCaptureKit zero-copy capture, and an embedded
//! SSH server requiring zero macOS Remote Login setup).

mod capture;
mod clipboard;
mod gpu;
mod input;
mod keymap;
#[cfg(target_os = "macos")]
mod macos_ffi;
mod platform;
mod rate;
mod service;
mod session;
mod ssh_server;
mod status;
mod tray;
mod writer;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use gliff_cua::{CuaManager, CuaPaths, HostOptions, PermissionMode};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;

#[derive(Parser)]
#[command(
    name = "gliff-osx",
    version,
    about = "Serve a macOS desktop over the Gliff remote desktop protocol"
)]
struct Cli {
    /// Run the embedded SSH server on this address (default when no other mode
    /// is specified). Connect from Linux with `gliff <host>` via ~/.ssh/config.
    #[arg(long, default_value = "0.0.0.0:2222")]
    ssh: String,

    /// Override the data directory holding the SSH host key and authorized_keys.
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Write server logs to a file instead of stderr (used by the LaunchAgent).
    #[arg(long)]
    log_file: Option<PathBuf>,

    /// Path to the server's Ed25519 SSH host key (auto-generated if absent).
    #[arg(long)]
    host_key: Option<PathBuf>,

    /// Path to an OpenSSH `authorized_keys` file (may be repeated).
    /// Defaults to `~/Library/Application Support/gliff-osx/authorized_keys`,
    /// `/Library/Application Support/gliff-osx/authorized_keys`, and
    /// `~/.ssh/authorized_keys`.
    #[arg(long)]
    authorized_keys: Vec<PathBuf>,

    /// Add an OpenSSH public key string to gliff-osx's authorized_keys and exit.
    #[arg(long)]
    add_key: Option<String>,

    /// Disable the interactive macOS desktop prompt for unknown SSH keys
    /// (require every client key to be pre-added to authorized_keys).
    #[arg(long)]
    no_prompt_new_keys: bool,

    /// Install `/Applications/GliffOSX.app` and load the `LaunchAgent` so
    /// gliff-osx starts at login and keeps macOS TCC permissions stable.
    #[arg(long)]
    install: bool,

    /// Download and install the standalone macOS Gliff client (`Gliff.app`)
    /// and `gliff` CLI wrapper (can be combined with `--install`).
    #[arg(long)]
    install_client: bool,

    /// Install the full-fork `Gliff.app` client (with `--stdio --fullscreen`,
    /// automatic SSH credential saving, and RDP/RustDesk/VNC support).
    #[arg(long, requires = "install_client")]
    full_client: bool,

    /// Unload the `LaunchAgent` and remove `/Applications/GliffOSX.app`.
    #[arg(long)]
    uninstall: bool,

    /// Disable the macOS menu bar status icon (run headless in SSH server mode).
    #[arg(long)]
    no_tray: bool,

    /// Check macOS Screen Recording and Accessibility permissions (prompting
    /// macOS to register the app if needed) and exit.
    #[arg(long)]
    check_permissions: bool,

    /// List available macOS displays and exit.
    #[arg(long)]
    list_outputs: bool,

    /// Serve one session over stdin/stdout (for external OpenSSH / Remote Login).
    #[arg(long, conflicts_with = "listen")]
    stdio: bool,

    /// Dev/LAN mode: listen on a raw TCP address (no auth; requires
    /// `--allow-remote` for non-loopback addresses).
    #[arg(long)]
    listen: Option<String>,

    /// Allow an unauthenticated `--listen` socket on non-loopback addresses.
    #[arg(long, requires = "listen")]
    allow_remote: bool,

    /// Mirror a named macOS display (e.g. `DISPLAY1`, `2`, `all`), or `auto` for primary.
    #[arg(long)]
    output: Option<String>,

    /// Edge-control mode (input + clipboard only, no video): side of this Mac
    /// where the controlling machine's screens sit (`left`, `right`, `above`, `below`).
    #[arg(long, value_parser = ["left", "right", "above", "below"])]
    control: Option<String>,

    /// Single 4:2:0 stream instead of 4:4:4 (lower bandwidth).
    #[arg(long)]
    low_bandwidth: bool,

    /// Maximum bitrate in bits per second (default: derived from size).
    #[arg(long)]
    bitrate: Option<u32>,

    /// Video pipeline: `gpu` (Metal + VideoToolbox hardware H.264, falling
    /// back to CPU when unavailable) or `cpu` (force OpenH264 on CPU).
    #[arg(long, value_parser = ["gpu", "cpu"])]
    video: Option<String>,

    /// Keep dual-stream 4:4:4 colour on the CPU pipeline too.
    #[arg(long)]
    full_chroma: bool,

    /// Allow remote agents to control this Mac through CUA (`cua-driver`
    /// over `gliff mcp`). CUA is enabled by default in standard mode; this
    /// re-enables it after `--disable-cua` by persisting `enabled = true` in
    /// `cua.json`. A running server picks it up without a restart.
    #[arg(long, conflicts_with = "disable_cua")]
    allow_cua: bool,

    /// Turn CUA agent control off (persists `enabled = false` in `cua.json`
    /// and stops the driver daemon and every agent session).
    #[arg(long)]
    disable_cua: bool,

    /// CUA permission mode persisted in `cua.json`: `standard` (driver
    /// approvals for risky actions) or `unrestricted` (no approvals at all).
    #[arg(long, value_name = "MODE")]
    cua_permission_mode: Option<PermissionMode>,

    /// Download and checksum-verify the official `cua-driver` into the data
    /// directory (does not enable CUA; combine with `--allow-cua` for that).
    #[arg(long)]
    install_cua: bool,
}

/// macOS bundle id of the unified `/Applications/Gliff.app`, reported to the
/// driver so its Accessibility and Screen Recording grants are reused.
const CUA_HOST_BUNDLE_ID_UNIFIED: &str = "com.omacom.gliff";

/// macOS bundle id of the standalone server-only `/Applications/GliffOSX.app`.
const CUA_HOST_BUNDLE_ID_STANDALONE: &str = "com.avillagran.gliff-osx";

fn host_bundle_id_for_exe(exe: Option<&Path>) -> &'static str {
    let is_standalone = exe.is_some_and(|path| {
        path.components().any(|component| match component {
            std::path::Component::Normal(name) => {
                name.to_string_lossy().eq_ignore_ascii_case("GliffOSX.app")
            }
            _ => false,
        })
    });
    if is_standalone {
        CUA_HOST_BUNDLE_ID_STANDALONE
    } else {
        CUA_HOST_BUNDLE_ID_UNIFIED
    }
}

/// The CUA changes requested on the command line.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct CuaSetup {
    enabled: Option<bool>,
    mode: Option<PermissionMode>,
    install_driver: bool,
}

impl CuaSetup {
    fn from_cli(cli: &Cli) -> Self {
        let enabled = if cli.allow_cua {
            Some(true)
        } else if cli.disable_cua {
            Some(false)
        } else {
            None
        };
        Self {
            enabled,
            mode: cli.cua_permission_mode,
            install_driver: cli.install_cua,
        }
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The CUA layout for gliff-osx: `cua.json` and the managed `bin/cua-driver`
/// live in the data directory; each server process's daemon listens on its
/// own `p-<pid>.sock` under `~/Library/Application Support/gliff/run/`.
fn cua_paths(data_dir: &Path) -> CuaPaths {
    CuaPaths::default_for_host(Some(data_dir))
}

fn cua_host_options(paths: CuaPaths) -> HostOptions {
    let bundle_id = host_bundle_id_for_exe(std::env::current_exe().ok().as_deref());
    HostOptions {
        host_bundle_id: Some(bundle_id.into()),
        ..HostOptions::new(paths)
    }
}

fn build_cua_manager(data_dir: &Path) -> CuaManager {
    CuaManager::new(cua_host_options(cua_paths(data_dir)))
}

/// The manager a command-line CUA change uses. It runs no daemon of its own,
/// so its kill switch must reach the installed server's daemon, which
/// listens on that server's per-process endpoint.
fn build_cua_setup_manager(data_dir: &Path) -> CuaManager {
    CuaManager::new(HostOptions {
        per_process_endpoint: true,
        ..cua_host_options(cua_paths(data_dir))
    })
}

/// Persist the requested CUA settings and install the driver if asked.
/// Returns one human-readable line per change.
async fn apply_cua_setup(setup: &CuaSetup, cua: &CuaManager) -> Result<Vec<String>> {
    let mut report = Vec::new();
    let config_file = cua.paths().config_file.display().to_string();
    if let Some(mode) = setup.mode {
        // `set_permission_mode` stops any running daemon when the mode changes
        // so the next session starts one in the new mode.
        cua.set_permission_mode(mode).await?;
        report.push(format!("CUA permission mode set to {mode} ({config_file})"));
    }
    if let Some(enabled) = setup.enabled {
        cua.set_enabled(enabled).await?;
        report.push(format!(
            "CUA agent control {} ({config_file})",
            if enabled { "enabled" } else { "disabled" }
        ));
    }
    if setup.install_driver {
        let installed = cua.install(None).await.context("installing cua-driver")?;
        report.push(format!(
            "Installed cua-driver {} at {} (sha256 {})",
            installed.version, installed.path, installed.sha256
        ));
    }
    Ok(report)
}

/// Run [`apply_cua_setup`] on a private runtime. With `--install`, a failed
/// driver download is reported but does not fail the server install.
fn run_cua_setup(setup: &CuaSetup, data_dir: &Path, with_install: bool) -> Result<()> {
    let cua = build_cua_setup_manager(data_dir);
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    match rt.block_on(apply_cua_setup(setup, &cua)) {
        Ok(report) => {
            for line in report {
                println!("{line}");
            }
            Ok(())
        }
        Err(e) if with_install => {
            eprintln!(
                "warning: CUA setup failed: {e:#}\n  retry with `gliff-osx --install-cua` or from the menu bar"
            );
            Ok(())
        }
        Err(e) => Err(e),
    }
}

fn init_logging(log_file: Option<&std::path::Path>) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    if let Some(path) = log_file {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(file))
                .init();
            return;
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let prompt_new_keys = !cli.no_prompt_new_keys;

    init_logging(cli.log_file.as_deref());
    let with_install = cli.install || cli.install_client;

    if let Some(key) = &cli.add_key {
        let path = ssh_server::add_authorized_key(key, cli.data_dir.as_deref())?;
        eprintln!("Authorized key saved to {}", path.display());
        if !with_install {
            return Ok(());
        }
    }

    if cli.install || cli.install_client {
        if cli.install_client {
            let dest = service::install_client(false, cli.full_client)?;
            println!("Installed Gliff client at {}", dest.display());
        }
        if cli.install {
            service::install(
                &cli.ssh,
                cli.data_dir.as_deref(),
                prompt_new_keys,
                cli.no_tray,
            )?;
        }
    }

    // CUA settings are persisted in `cua.json`, which a running server
    // re-reads on every request, so they apply without a restart.
    let cua_setup = CuaSetup::from_cli(&cli);
    if !cua_setup.is_empty() {
        let data_dir = match cli.data_dir.clone() {
            Some(d) => d,
            None => platform::data_dir()?,
        };
        run_cua_setup(&cua_setup, &data_dir, with_install)?;
    }
    if with_install || (!cua_setup.is_empty() && !cli.uninstall) {
        return Ok(());
    }
    if cli.uninstall {
        return service::uninstall();
    }
    if cli.check_permissions {
        let perms = platform::request_permissions();
        println!(
            "Screen Recording: {}",
            if perms.screen_recording {
                "granted"
            } else {
                "MISSING (enable in System Settings -> Privacy & Security -> Screen & System Audio Recording)"
            }
        );
        println!(
            "Accessibility:    {}",
            if perms.accessibility {
                "granted"
            } else {
                "MISSING (enable in System Settings -> Privacy & Security -> Accessibility)"
            }
        );
        if !perms.screen_recording || !perms.accessibility {
            std::process::exit(1);
        }
        return Ok(());
    }

    if cli.list_outputs {
        let monitors = capture::list_monitors()?;
        for (idx, m) in monitors.iter().enumerate() {
            let primary = if m.primary { " (primary)" } else { "" };
            println!(
                "{} [{}]: {}x{} @ {:.0}% ({}x{} pts, origin {},{} id {}){}",
                m.name,
                idx + 1,
                m.width,
                m.height,
                m.scale * 100.0,
                m.logical_width,
                m.logical_height,
                m.origin_x,
                m.origin_y,
                m.display_id,
                primary
            );
        }
        return Ok(());
    }

    let cfg = session::Config {
        output: cli.output.clone(),
        control: cli.control.clone(),
        low_bandwidth: cli.low_bandwidth,
        bitrate: cli.bitrate,
        video: gliff_sw::VideoMode::resolve(cli.video.as_deref()),
        full_chroma: cli.full_chroma,
    };

    if cli.stdio {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let local = tokio::task::LocalSet::new();
        return local.block_on(&rt, async move {
            let rd = tokio::io::stdin();
            let wr = tokio::io::stdout();
            serve(rd, wr, cfg).await
        });
    }

    if let Some(addr) = cli.listen {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let local = tokio::task::LocalSet::new();
        return local.block_on(&rt, async move {
            let addresses: Vec<_> = tokio::net::lookup_host(&addr).await?.collect();
            validate_listen_addresses(&addresses, cli.allow_remote)?;
            let listener = TcpListener::bind(addresses.as_slice())
                .await
                .with_context(|| format!("bind {addr}"))?;
            tracing::info!(%addr, "listening in raw TCP mode (no auth)");
            loop {
                let (stream, peer) = listener.accept().await?;
                tracing::info!(%peer, "client connected");
                stream.set_nodelay(true)?;
                let (rd, wr) = tokio::io::split(stream);
                if let Err(e) = serve(rd, wr, cfg.clone()).await {
                    tracing::error!(error = %format!("{e:#}"), "session ended with error");
                }
            }
        });
    }

    // Default mode: embedded SSH server (`russh`) on a lightweight single-threaded
    // runtime (each active Gliff session spawns its own dedicated thread).
    let resolved_data_dir = match cli.data_dir.clone() {
        Some(d) => d,
        None => platform::data_dir()?,
    };
    let host_key_path = match cli.host_key {
        Some(p) => p,
        None => ssh_server::SshOptions::default_host_key_path(Some(&resolved_data_dir))?,
    };
    let authorized_keys_paths = if cli.authorized_keys.is_empty() {
        ssh_server::SshOptions::default_authorized_keys_paths(Some(&resolved_data_dir))
    } else {
        cli.authorized_keys
    };
    let cua = build_cua_manager(&resolved_data_dir);
    let status = status::ServerStatus::new(cli.ssh.clone(), resolved_data_dir, cli.log_file, cua);
    let opts = ssh_server::SshOptions {
        listen_addr: cli.ssh,
        host_key_path,
        authorized_keys_paths,
        prompt_new_keys,
        base_session_cfg: cfg,
    };

    #[cfg(target_os = "macos")]
    if !cli.no_tray {
        return run_ssh_with_tray(opts, status);
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(ssh_server::run(opts, status))
}

#[cfg(target_os = "macos")]
fn run_ssh_with_tray(opts: ssh_server::SshOptions, status: status::ServerStatus) -> Result<()> {
    use std::ffi::CString;
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::Arc;

    let exit_code = Arc::new(AtomicI32::new(0));
    let exit_code_srv = exit_code.clone();
    let status_srv = status.clone();
    let listen_label = opts.listen_addr.clone();

    std::thread::Builder::new()
        .name("gliff-ssh-server".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    tracing::error!(error = %e, "failed to create SSH server runtime");
                    status_srv.set_error(e.to_string());
                    exit_code_srv.store(1, Ordering::Release);
                    tray::stop();
                    return;
                }
            };
            if let Err(e) = rt.block_on(ssh_server::run(opts, status_srv.clone())) {
                let addr_in_use = e.chain().any(|c| {
                    c.downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse)
                });
                if addr_in_use {
                    tracing::info!(
                        addr = %listen_label,
                        "gliff-osx is already running on this address; exiting duplicate launch"
                    );
                    if let (Ok(title), Ok(msg)) = (
                        CString::new("GliffOSX Already Running"),
                        CString::new(format!(
                            "Gliff Server is already listening on {listen_label}.\n\nUse the Gliff icon in the macOS menu bar to view status, permissions, or open the Gliff client."
                        )),
                    ) {
                        // SAFETY: Valid NUL-terminated UTF-8 strings for CFUserNotificationDisplayNotice.
                        unsafe {
                            macos_ffi::gliff_notify_info(title.as_ptr(), msg.as_ptr(), 8);
                        }
                    }
                    exit_code_srv.store(0, Ordering::Release);
                } else {
                    tracing::error!(error = %format!("{e:#}"), "SSH server exited with error");
                    status_srv.set_error(format!("{e:#}"));
                    exit_code_srv.store(1, Ordering::Release);
                }
                tray::stop();
            }
        })
        .context("spawn SSH server thread")?;

    tray::run_main_loop(status);

    let code = exit_code.load(Ordering::Acquire);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

async fn serve<R, W>(rd: R, wr: W, cfg: session::Config) -> Result<()>
where
    R: AsyncRead + Unpin + 'static,
    W: AsyncWrite + Unpin + 'static,
{
    match session::run(rd, wr, cfg).await {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "session ended with error");
            Err(e)
        }
    }
}

fn validate_listen_addresses(addresses: &[std::net::SocketAddr], allow_remote: bool) -> Result<()> {
    anyhow::ensure!(
        !addresses.is_empty(),
        "listen address resolved to no addresses"
    );
    anyhow::ensure!(
        allow_remote || addresses.iter().all(|a| a.ip().is_loopback()),
        "unauthenticated --listen requires a loopback address; pass --allow-remote to expose it on the network"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn try_parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("gliff-osx").chain(args.iter().copied()))
    }

    fn parse(args: &[&str]) -> Cli {
        try_parse(args).unwrap()
    }

    #[test]
    fn cua_flags_default_to_no_change() {
        let cli = parse(&[]);
        assert!(!cli.allow_cua && !cli.disable_cua && !cli.install_cua);
        assert_eq!(cli.cua_permission_mode, None);
        assert!(CuaSetup::from_cli(&cli).is_empty());
    }

    #[test]
    fn parses_cua_flags() {
        let cli = parse(&[
            "--install",
            "--install-cua",
            "--allow-cua",
            "--cua-permission-mode",
            "unrestricted",
        ]);
        assert_eq!(
            CuaSetup::from_cli(&cli),
            CuaSetup {
                enabled: Some(true),
                mode: Some(PermissionMode::Unrestricted),
                install_driver: true,
            }
        );

        let cli = parse(&["--disable-cua"]);
        assert_eq!(CuaSetup::from_cli(&cli).enabled, Some(false));

        let cli = parse(&["--cua-permission-mode=Standard"]);
        assert_eq!(cli.cua_permission_mode, Some(PermissionMode::Standard));

        let cli = parse(&["--install-cua"]);
        assert!(CuaSetup::from_cli(&cli).install_driver);
    }

    #[test]
    fn rejects_conflicting_or_unknown_cua_flags() {
        assert!(try_parse(&["--allow-cua", "--disable-cua"]).is_err());
        assert!(try_parse(&["--cua-permission-mode", "root"]).is_err());
        assert!(try_parse(&["--cua-permission-mode"]).is_err());
    }

    #[test]
    fn cua_state_lives_in_the_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let cua = build_cua_manager(tmp.path());
        assert_eq!(cua.paths().config_file, tmp.path().join("cua.json"));
        assert_eq!(
            cua.paths().managed_bin,
            tmp.path().join("bin").join(gliff_cua::DRIVER_BIN_NAME)
        );
        assert!(!cua.paths().socket_path.starts_with(tmp.path()));
        assert_eq!(
            cua.options().host_bundle_id.as_deref(),
            Some(CUA_HOST_BUNDLE_ID_UNIFIED)
        );
        assert_eq!(cua.options().override_enabled, None);
        assert!(!cua.options().per_process_endpoint);

        // A command-line change must reach the installed server's daemon.
        let setup = build_cua_setup_manager(tmp.path());
        assert!(setup.options().per_process_endpoint);
        assert_eq!(setup.paths().config_file, cua.paths().config_file);
        assert_eq!(
            setup.options().host_bundle_id.as_deref(),
            Some(CUA_HOST_BUNDLE_ID_UNIFIED)
        );
    }

    #[test]
    fn host_bundle_id_matches_app_bundle() {
        assert_eq!(
            host_bundle_id_for_exe(Some(Path::new(
                "/Applications/Gliff.app/Contents/MacOS/gliff-osx"
            ))),
            CUA_HOST_BUNDLE_ID_UNIFIED
        );
        assert_eq!(
            host_bundle_id_for_exe(Some(Path::new(
                "/Applications/GliffOSX.app/Contents/MacOS/gliff-osx"
            ))),
            CUA_HOST_BUNDLE_ID_STANDALONE
        );
        assert_eq!(
            host_bundle_id_for_exe(Some(Path::new(
                "/Applications/gliffosx.app/Contents/MacOS/gliff-osx"
            ))),
            CUA_HOST_BUNDLE_ID_STANDALONE
        );
        assert_eq!(
            host_bundle_id_for_exe(Some(Path::new("/usr/local/bin/gliff-osx"))),
            CUA_HOST_BUNDLE_ID_UNIFIED
        );
        assert_eq!(host_bundle_id_for_exe(None), CUA_HOST_BUNDLE_ID_UNIFIED);
    }

    #[tokio::test]
    async fn cua_setup_persists_to_cua_json() {
        let tmp = tempfile::tempdir().unwrap();
        // Socket inside the temp dir: disabling probes it to stop the daemon.
        let runtime = tmp.path().as_os_str().to_owned();
        let paths = CuaPaths::for_os("macos", Some(tmp.path()), |k| match k {
            "HOME" => Some(runtime.clone()),
            _ => None,
        });
        assert!(paths.socket_path.starts_with(tmp.path()));
        let cua = CuaManager::new(cua_host_options(paths));
        let config_file = cua.paths().config_file.clone();

        let report = apply_cua_setup(
            &CuaSetup {
                enabled: Some(true),
                mode: Some(PermissionMode::Unrestricted),
                install_driver: false,
            },
            &cua,
        )
        .await
        .unwrap();
        assert_eq!(report.len(), 2);
        let saved = gliff_cua::CuaConfig::load(&config_file).unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.permission_mode, PermissionMode::Unrestricted);
        // The bundle id is applied at runtime, not written to the file.
        assert_eq!(saved.host_bundle_id, None);
        assert_eq!(
            cua.config().unwrap().host_bundle_id.as_deref(),
            Some(CUA_HOST_BUNDLE_ID_UNIFIED)
        );

        apply_cua_setup(
            &CuaSetup {
                enabled: Some(false),
                ..CuaSetup::default()
            },
            &cua,
        )
        .await
        .unwrap();
        let saved = gliff_cua::CuaConfig::load(&config_file).unwrap();
        assert!(!saved.enabled);
        assert_eq!(saved.permission_mode, PermissionMode::Unrestricted);
    }
}
