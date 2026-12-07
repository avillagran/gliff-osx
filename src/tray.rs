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

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_void, CString};
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::macos_ffi;
    use crate::platform;
    use crate::service;
    use crate::status::{self, ServerState, ServerStatus};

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

    static TRAY_ACTIVE: AtomicBool = AtomicBool::new(false);
    static CLIENT_INSTALLING: AtomicBool = AtomicBool::new(false);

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
                stop();
            }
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
