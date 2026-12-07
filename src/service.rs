//! macOS `.app` bundle + `LaunchAgent` installer (`--install` / `--uninstall`).
//!
//! Installing `gliff-osx` inside `/Applications/GliffOSX.app` (with `LSUIElement=true`
//! and ad-hoc code signing) ensures macOS TCC remembers Screen Recording and
//! Accessibility permissions cleanly across logins and upgrades, while the
//! per-user `LaunchAgent` (`LimitLoadToSessionType=Aqua`) starts `gliff-osx`
//! automatically inside the interactive desktop session.

use std::path::Path;

#[cfg(target_os = "macos")]
pub use mac::{install, install_client, kickstart_launch_agent, uninstall};
#[cfg(not(target_os = "macos"))]
pub use stub::{install, install_client, uninstall};

/// Bundled macOS application icon (`gliff.icns`) written to
/// `/Applications/GliffOSX.app/Contents/Resources/gliff.icns` during `--install`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const APP_ICON_ICNS: &[u8] = include_bytes!("../assets/gliff.icns");

/// Build the `Info.plist` XML for `/Applications/GliffOSX.app`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn render_info_plist(version: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>gliff-osx</string>
    <key>CFBundleIconFile</key>
    <string>gliff.icns</string>
    <key>CFBundleIdentifier</key>
    <string>com.avillagran.gliff-osx</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>GliffOSX</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.3</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSScreenCaptureUsageDescription</key>
    <string>GliffOSX captures your macOS displays to stream them over SSH to your Gliff client.</string>
</dict>
</plist>
"#
    )
}

/// Build the `LaunchAgent` property list XML.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn render_launch_agent_plist(
    bin_path: &Path,
    ssh_addr: &str,
    data_dir: &Path,
    log_path: &Path,
    prompt_new_keys: bool,
    no_tray: bool,
) -> String {
    let mut args = vec![
        bin_path.display().to_string(),
        "--ssh".into(),
        ssh_addr.to_owned(),
        "--data-dir".into(),
        data_dir.display().to_string(),
        "--log-file".into(),
        log_path.display().to_string(),
    ];
    if !prompt_new_keys {
        args.push("--no-prompt-new-keys".into());
    }
    if no_tray {
        args.push("--no-tray".into());
    }
    let args_xml: String = args
        .iter()
        .map(|a| format!("        <string>{}</string>\n", xml_escape(a)))
        .collect();

    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.avillagran.gliff-osx</string>
    <key>ProgramArguments</key>
    <array>
{args_xml}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardErrorPath</key>
    <string>{}</string>
</dict>
</plist>
"#,
        xml_escape(&log_path.display().to_string())
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(target_os = "macos")]
mod mac {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use anyhow::{bail, Context, Result};

    use super::{render_info_plist, render_launch_agent_plist, APP_ICON_ICNS};
    use crate::platform;

    const AGENT_LABEL: &str = "com.avillagran.gliff-osx";
    const APP_BUNDLE_PATH: &str = "/Applications/GliffOSX.app";

