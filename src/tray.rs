//! Native macOS menu bar tray (`NSStatusItem` + `NSMenu`).
//!
//! Runs `NSApplication` with `NSApplicationActivationPolicyAccessory` on the
//! main thread while the embedded SSH server runs on a background Tokio thread.
//! On non-macOS targets, every entry point is a lightweight no-op stub so
//! `cargo check` / `cargo test` stay green on Linux CI.

#[cfg(target_os = "macos")]
pub use mac::{notify_status_changed, run_main_loop, stop};
#[cfg(not(target_os = "macos"))]
pub use stub::notify_status_changed;

use gliff_cua::{CuaConfig, CuaManager, PermissionMode};

/// A CUA menu action, mapped to an `NSMenuItem` tag on macOS.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CuaAction {
    ToggleEnabled,
    ToggleUnrestricted,
    InstallDriver,
    Stop,
}

/// One entry of the CUA section of the menu bar menu.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CuaMenuItem {
    pub title: String,
    pub action: Option<CuaAction>,
    pub enabled: bool,
    pub checked: bool,
}

/// What the CUA menu section is built from.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone)]
pub(crate) struct CuaMenuState {
    /// The effective config, or why `cua.json` could not be read.
    pub config: Result<CuaConfig, String>,
    pub installed: bool,
    pub installing: bool,
    pub active_clients: usize,
    /// This process's daemon endpoint exists (a cheap stand-in for "running"
    /// that is safe to check on the AppKit main thread).
    pub daemon_socket: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl CuaMenuState {
    /// Read the live state from the shared manager without blocking.
    pub fn read(cua: &CuaManager, installing: bool) -> Self {
        let config = cua.config().map_err(|e| format!("{e:#}"));
        let installed = config
            .as_ref()
            .is_ok_and(|cfg| gliff_cua::resolve_driver_binary(cfg, cua.paths()).is_some());
        Self {
            config,
            installed,
            installing,
            active_clients: cua.active_clients(),
            daemon_socket: cua.endpoint().exists(),
        }
    }

    /// The CUA section: the opt-in toggle, the permission mode, the driver
    /// install, and the kill switch when anything is running. The kill
    /// switch stays available even when `cua.json` cannot be read.
    pub fn items(&self) -> Vec<CuaMenuItem> {
        let item =
            |title: String, action: Option<CuaAction>, enabled: bool, checked: bool| CuaMenuItem {
                title,
                action,
                enabled,
                checked,
            };
        let stop_item = (self.active_clients > 0 || self.daemon_socket).then(|| {
            item(
                format!("Stop CUA Agents ({} active)", self.active_clients),
                Some(CuaAction::Stop),
                true,
                false,
            )
        });
        let cfg = match &self.config {
            Ok(cfg) => cfg,
            Err(err) => {
                let mut items = vec![item(format!("CUA: {err}"), None, false, false)];
                items.extend(stop_item);
                return items;
            }
        };
        let mut items = vec![
            item(
                "Allow CUA Agent Control".into(),
                Some(CuaAction::ToggleEnabled),
                true,
                cfg.enabled,
            ),
            item(
                "CUA Mode: Full Control (Unrestricted)".into(),
                Some(CuaAction::ToggleUnrestricted),
                cfg.enabled,
                cfg.permission_mode == PermissionMode::Unrestricted,
            ),
        ];
        if !self.installed {
            items.push(if self.installing {
                item("Installing CUA Driver…".into(), None, false, false)
            } else {
                item(
                    "Install CUA Driver".into(),
                    Some(CuaAction::InstallDriver),
                    true,
                    false,
                )
            });
        }
        items.extend(stop_item);
        items
    }
}

/// The permission mode a click on "CUA Mode: Full Control (Unrestricted)"
/// switches to.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn toggled_mode(mode: PermissionMode) -> PermissionMode {
    match mode {
        PermissionMode::Standard => PermissionMode::Unrestricted,
        PermissionMode::Unrestricted => PermissionMode::Standard,
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_void, CString};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::{toggled_mode, CuaAction, CuaMenuState};
    use crate::macos_ffi;
    use crate::platform;
    use crate::service;
    use crate::status::{self, ServerState, ServerStatus};
    use gliff_cua::{CuaManager, PermissionMode};

