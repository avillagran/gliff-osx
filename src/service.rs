//! macOS `.app` bundle + `LaunchAgent` installer (`--install` / `--uninstall`).
//!
//! Installing `gliff-osx` inside `/Applications/GliffOSX.app` (with `LSUIElement=true`
//! and ad-hoc code signing) ensures macOS TCC remembers Screen Recording and
//! Accessibility permissions cleanly across logins and upgrades, while the
//! per-user `LaunchAgent` (`LimitLoadToSessionType=Aqua`) starts `gliff-osx`
//! automatically inside the interactive desktop session.

use std::path::Path;

#[cfg(target_os = "macos")]
pub use mac::{install, uninstall};
#[cfg(not(target_os = "macos"))]
pub use stub::{install, uninstall};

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
    <true/>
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

    use super::{render_info_plist, render_launch_agent_plist};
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
            .status();
        if plist.exists() {
            let gui = format!("gui/{uid}");
            let _ = Command::new("launchctl")
                .args(["bootout", &gui, &plist.display().to_string()])
                .status();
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

    fn install_app_bundle() -> Result<PathBuf> {
        let current_exe = std::env::current_exe().context("resolve current executable path")?;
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

        // Convenience CLI symlink in /usr/local/bin or ~/.local/bin.
        let link_candidates = [
            Some(PathBuf::from("/usr/local/bin/gliff-osx")),
            dirs::home_dir().map(|h| h.join(".local/bin/gliff-osx")),
        ];
        for cand in link_candidates.into_iter().flatten() {
            if let Some(parent) = cand.parent() {
                if std::fs::create_dir_all(parent).is_ok() {
                    let _ = std::fs::remove_file(&cand);
                    if std::os::unix::fs::symlink(&bin_path, &cand).is_ok() {
                        break;
                    }
                }
            }
        }

        Ok(bin_path)
    }

    pub fn install(ssh_addr: &str, data_dir: Option<&Path>, prompt_new_keys: bool) -> Result<()> {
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
        let plist =
            render_launch_agent_plist(&bin_path, ssh_addr, &data, &log_path, prompt_new_keys);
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
    ) -> Result<()> {
        bail!("--install is only supported on macOS")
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
        let info = render_info_plist("0.1.0");
        assert!(info.contains("<string>com.avillagran.gliff-osx</string>"));
        assert!(info.contains("<key>LSUIElement</key>"));
        assert!(info.contains("<string>0.1.0</string>"));

        let agent = render_launch_agent_plist(
            &PathBuf::from("/Applications/GliffOSX.app/Contents/MacOS/gliff-osx"),
            "0.0.0.0:2222",
            &PathBuf::from("/Users/alice/Library/Application Support/gliff-osx"),
            &PathBuf::from("/Users/alice/Library/Application Support/gliff-osx/gliff-osx.log"),
            false,
        );
        assert!(agent.contains("<string>Aqua</string>"));
        assert!(agent.contains("<string>--no-prompt-new-keys</string>"));
        assert!(agent.contains("<string>0.0.0.0:2222</string>"));
    }
}