    fn launch_agent_path() -> Result<PathBuf> {
        let home = dirs::home_dir().context("could not determine home directory")?;
        Ok(home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{AGENT_LABEL}.plist")))
    }

    fn current_uid() -> Result<String> {
        let out = Command::new("id")
            .arg("-u")
            .output()
            .context("run `id -u`")?;
        if !out.status.success() {
            bail!("`id -u` failed");
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn launchctl_bootout(uid: &str, plist: &Path) {
        let domain = format!("gui/{uid}/{AGENT_LABEL}");
        let _ = Command::new("launchctl")
            .args(["bootout", &domain])
            .output();
        if plist.exists() {
            let gui = format!("gui/{uid}");
            let _ = Command::new("launchctl")
                .args(["bootout", &gui, &plist.display().to_string()])
                .output();
        }
    }

    fn launchctl_bootstrap(uid: &str, plist: &Path) -> Result<()> {
        let gui = format!("gui/{uid}");
        let st = Command::new("launchctl")
            .args(["bootstrap", &gui, &plist.display().to_string()])
            .status()
            .context("run launchctl bootstrap")?;
        if !st.success() {
            // Fallback for older launchd states where load -w succeeds cleanly.
            let st2 = Command::new("launchctl")
                .args(["load", "-w", &plist.display().to_string()])
                .status()
                .context("run launchctl load -w")?;
            if !st2.success() {
                bail!("launchctl failed to load {}", plist.display());
            }
        }
        Ok(())
    }

    fn bundle_is_non_adhoc_signed(app_dir: &Path) -> bool {
        let verify = Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(app_dir)
            .output();
        if !verify.is_ok_and(|o| o.status.success()) {
            return false;
        }
        let info = Command::new("codesign")
            .args(["-dvv"])
            .arg(app_dir)
            .output();
        match info {
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stderr);
                !text.contains("Signature=adhoc") && text.contains("TeamIdentifier=")
            }
            Err(_) => false,
        }
    }

    fn symlink_gliff_osx_cli(bin_path: &Path) {
        let link_candidates = [
            Some(PathBuf::from("/usr/local/bin/gliff-osx")),
            dirs::home_dir().map(|h| h.join(".local/bin/gliff-osx")),
        ];
        for cand in link_candidates.into_iter().flatten() {
            if let Some(parent) = cand.parent() {
                if std::fs::create_dir_all(parent).is_ok() {
                    let _ = std::fs::remove_file(&cand);
                    if std::os::unix::fs::symlink(bin_path, &cand).is_ok() {
                        break;
                    }
                }
            }
        }
    }

    fn install_app_bundle() -> Result<PathBuf> {
        let current_exe = std::env::current_exe().context("resolve current executable path")?;

        // Unified single-app layout: when Gliff.app is installed, host gliff-osx
        // inside Gliff.app/Contents/MacOS/gliff-osx so macOS shows ONE app, ONE
        // Developer ID signature, and ONE Accessibility/Screen Recording entry.
        if let Some(gliff_app) = crate::status::find_gliff_client_app() {
            let macos = gliff_app.join("Contents").join("MacOS");
            let bin_path = macos.join("gliff-osx");
            let same_file =
                std::fs::canonicalize(&current_exe).ok() == std::fs::canonicalize(&bin_path).ok();
            let keep_prebundled_signed =
                !same_file && bin_path.is_file() && bundle_is_non_adhoc_signed(&gliff_app);

            if !same_file && !keep_prebundled_signed {
                let staged = macos.join("gliff-osx.new");
                let backup = macos.join("gliff-osx.old");
                std::fs::copy(&current_exe, &staged).with_context(|| {
                    format!("stage {} -> {}", current_exe.display(), staged.display())
                })?;
                std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
                if bin_path.exists() {
                    let _ = std::fs::remove_file(&backup);
                    std::fs::rename(&bin_path, &backup)?;
                }
                if let Err(e) = std::fs::rename(&staged, &bin_path) {
                    if backup.exists() {
                        let _ = std::fs::rename(&backup, &bin_path);
                    }
                    return Err(e).context("atomic swap of gliff-osx binary inside Gliff.app");
                }
                let _ = std::fs::remove_file(&backup);

                // Re-sign ad-hoc so the bundle stays valid on disk (maintainers can
                // re-sign with Developer ID via scripts/sign-macos-release.sh).
                let _ = Command::new("codesign")
                    .args(["--force", "--deep", "--sign", "-"])
                    .arg(&gliff_app)
                    .status();
                let _ = Command::new("touch").arg(&gliff_app).status();
            }

            // Clean up any legacy separate GliffOSX.app so only Gliff.app remains.
            for legacy in [
                Some(PathBuf::from(APP_BUNDLE_PATH)),
                dirs::home_dir().map(|h| h.join("Applications/GliffOSX.app")),
            ]
            .into_iter()
            .flatten()
            {
                if legacy.exists() {
                    let _ = std::fs::remove_dir_all(&legacy);
                }
            }

            symlink_gliff_osx_cli(&bin_path);
            return Ok(bin_path);
        }

        // Fallback (--server-only without Gliff.app): install standalone GliffOSX.app.
        let app_dir = PathBuf::from(APP_BUNDLE_PATH);
        let contents_dir = app_dir.join("Contents");
        let macos_dir = contents_dir.join("MacOS");

        let target_base = if std::fs::create_dir_all(&macos_dir).is_ok() {
            app_dir
        } else {
            // Fallback to ~/Applications/GliffOSX.app when /Applications isn't writable.
            let home = dirs::home_dir().context("could not determine home directory")?;
            let user_app = home.join("Applications").join("GliffOSX.app");
            std::fs::create_dir_all(user_app.join("Contents").join("MacOS"))
                .with_context(|| format!("create {}", user_app.display()))?;
            user_app
        };

        let contents = target_base.join("Contents");
        let macos = contents.join("MacOS");
        let bin_path = macos.join("gliff-osx");
        let staged = macos.join("gliff-osx.new");
        let backup = macos.join("gliff-osx.old");

        // Copy current binary unless we are already running from the installed path.
        let same_file =
            std::fs::canonicalize(&current_exe).ok() == std::fs::canonicalize(&bin_path).ok();
        if !same_file {
            std::fs::copy(&current_exe, &staged).with_context(|| {
                format!("stage {} -> {}", current_exe.display(), staged.display())
            })?;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
            if bin_path.exists() {
                let _ = std::fs::remove_file(&backup);
                std::fs::rename(&bin_path, &backup)?;
            }
            if let Err(e) = std::fs::rename(&staged, &bin_path) {
                if backup.exists() {
                    let _ = std::fs::rename(&backup, &bin_path);
                }
                return Err(e).context("atomic swap of gliff-osx binary");
            }
            let _ = std::fs::remove_file(&backup);
        }

        let info_plist = contents.join("Info.plist");
        std::fs::write(&info_plist, render_info_plist(env!("CARGO_PKG_VERSION")))
            .with_context(|| format!("write {}", info_plist.display()))?;

        let resources = contents.join("Resources");
        std::fs::create_dir_all(&resources)
            .with_context(|| format!("create {}", resources.display()))?;
        let icns_path = resources.join("gliff.icns");
        std::fs::write(&icns_path, APP_ICON_ICNS)
            .with_context(|| format!("write {}", icns_path.display()))?;

        // Ad-hoc sign the app bundle so macOS TCC tracks a consistent bundle identity.
        let _ = Command::new("codesign")
            .args([
                "--force",
                "--deep",
                "--sign",
                "-",
                &target_base.display().to_string(),
            ])
            .status();

        // Nudge Finder/LaunchServices to refresh the bundle icon cache.
        let _ = Command::new("touch").arg(&target_base).status();

        symlink_gliff_osx_cli(&bin_path);

        Ok(bin_path)
    }

    pub fn kickstart_launch_agent() -> bool {
        let Ok(uid) = current_uid() else {
            return false;
        };
        let target = format!("gui/{uid}/{AGENT_LABEL}");
        Command::new("launchctl")
            .args(["kickstart", "-k", &target])
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Download and install the standalone cross-platform `Gliff.app` client
    /// from `avillagran/gliff` into `/Applications/Gliff.app` (or `~/Applications/Gliff.app`)
    /// along with a `gliff` CLI wrapper script in `/usr/local/bin` or `~/.local/bin`.
    ///
    /// When `full` is true, installs the full-fork release (`v0.4.3-full`) with
    /// `--stdio --fullscreen`, automatic SSH credential saving, and foreign
    /// desktop support (RDP / RustDesk / VNC).
    pub fn install_client(launch: bool, full: bool) -> Result<PathBuf> {
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x86_64",
            other => bail!("unsupported macOS architecture for Gliff client: {other}"),
        };
        let archive_name = format!("Gliff-macos-{arch}.tar.gz");
        let url = std::env::var("GLIFF_CLIENT_URL").unwrap_or_else(|_| {
            if full {
                format!(
                    "https://github.com/avillagran/gliff/releases/download/v0.4.3-full/{archive_name}"
                )
            } else {
                format!(
                    "https://github.com/avillagran/gliff/releases/latest/download/{archive_name}"
                )
            }
        });

        let stage =
            std::env::temp_dir().join(format!("gliff-client-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&stage);
        std::fs::create_dir_all(&stage)?;
        let archive_path = stage.join(&archive_name);

        let dl = Command::new("curl")
            .args(["-fL", "--retry", "3", &url, "-o"])
            .arg(&archive_path)
            .status()
            .context("run curl to download Gliff client")?;
        if !dl.success() {
            let _ = std::fs::remove_dir_all(&stage);
            bail!("failed to download Gliff client from {url}");
        }

        let tar = Command::new("tar")
            .args(["-xzf"])
            .arg(&archive_path)
            .arg("-C")
            .arg(&stage)
            .status()
            .context("extract Gliff client archive")?;
        if !tar.success() {
            let _ = std::fs::remove_dir_all(&stage);
            bail!("failed to extract {archive_name}");
        }

        let extracted_app = stage.join("Gliff.app");
        if !extracted_app.is_dir() {
            let _ = std::fs::remove_dir_all(&stage);
            bail!("downloaded archive did not contain Gliff.app");
        }

        let app_dir = if std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open("/Applications/.gliff-write-probe")
            .is_ok()
        {
            let _ = std::fs::remove_file("/Applications/.gliff-write-probe");
            PathBuf::from("/Applications")
        } else {
            let home = dirs::home_dir().context("could not determine home directory")?;
            let dir = home.join("Applications");
            std::fs::create_dir_all(&dir)?;
            dir
        };

        let dest = app_dir.join("Gliff.app");
        if dest.exists() {
            std::fs::remove_dir_all(&dest)
                .with_context(|| format!("remove existing {}", dest.display()))?;
        }
        // Use `mv` so cross-volume moves from /var/folders to /Applications always succeed.
        let mv = Command::new("mv")
            .arg(&extracted_app)
            .arg(&dest)
            .status()
            .context("move Gliff.app into Applications")?;
        let _ = std::fs::remove_dir_all(&stage);
        if !mv.success() {
            bail!("failed to move Gliff.app to {}", dest.display());
        }

        let _ = Command::new("xattr")
            .args(["-dr", "com.apple.quarantine"])
            .arg(&dest)
            .status();

        // Install a lightweight `exec` wrapper (not a bare symlink, because
        // Gliff.app/Contents/MacOS/gliff resolves `../Resources` relative to $0).
        let wrapper_body = format!(
            "#!/bin/sh\nexec \"{}/Contents/MacOS/gliff\" \"$@\"\n",
            dest.display()
        );
        let wrapper_candidates = [
            Some(PathBuf::from("/usr/local/bin/gliff")),
            dirs::home_dir().map(|h| h.join(".local/bin/gliff")),
        ];
        for cand in wrapper_candidates.into_iter().flatten() {
            if let Some(parent) = cand.parent() {
                if std::fs::create_dir_all(parent).is_ok() {
                    let _ = std::fs::remove_file(&cand);
                    if std::fs::write(&cand, &wrapper_body).is_ok() {
                        let _ =
                            std::fs::set_permissions(&cand, std::fs::Permissions::from_mode(0o755));
                        break;
                    }
                }
            }
        }

        if launch {
            let _ = Command::new("open").arg(&dest).status();
        }
        Ok(dest)
    }

    pub fn install(
        ssh_addr: &str,
        data_dir: Option<&Path>,
        prompt_new_keys: bool,
        no_tray: bool,
    ) -> Result<()> {
        let uid = current_uid()?;
        let plist_path = launch_agent_path()?;
        launchctl_bootout(&uid, &plist_path);

        let bin_path = install_app_bundle()?;
        let data = match data_dir {
            Some(d) => d.to_path_buf(),
            None => platform::data_dir()?,
        };
        std::fs::create_dir_all(&data)?;
        let log_path = data.join("gliff-osx.log");

        if let Some(parent) = plist_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let plist = render_launch_agent_plist(
            &bin_path,
            ssh_addr,
            &data,
            &log_path,
            prompt_new_keys,
            no_tray,
        );
        std::fs::write(&plist_path, plist)
            .with_context(|| format!("write {}", plist_path.display()))?;

        launchctl_bootstrap(&uid, &plist_path)?;

        let perms = platform::request_permissions();
        println!("Installed GliffOSX LaunchAgent ({AGENT_LABEL})");
        println!("  Binary:   {}", bin_path.display());
        println!("  Plist:    {}", plist_path.display());
        println!("  SSH:      {ssh_addr}");
        println!("  Data dir: {}", data.display());
        println!("  Log:      {}", log_path.display());
        if !perms.screen_recording || !perms.accessibility {
            println!("\nNext step — grant macOS privacy permissions to GliffOSX:");
            if !perms.screen_recording {
                println!(
                    "  • System Settings -> Privacy & Security -> Screen & System Audio Recording -> enable GliffOSX"
                );
            }
            if !perms.accessibility {
                println!(
                    "  • System Settings -> Privacy & Security -> Accessibility -> enable GliffOSX"
                );
            }
            println!(
                "After enabling permissions, restart the agent with:\n  launchctl kickstart -k gui/{uid}/{AGENT_LABEL}"
            );
        }
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let uid = current_uid()?;
        let plist_path = launch_agent_path()?;
        launchctl_bootout(&uid, &plist_path);
        if plist_path.exists() {
            let _ = std::fs::remove_file(&plist_path);
        }
        let app_paths = [
            Some(PathBuf::from(APP_BUNDLE_PATH)),
            dirs::home_dir().map(|h| h.join("Applications/GliffOSX.app")),
        ];
        for p in app_paths.into_iter().flatten() {
            if p.exists() {
                let _ = std::fs::remove_dir_all(&p);
            }
        }
        for link in [
            Some(PathBuf::from("/usr/local/bin/gliff-osx")),
            dirs::home_dir().map(|h| h.join(".local/bin/gliff-osx")),
        ]
        .into_iter()
        .flatten()
        {
            if link.is_symlink() {
                let _ = std::fs::remove_file(&link);
            }
        }
        println!("Uninstalled GliffOSX LaunchAgent and app bundle.");
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    use std::path::Path;

    use anyhow::{bail, Result};

    pub fn install(
        _ssh_addr: &str,
        _data_dir: Option<&Path>,
        _prompt_new_keys: bool,
        _no_tray: bool,
    ) -> Result<()> {
        bail!("--install is only supported on macOS")
    }

    pub fn install_client(_launch: bool, _full: bool) -> Result<std::path::PathBuf> {
        bail!("--install-client is only supported on macOS")
    }

    pub fn uninstall() -> Result<()> {
        bail!("--uninstall is only supported on macOS")
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn renders_valid_info_and_launch_agent_plists() {
        let info = render_info_plist("0.2.0");
        assert!(info.contains("<string>com.avillagran.gliff-osx</string>"));
        assert!(info.contains("<key>CFBundleIconFile</key>"));
        assert!(info.contains("<string>gliff.icns</string>"));
        assert!(info.contains("<key>LSUIElement</key>"));
        assert!(info.contains("<string>0.2.0</string>"));
        assert!(APP_ICON_ICNS.starts_with(b"icns"));

        let agent = render_launch_agent_plist(
            &PathBuf::from("/Applications/GliffOSX.app/Contents/MacOS/gliff-osx"),
            "0.0.0.0:2222",
            &PathBuf::from("/Users/alice/Library/Application Support/gliff-osx"),
            &PathBuf::from("/Users/alice/Library/Application Support/gliff-osx/gliff-osx.log"),
            false,
            true,
        );
        assert!(agent.contains("<string>Aqua</string>"));
        assert!(agent.contains("<string>--no-prompt-new-keys</string>"));
        assert!(agent.contains("<string>--no-tray</string>"));
        assert!(agent.contains("<key>SuccessfulExit</key>"));
        assert!(agent.contains("<string>0.0.0.0:2222</string>"));
    }
}