    const ACTION_OPEN_SCREEN_RECORDING: i32 = 1;
    const ACTION_OPEN_ACCESSIBILITY: i32 = 2;
    const ACTION_OPEN_OR_INSTALL_CLIENT: i32 = 3;
    const ACTION_COPY_SSH_CONFIG: i32 = 4;
    const ACTION_OPEN_DATA_DIR: i32 = 5;
    const ACTION_OPEN_LOG: i32 = 6;
    const ACTION_RESTART_SERVER: i32 = 7;
    const ACTION_QUIT: i32 = 8;
    const ACTION_SHOW_CLIENT_WINDOW: i32 = 9;
    const ACTION_NEW_CLIENT_WINDOW: i32 = 10;
    const ACTION_CUA_TOGGLE: i32 = 11;
    const ACTION_CUA_TOGGLE_UNRESTRICTED: i32 = 12;
    const ACTION_CUA_INSTALL: i32 = 13;
    const ACTION_CUA_STOP: i32 = 14;

    /// How long the "switch to Unrestricted" confirmation stays open.
    const CUA_CONFIRM_TIMEOUT_SECS: u32 = 60;
    /// How long Quit and Restart wait for the CUA agents to stop.
    const CUA_EXIT_STOP_TIMEOUT: Duration = Duration::from_secs(2);

