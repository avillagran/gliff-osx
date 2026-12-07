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

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;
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

    if let Some(key) = &cli.add_key {
        let path = ssh_server::add_authorized_key(key, cli.data_dir.as_deref())?;
        eprintln!("Authorized key saved to {}", path.display());
        if !cli.install && !cli.install_client {
            return Ok(());
        }
    }

    if cli.install || cli.install_client {
        if cli.install {
            service::install(
                &cli.ssh,
                cli.data_dir.as_deref(),
                prompt_new_keys,
                cli.no_tray,
            )?;
        }
        if cli.install_client {
            let dest = service::install_client(false, cli.full_client)?;
            println!("Installed Gliff client at {}", dest.display());
        }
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
    let status = status::ServerStatus::new(cli.ssh.clone(), resolved_data_dir, cli.log_file);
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