    static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);
    static CLIENT_INSTALLING: AtomicBool = AtomicBool::new(false);
    static CUA_INSTALLING: AtomicBool = AtomicBool::new(false);

    fn cua_action_id(action: CuaAction) -> i32 {
        match action {
            CuaAction::ToggleEnabled => ACTION_CUA_TOGGLE,
            CuaAction::ToggleUnrestricted => ACTION_CUA_TOGGLE_UNRESTRICTED,
            CuaAction::InstallDriver => ACTION_CUA_INSTALL,
            CuaAction::Stop => ACTION_CUA_STOP,
        }
    }

    fn notify(title: &str, message: &str) {
        if let (Ok(c_title), Ok(c_msg)) = (
            CString::new(title.replace('\0', " ")),
            CString::new(message.replace('\0', " ")),
        ) {
            // SAFETY: Valid NUL-terminated UTF-8 strings for CFUserNotificationDisplayNotice.
            unsafe {
                macos_ffi::gliff_notify_info(c_title.as_ptr(), c_msg.as_ptr(), 10);
            }
        }
    }

    /// Run a CUA job off the AppKit main thread, then refresh the menu bar
    /// badge. `job` itself runs on a helper thread (so it may block, e.g. on
    /// a confirmation dialog); the future it returns runs on the SSH server's
    /// runtime, so a daemon it starts keeps its log forwarder.
    fn run_cua_in_background<F, Fut>(status: &ServerStatus, name: &str, job: F)
    where
        F: FnOnce(CuaManager) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let status = status.clone();
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let fut = job(status.cua().clone());
                if status.block_on_server(fut, None).is_none() {
                    tracing::error!("CUA menu action did not complete");
                }
                refresh_badge(&status);
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "failed to spawn CUA tray thread");
        }
    }

    fn handle_cua_action(status: &ServerStatus, action_id: i32) {
        match action_id {
            ACTION_CUA_TOGGLE => {
                let enable = !status.cua().config().is_ok_and(|cfg| cfg.enabled);
                run_cua_in_background(status, "gliff-cua-toggle", move |cua| async move {
                    // Disabling also stops the daemon and cuts every agent session.
                    match cua.set_enabled(enable).await {
                        Ok(_) => tracing::info!(
                            enabled = enable,
                            "CUA agent control toggled from menu bar"
                        ),
                        Err(e) => {
                            tracing::error!(error = %format!("{e:#}"), "failed to toggle CUA")
                        }
                    }
                });
            }
            ACTION_CUA_TOGGLE_UNRESTRICTED => {
                let Ok(cfg) = status.cua().config() else {
                    return;
                };
                let mode = toggled_mode(cfg.permission_mode);
                run_cua_in_background(status, "gliff-cua-mode", move |cua| {
                    // The confirmation blocks, so it runs on the helper
                    // thread, never on the server runtime.
                    let approved = mode != PermissionMode::Unrestricted
                        || platform::prompt_yes_no(
                            "Gliff — Unrestricted CUA Mode",
                            "Unrestricted mode lets remote agents act on this Mac without any \
                             cua-driver approval prompts, including risky actions. Only enable \
                             it for agents you fully trust.\n\nSwitch CUA to Unrestricted mode?",
                            CUA_CONFIRM_TIMEOUT_SECS,
                        ) == platform::PromptOutcome::Approved;
                    async move {
                        if !approved {
                            return;
                        }
                        match cua.set_permission_mode(mode).await {
                            Ok(_) => {
                                tracing::info!(%mode, "CUA permission mode changed from menu bar")
                            }
                            Err(e) => tracing::error!(
                                error = %format!("{e:#}"),
                                "failed to change CUA mode"
                            ),
                        }
                    }
                });
            }
            ACTION_CUA_INSTALL => {
                if CUA_INSTALLING.swap(true, Ordering::AcqRel) {
                    return;
                }
                refresh_badge(status);
                run_cua_in_background(status, "gliff-cua-install", |cua| async move {
                    let res = cua.install(None).await;
                    CUA_INSTALLING.store(false, Ordering::Release);
                    match res {
                        Ok(done) => tracing::info!(
                            version = %done.version,
                            path = %done.path,
                            "installed cua-driver from menu bar"
                        ),
                        Err(e) => {
                            tracing::error!(error = %format!("{e:#}"), "failed to install cua-driver");
                            notify("CUA Driver Install Failed", &format!("{e:#}"));
                        }
                    }
                });
            }
            ACTION_CUA_STOP => {
                run_cua_in_background(status, "gliff-cua-stop", |cua| async move {
                    let res = cua.stop().await;
                    tracing::info!(
                        disconnected = res.disconnected_clients,
                        stopped_daemon = res.stopped_daemon,
                        "CUA agents stopped from menu bar"
                    );
                });
            }
            _ => {}
        }
    }

    /// Cut every CUA session and stop the driver daemon before the process
    /// exits, waiting at most [`CUA_EXIT_STOP_TIMEOUT`].
    fn stop_cua_for_exit(status: &ServerStatus) {
        let cua = status.cua().clone();
        match status.block_on_server(async move { cua.stop().await }, Some(CUA_EXIT_STOP_TIMEOUT)) {
            Some(res) => tracing::info!(
                disconnected = res.disconnected_clients,
                stopped_daemon = res.stopped_daemon,
                "CUA agents stopped before exit"
            ),
            None => tracing::warn!("CUA agents did not stop in time; exiting anyway"),
        }
    }

    struct TrayContext {
        status: ServerStatus,
    }

    fn add_menu_item(title: &str, action_id: i32, enabled: bool, checked: bool) {
        if let Ok(c_title) = CString::new(title.replace('\0', " ")) {
            // SAFETY: Valid NUL-terminated UTF-8 string passed on the AppKit main thread.
            unsafe {
                macos_ffi::gliff_tray_menu_add_item(
                    c_title.as_ptr(),
                    action_id,
                    if enabled { 1 } else { 0 },
                    if checked { 1 } else { 0 },
                );
            }
        }
    }

    fn add_separator() {
        // SAFETY: Called on the AppKit main thread during `menuNeedsUpdate:`.
        unsafe {
            macos_ffi::gliff_tray_menu_add_separator();
        }
    }

    fn open_url(url: &str) {
        if let Ok(c_url) = CString::new(url) {
            // SAFETY: Valid NUL-terminated UTF-8 URL string.
            unsafe {
                macos_ffi::gliff_open_url(c_url.as_ptr());
            }
        }
    }

    fn open_path(path: &std::path::Path) {
        if let Ok(c_path) = CString::new(path.display().to_string()) {
            // SAFETY: Valid NUL-terminated UTF-8 file path string.
            unsafe {
                macos_ffi::gliff_open_path(c_path.as_ptr());
            }
        }
    }

    fn client_is_running() -> bool {
        Command::new("/usr/bin/pgrep")
            .args(["-x", "gliff-bin"])
            .status()
            .is_ok_and(|s| s.success())
    }

    fn open_new_client_instance(app_path: &std::path::Path) {
        let _ = Command::new("/usr/bin/open")
            .arg("-n")
            .arg(app_path)
            .spawn();
    }

    fn refresh_badge(status: &ServerStatus) {
        if !TRAY_ACTIVE.load(Ordering::Acquire) {
            return;
        }
        let snap = status.snapshot();
        let perms = platform::check_permissions();
        let perms_ok = perms.screen_recording && perms.accessibility;
        let active = snap.sessions.len().min(i32::MAX as usize) as i32;
        let port = status::parse_port(&snap.listen_addr);

        let tooltip = match &snap.state {
            ServerState::Starting => format!("Gliff Server — starting on :{port}…"),
            ServerState::Error(err) => format!("Gliff Server — error: {err}"),
            ServerState::Listening => {
                if !perms_ok {
                    format!("Gliff Server (:{port}) — macOS permissions needed")
                } else if active == 0 {
                    format!("Gliff Server — listening on :{port}")
                } else if active == 1 {
                    format!("Gliff Server — 1 client connected (:{port})")
                } else {
                    format!("Gliff Server — {active} clients connected (:{port})")
                }
            }
        };

        if let Ok(c_tip) = CString::new(tooltip.replace('\0', " ")) {
            // SAFETY: Dispatches safely to main queue inside `macos_bridge.m`.
            unsafe {
                macos_ffi::gliff_tray_set_badge(
                    active,
                    if perms_ok { 1 } else { 0 },
                    c_tip.as_ptr(),
                );
            }
        }
    }

    extern "C" fn on_menu_open(ctx: *mut c_void) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` points to a leaked/pinned `TrayContext` owned by `run_main_loop`.
        let ctx = unsafe { &*(ctx as *const TrayContext) };
        let snap = ctx.status.snapshot();
        let perms = platform::check_permissions();
        let port = status::parse_port(&snap.listen_addr);
        let ip_suffix = status::primary_local_ip()
            .map(|ip| format!(" ({ip})"))
            .unwrap_or_default();

        // SAFETY: Invoked on AppKit main thread inside `menuNeedsUpdate:`.
        unsafe {
            macos_ffi::gliff_tray_menu_clear();
        }

        add_menu_item(
            &format!("Gliff Server v{}", env!("CARGO_PKG_VERSION")),
            0,
            false,
            false,
        );

        let state_line = match &snap.state {
            ServerState::Starting => format!("Starting SSH on :{port}…"),
            ServerState::Listening => format!("Listening on :{port}{ip_suffix}"),
            ServerState::Error(e) => format!("Error: {e}"),
        };
        add_menu_item(&state_line, 0, false, false);

        if snap.sessions.is_empty() {
            add_menu_item("Connected clients: 0", 0, false, false);
        } else {
            add_menu_item(
                &format!("Connected clients: {}", snap.sessions.len()),
                0,
                false,
                false,
            );
            for s in &snap.sessions {
                add_menu_item(
                    &format!("   • {} ({}) — {}", s.peer, s.user, s.output),
                    0,
                    false,
                    false,
                );
            }
        }

        add_separator();

        if perms.screen_recording {
            add_menu_item("Screen Recording: Granted", 0, false, true);
        } else {
            add_menu_item(
                "Grant Screen Recording Permission…",
                ACTION_OPEN_SCREEN_RECORDING,
                true,
                false,
            );
        }

        if perms.accessibility {
            add_menu_item("Accessibility: Granted", 0, false, true);
        } else {
            add_menu_item(
                "Grant Accessibility Permission…",
                ACTION_OPEN_ACCESSIBILITY,
                true,
                false,
            );
        }

        add_separator();

        let cua_state =
            CuaMenuState::read(ctx.status.cua(), CUA_INSTALLING.load(Ordering::Acquire));
        for item in cua_state.items() {
            add_menu_item(
                &item.title,
                item.action.map_or(0, cua_action_id),
                item.enabled,
                item.checked,
            );
        }

        add_separator();

        if status::find_gliff_client_app().is_some() {
            if client_is_running() {
                add_menu_item("Show Gliff Window", ACTION_SHOW_CLIENT_WINDOW, true, false);
                add_menu_item("New Gliff Window", ACTION_NEW_CLIENT_WINDOW, true, false);
            } else {
                add_menu_item(
                    "Open Gliff Client…",
                    ACTION_OPEN_OR_INSTALL_CLIENT,
                    true,
                    false,
                );
            }
        } else if CLIENT_INSTALLING.load(Ordering::Acquire) {
            add_menu_item("Installing Gliff Client…", 0, false, false);
        } else {
            add_menu_item(
                "Install & Open Gliff Client…",
                ACTION_OPEN_OR_INSTALL_CLIENT,
                true,
                false,
            );
        }

        add_menu_item("Copy SSH Config", ACTION_COPY_SSH_CONFIG, true, false);
        add_menu_item("Open Data Folder", ACTION_OPEN_DATA_DIR, true, false);
        add_menu_item("View Server Log", ACTION_OPEN_LOG, true, false);

        add_separator();

        add_menu_item("Restart Server", ACTION_RESTART_SERVER, true, false);
        add_menu_item("Quit Gliff Server", ACTION_QUIT, true, false);

        refresh_badge(&ctx.status);
    }

    extern "C" fn on_action(ctx: *mut c_void, action_id: i32) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` points to the `TrayContext` owned by `run_main_loop`.
        let ctx = unsafe { &*(ctx as *const TrayContext) };

        match action_id {
            ACTION_OPEN_SCREEN_RECORDING => {
                // SAFETY: Prompts TCC registration if needed, then opens System Settings.
                unsafe {
                    macos_ffi::gliff_request_screen_capture_access();
                }
                open_url(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
                );
            }
            ACTION_OPEN_ACCESSIBILITY => {
                // SAFETY: Prompts Accessibility TCC if needed, then opens System Settings.
                unsafe {
                    macos_ffi::gliff_has_accessibility_access(1);
                }
                open_url(
                    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
                );
            }
            ACTION_SHOW_CLIENT_WINDOW => {
                // SAFETY: Posts distributed show notification & activates running Gliff.app.
                unsafe {
                    macos_ffi::gliff_show_client_window();
                }
            }
            ACTION_NEW_CLIENT_WINDOW => {
                if let Some(app_path) = status::find_gliff_client_app() {
                    open_new_client_instance(&app_path);
                }
            }
            ACTION_OPEN_OR_INSTALL_CLIENT => {
                if let Some(app_path) = status::find_gliff_client_app() {
                    open_new_client_instance(&app_path);
                } else if !CLIENT_INSTALLING.swap(true, Ordering::AcqRel) {
                    std::thread::Builder::new()
                        .name("gliff-install-client".into())
                        .spawn(|| {
                            let res = service::install_client(true, true);
                            CLIENT_INSTALLING.store(false, Ordering::Release);
                            if let Err(e) = res {
                                tracing::error!(
                                    error = %format!("{e:#}"),
                                    "failed to install Gliff client from tray"
                                );
                                open_url("https://github.com/avillagran/gliff/releases");
                            }
                        })
                        .ok();
                }
            }
            ACTION_COPY_SSH_CONFIG => {
                let snap = ctx.status.snapshot();
                let snippet = status::format_ssh_config(&snap.listen_addr);
                // SAFETY: Valid UTF-8 buffer written to NSPasteboard (plain local write).
                unsafe {
                    macos_ffi::gliff_pb_write_text(snippet.as_ptr(), snippet.len(), 0);
                }
                tracing::info!("copied SSH config snippet to clipboard");
            }
            ACTION_OPEN_DATA_DIR => {
                let dir = ctx.status.data_dir();
                let _ = std::fs::create_dir_all(dir);
                open_path(dir);
            }
            ACTION_OPEN_LOG => {
                let log_path = ctx.status.log_path();
                if let Some(parent) = log_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if !log_path.exists() {
                    let _ = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_path);
                }
                open_path(&log_path);
            }
            ACTION_RESTART_SERVER => {
                tracing::info!("restarting gliff-osx from menu bar");
                stop_cua_for_exit(&ctx.status);
                if !service::kickstart_launch_agent() {
                    // Fallback when launched outside launchd: spawn a fresh copy and quit.
                    if let Ok(exe) = std::env::current_exe() {
                        let args: Vec<String> = std::env::args().skip(1).collect();
                        let _ = Command::new(exe).args(args).spawn();
                    }
                    stop();
                }
            }
            ACTION_QUIT => {
                tracing::info!("quitting gliff-osx from menu bar");
                stop_cua_for_exit(&ctx.status);
                stop();
            }
            ACTION_CUA_TOGGLE
            | ACTION_CUA_TOGGLE_UNRESTRICTED
            | ACTION_CUA_INSTALL
            | ACTION_CUA_STOP => handle_cua_action(&ctx.status, action_id),
            _ => {}
        }
    }

    /// Notify the macOS menu bar icon to refresh its active-session count / permission badge.
    pub fn notify_status_changed(status: &ServerStatus) {
        refresh_badge(status);
    }

    /// Request the AppKit event loop to exit cleanly.
    pub fn stop() {
        if TRAY_ACTIVE.load(Ordering::Acquire) {
            // SAFETY: Dispatches `[NSApp terminate:nil]` onto the main queue.
            unsafe {
                macos_ffi::gliff_tray_stop();
            }
        }
    }

    /// Run the macOS AppKit menu bar status item loop on the main thread.
    /// Blocks until the user chooses Quit or the process receives SIGTERM/SIGINT.
    pub fn run_main_loop(status: ServerStatus) {
        let ctx = Box::new(TrayContext {
            status: status.clone(),
        });
        let ctx_ptr = Box::into_raw(ctx) as *mut c_void;
        TRAY_ACTIVE.store(true, Ordering::Release);

        // SAFETY: Called once on the main thread; callbacks remain valid until
        // `gliff_tray_run` returns.
        unsafe {
            macos_ffi::gliff_tray_run(on_menu_open, on_action, ctx_ptr);
        }

        TRAY_ACTIVE.store(false, Ordering::Release);
        // SAFETY: Reclaim `TrayContext` after the AppKit run loop has exited.
        unsafe {
            drop(Box::from_raw(ctx_ptr as *mut TrayContext));
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use crate::status::ServerStatus;

    pub fn notify_status_changed(_status: &ServerStatus) {}

    #[allow(dead_code)]
    pub fn stop() {}

    #[allow(dead_code)]
    pub fn run_main_loop(_status: ServerStatus) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(cfg: CuaConfig) -> CuaMenuState {
        CuaMenuState {
            config: Ok(cfg),
            installed: true,
            installing: false,
            active_clients: 0,
            daemon_socket: false,
        }
    }

    fn titles(items: &[CuaMenuItem]) -> Vec<&str> {
        items.iter().map(|i| i.title.as_str()).collect()
    }

    #[test]
    fn cua_menu_reflects_the_opt_in_and_mode() {
        let items = state(CuaConfig {
            enabled: false,
            ..CuaConfig::default()
        })
        .items();
        assert_eq!(
            titles(&items),
            [
                "Allow CUA Agent Control",
                "CUA Mode: Full Control (Unrestricted)"
            ]
        );
        assert!(items[0].enabled && !items[0].checked);
        assert_eq!(items[0].action, Some(CuaAction::ToggleEnabled));
        // The mode toggle is greyed out while CUA is disabled.
        assert!(!items[1].enabled && !items[1].checked);

        let items = state(CuaConfig::default()).items();
        assert!(items[0].checked);
        assert!(items[1].enabled && !items[1].checked);

        let items = state(CuaConfig {
            enabled: true,
            permission_mode: PermissionMode::Unrestricted,
            ..CuaConfig::default()
        })
        .items();
        assert!(items[0].checked);
        assert!(items[1].enabled && items[1].checked);
        assert_eq!(items[1].action, Some(CuaAction::ToggleUnrestricted));
    }

    #[test]
    fn cua_menu_offers_install_and_stop_when_relevant() {
        let mut st = state(CuaConfig::default());
        st.installed = false;
        let items = st.items();
        assert_eq!(items[2].title, "Install CUA Driver");
        assert_eq!(items[2].action, Some(CuaAction::InstallDriver));

        st.installing = true;
        let items = st.items();
        assert_eq!(items[2].title, "Installing CUA Driver…");
        assert!(!items[2].enabled && items[2].action.is_none());

        let mut st = state(CuaConfig::default());
        st.active_clients = 2;
        let items = st.items();
        let stop = items.last().unwrap();
        assert_eq!(stop.title, "Stop CUA Agents (2 active)");
        assert_eq!(stop.action, Some(CuaAction::Stop));

        let mut st = state(CuaConfig::default());
        st.daemon_socket = true;
        assert_eq!(
            st.items().last().unwrap().title,
            "Stop CUA Agents (0 active)"
        );
    }

    #[test]
    fn cua_menu_reports_an_unreadable_config() {
        let st = CuaMenuState {
            config: Err("parsing cua.json".into()),
            installed: false,
            installing: false,
            active_clients: 0,
            daemon_socket: false,
        };
        let items = st.items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "CUA: parsing cua.json");
        assert!(!items[0].enabled);
    }

    #[test]
    fn cua_menu_keeps_the_kill_switch_when_the_config_is_unreadable() {
        let mut st = CuaMenuState {
            config: Err("parsing cua.json".into()),
            installed: false,
            installing: false,
            active_clients: 1,
            daemon_socket: false,
        };
        let items = st.items();
        assert_eq!(
            titles(&items),
            ["CUA: parsing cua.json", "Stop CUA Agents (1 active)"]
        );
        assert_eq!(items[1].action, Some(CuaAction::Stop));
        assert!(items[1].enabled);

        st.active_clients = 0;
        st.daemon_socket = true;
        assert_eq!(
            titles(&st.items()),
            ["CUA: parsing cua.json", "Stop CUA Agents (0 active)"]
        );
    }

    #[test]
    fn mode_toggle_flips_between_the_two_modes() {
        assert_eq!(
            toggled_mode(PermissionMode::Standard),
            PermissionMode::Unrestricted
        );
        assert_eq!(
            toggled_mode(PermissionMode::Unrestricted),
            PermissionMode::Standard
        );
    }

    #[test]
    fn cua_menu_state_reads_the_shared_manager() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().as_os_str().to_owned();
        let paths = gliff_cua::CuaPaths::for_os("linux", Some(tmp.path()), |k| {
            (k == "XDG_RUNTIME_DIR").then(|| runtime.clone())
        });
        let cua = CuaManager::new(gliff_cua::HostOptions::new(paths));
        let st = CuaMenuState::read(&cua, true);
        assert!(st.config.as_ref().is_ok_and(|c| c.enabled));
        assert!(st.installing);
        assert_eq!(st.active_clients, 0);
        assert!(!st.daemon_socket);
    }
}
