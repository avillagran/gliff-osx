# gliff-osx

[![CI](https://github.com/avillagran/gliff-osx/actions/workflows/ci.yml/badge.svg)](https://github.com/avillagran/gliff-osx/actions/workflows/ci.yml)

`gliff-osx` is a native macOS server and unified signed app bundle for **[Gliff](https://github.com/omacom/gliff)** — the remote desktop for Hyprland. One mouse across Mac and Linux, and sharp **4:4:4 Metal + VideoToolbox** screen streaming back to Linux over SSH: no macOS Remote Login (`sshd`) setup, no accounts, and no relay.

<p align="center">
  <a href="https://github.com/avillagran/gliff-osx/releases/download/v0.0.4/gliff-osx-demo.mp4">
    <img src="docs/media/demo.gif" alt="Gliff for macOS animated demo: edge control, Low-Latency Wi-Fi AWDL fix, 4:4:4 Metal streaming, and single signed Gliff.app" width="880" />
  </a>
</p>
<p align="center">
  <sub>Animated preview · <a href="https://github.com/avillagran/gliff-osx/releases/download/v0.0.4/gliff-osx-demo.mp4">Watch full 1080p demo with audio (MP4)</a></sub>
</p>

## What you get

- **4:4:4 GPU video by default:** Zero-copy `ScreenCaptureKit` (`IOSurface` / `CVPixelBuffer`) → Metal compute shader ([`shaders/split.metal`](shaders/split.metal)) → dual `VideoToolbox` hardware H.264 encoders (`High` profile, CABAC, zero B-frames), with automatic OpenH264 CPU fallback.
- **Single-binary embedded SSH server:** Pure Rust (`russh`), public-key auth only, running directly in the user's Aqua desktop session.
- **One-click approval for new Linux machines:** When a new SSH key connects, macOS displays a native confirmation alert (`CFUserNotificationDisplayAlert`) with the source IP and SHA-256 fingerprint (defaults to **Deny**, auto-denies in 45 s). Click **Allow** once to save it to `authorized_keys` — or disable prompts with `--no-prompt-new-keys`.
- **Single unified, Developer-ID-signed `/Applications/Gliff.app`:** The full macOS installer ships **one** app bundle (`/Applications/Gliff.app`, `com.omacom.gliff`) containing both the GTK4 client (`gliff`) and the embedded macOS SSH server + menu bar tray (`gliff-osx`). One icon in `/Applications`, one Accessibility & Screen Recording entry in System Settings, Finder/Spotlight reopen forwarding to the client window, and a stable Developer ID signature (`TeamIdentifier=2Q24AA49X5`) so macOS remembers your permissions across upgrades.
- **Native macOS edge-control, system shortcut capture & Low-Latency Wi-Fi:** Works with [`avillagran/gliff`](https://github.com/avillagran/gliff)'s full-fork patches: drive another machine's keyboard & mouse across your Mac's screen edges (`CGEventTap` with App Nap disabled, pointer motion coalescing, and minimal cursor warps — works even unfocused or minimized to the menu bar tray with **Show Window** / **New Window**), capture `Cmd+Space` (`Super+Space`) & system shortcuts inside the viewer window, toggle **Low-Latency Wi-Fi (Pause AWDL)** from the header bar / Settings / tray to eliminate macOS's periodic 60–90 ms AirDrop Wi-Fi spikes while Gliff is open (restores automatically on quit), accept `--control <side>` as a receiver, and relay `use-as-screen` (`gliff --stdio --fullscreen`) over port `2222`.
- **Multi-monitor, Retina scaling, combined desktop, and simultaneous clients:** Open individual displays (`mac`, `2@mac`, `display2@mac`), composite every monitor (even mixed Retina + 1× DPI) into one continuous virtual desktop (`all@mac`), or connect multiple Linux machines at once through a shared per-display `ScreenCaptureKit` hub.
- **Native input, hardware cursor, and bidirectional clipboard:** Linux evdev → macOS `CGKeyCode` (`Command`/`Option`/`Control` flags, drag events, multi-click streaks, smooth/discrete scroll), `NSCursor` hardware shapes, and `NSPasteboard` sync (UTF-8 text, PNG/TIFF images, and files).

## Screenshots & Benchmarks

### Unified `/Applications/Gliff.app` on macOS

Live capture of `Gliff.app` on macOS driving a Linux/Hyprland desktop across the left screen edge, with **Low-Latency Wi-Fi** (green Wi-Fi icon), **Hide to Menu Bar**, **Edge Settings**, and **Edge Control** active in one header bar:

<p align="center">
  <img src="docs/media/gliff-macos-window.png" alt="Gliff.app running natively on macOS with Low-Latency Wi-Fi, Hide to Bar, Settings, and Edge Control active" width="860" />
</p>

### Low-Latency Wi-Fi (Pause AWDL) — Measured on MacBook Pro

On macOS Wi-Fi (especially Starlink routers or DFS 5 GHz channels), Apple's `awdl0` interface (AirDrop / Handoff / Continuity) switches the Wi-Fi radio off-channel roughly every **491 ms** for **60–90 ms**, causing noticeable periodic mouse stutters. Flipping Gliff's opt-in **Low-Latency Wi-Fi** toggle pauses `awdl0` while Gliff is open and automatically restores AirDrop/Handoff on toggle-off or quit.

Measured on **MacBook Pro (Apple Silicon, 5 GHz 802.11ax, 1200 Mbps, 0% packet loss, 60 packets at 50 ms interval)**:

<p align="center">
  <img src="docs/media/awdl-latency.jpg" alt="Measured MacBook Pro Wi-Fi latency: 90.9 ms peak spikes with awdl0 active vs 2.98 ms flat with Low-Latency Wi-Fi ON" width="860" />
</p>

| Metric | Default macOS (`awdl0` active) | Gliff Low-Latency Wi-Fi ON | Improvement |
| --- | ---: | ---: | --- |
| **Average RTT** | 11.6 ms | **2.98 ms** | **~3.9× lower latency** |
| **Peak Spike** | 90.9 ms | **3.5 ms** *(steady)* | **Eliminates ~90 ms freezes** |
| **Jitter (stddev)** | 20.6 ms | **1.45 ms** | **~14× smoother** |
| **Off-channel spikes / 5 s** | ~11 spikes (every 491 ms) | **0 spikes** | Auto-restores AirDrop on quit |

### 4:4:4 Metal + VideoToolbox Pipeline & Single Signed App

<p align="center">
  <img src="docs/media/architecture-app.jpg" alt="Gliff macOS 4:4:4 Metal + VideoToolbox pipeline and unified Developer-ID-signed /Applications/Gliff.app bundle" width="860" />
</p>

## Install

### macOS — One-line installers (macOS 12.3+)

**Recommended — Unified signed install (`Gliff.app` client + server in one app, Developer ID signed):**

Installs a single Developer-ID-signed `/Applications/Gliff.app` containing both the full-fork client (native macOS keyboard & mouse edge control, **Low-Latency Wi-Fi (Pause AWDL)** toggle, minimize-to-tray with **Show Window** / **New Window**, `Cmd+Space` / `Super+Space` capture, `--stdio --fullscreen`, automatic SSH credential saving, RDP / RustDesk / VNC) and the native macOS SSH server + menu bar tray (`gliff-osx`):

```bash
curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install-full.sh | bash
```

**Standard upstream client + server:**

```bash
curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash
```

**Server only** (skip installing `Gliff.app` client; installs standalone `/Applications/GliffOSX.app`):

```bash
curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash -s -- --server-only
```

`--install` hosts `gliff-osx` inside `/Applications/Gliff.app/Contents/MacOS/gliff-osx` (preserving its Developer ID signature and removing any legacy `/Applications/GliffOSX.app`), installs `gliff` and `gliff-osx` into `/usr/local/bin` (or `~/.local/bin`), writes and loads `~/Library/LaunchAgents/com.avillagran.gliff-osx.plist`, and checks macOS privacy permissions.

On first install, enable **Gliff** in both:
- **System Settings → Privacy & Security → Accessibility** (for edge control, `Cmd+Space` capture, and remote input)
- **System Settings → Privacy & Security → Screen & System Audio Recording** (to stream your Mac's screen to Linux)

Then restart the agent:

```bash
launchctl kickstart -k gui/$(id -u)/com.avillagran.gliff-osx
```

For headless or pre-authorized setups without desktop approval alerts:

```bash
gliff-osx --add-key "ssh-ed25519 AAAA... you@linux" --install --no-prompt-new-keys
```

To uninstall the LaunchAgent, app bundle, and symlink:

```bash
gliff-osx --uninstall
```

### Omarchy — install this Gliff client

The stock `gliff` package only reaches this server through an `~/.ssh/config` entry (next section). To type the address straight into Gliff, install this client build on your Omarchy machine:

```bash
curl -fsSL https://raw.githubusercontent.com/avillagran/gliff/patch/gliff-perf/install.sh | bash
```

Then connect from a terminal or Gliff's address bar:

```bash
gliff you@<mac-ip>
```

The client finds port 2222 by itself, also when the system's own SSH server answers on port 22. If it says the key there is unknown, add `:2222` to the address to trust it. Run the installer again after a `gliff` package update, which puts the stock client back. To undo it, run the same command with `bash -s -- --uninstall` in place of `bash`.

### Linux (`~/.ssh/config`)

With the stock client, add your Mac to `~/.ssh/config` on your Linux machine:

```sshconfig
Host mac
  HostName <mac-ip-or-tailscale-host>
  Port 2222
  User macos
```

## Use

Connect with your regular Linux **[Gliff](https://github.com/omacom/gliff)** client. On the first connection from a new Linux machine, click **Allow** in the macOS alert to authorize and save its key:

```bash
# Primary display (DISPLAY1)
gliff mac

# Secondary / tertiary displays (also works from Gliff's "+" tab bar)
gliff 2@mac                # DISPLAY2
gliff display2@mac         # DISPLAY2
gliff 3@mac                # DISPLAY3
gliff --output DISPLAY2 mac

# Combined continuous virtual desktop across ALL monitors (even mixed Retina + 1x)
gliff all@mac              # or: gliff --output all mac
```

### Utility SSH commands

```bash
ssh mac displays   # List attached macOS displays, Retina resolutions, points, and origins
ssh mac status     # Show version, PID, Screen Recording & Accessibility TCC status, CUA state, and displays
```

## CUA Agent Control

gliff-osx can let a remote AI agent operate this Mac through the [trycua](https://github.com/trycua/cua) computer-use driver (`cua-driver`), bridged as an MCP server over the same SSH connection. It starts **enabled by default** in `standard` mode for already-authorized SSH keys; you can disable or stop it at any time from the menu bar icon (or pass `--disable-cua` during install).

Install with the verified driver pre-installed in one line:

```bash
curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install-full.sh | bash -s -- --with-cua
```

`--with-cua` downloads and checksum-verifies `cua-driver` into `~/Library/Application Support/gliff-osx/bin` (otherwise you can also install it later from the Gliff client UI or `gliff mcp --install mac`). Pass `--disable-cua` to install with CUA turned off, or `--cua-permission-mode unrestricted` to skip driver approvals (only for agents you fully trust). The same switches work through `GLIFF_WITH_CUA=1`, `GLIFF_DISABLE_CUA=1`, `GLIFF_ALLOW_CUA=1`, and `GLIFF_CUA_PERMISSION_MODE`.

From the **menu bar icon**:
- **Allow CUA Agent Control**: turn agent control on or off. Turning it off stops the driver and cuts every agent at once.
- **CUA Mode: Full Control (Unrestricted)**: switch between `standard` and `unrestricted` (asks for confirmation first).
- **Install CUA Driver**: shown while the driver is missing.
- **Stop CUA Agents (N active)**: the kill switch. Connected agents also appear under *Connected clients* as `CUA (MCP)`.

Then point an MCP client at the Mac from Linux:

```bash
gliff mcp mac
```

Any MCP client that launches a command can use the raw exec form instead: `ssh mac cua-mcp` (also `cua-status`, `cua-install`, `cua-stop`).

The driver reuses the Accessibility and Screen Recording grants of `/Applications/Gliff.app`. Settings live in `~/Library/Application Support/gliff-osx/cua.json`, and a running server picks up changes immediately, so `gliff-osx --allow-cua`, `--disable-cua`, or `--cua-permission-mode` work on an installed Mac without a restart. `gliff-osx --install-cua` (re)installs the driver.

## If something does not work

- **Check permissions & service health:** Run `ssh mac status` from Linux or `gliff-osx --check-permissions` on macOS.
- **Inspect server logs:** Logs live in `~/Library/Application Support/gliff-osx/gliff-osx.log`.
- **Rule out VideoToolbox hardware issues:** Connect with `gliff --server-bin 'gliff-server --video cpu' mac` to force OpenH264 on CPU.
- **macOS Gatekeeper warning on downloaded binary:** If macOS blocks `/tmp/gliff-osx` on first run, clear the quarantine attribute once: `xattr -d com.apple.quarantine /tmp/gliff-osx`.
- **Periodic mouse stutter on macOS Wi-Fi (especially Starlink or DFS channels):** macOS `awdl0` (AirDrop/Handoff) hops off-channel every ~491 ms for 60–90 ms. Click the **Wi-Fi** icon in Gliff's header bar (or **Settings → Low-Latency Wi-Fi (Pause AWDL)**) to pause `awdl0` while Gliff is open — AirDrop/Handoff restore automatically when you toggle it off or quit Gliff.
- **macOS Firewall blocking port 2222:** If the macOS Application Firewall is enabled, allow incoming connections for **Gliff** in **System Settings → Network → Firewall**.

## CLI options

| Flag | Description |
| --- | --- |
| `--install` | Install `gliff-osx` inside `/Applications/Gliff.app` (preserving Developer ID signatures and removing legacy `GliffOSX.app`, or standalone `/Applications/GliffOSX.app` with `--server-only`) and load the `LaunchAgent`. |
| `--install-client` | Download and install the standalone macOS `Gliff.app` client and `gliff` CLI wrapper (can be combined with `--install`). |
| `--full-client` | With `--install-client`, install the Developer-ID-signed full-fork `Gliff.app` (`v0.4.3-full`: unified client + server, macOS edge control, Low-Latency Wi-Fi toggle, `Cmd+Space` capture, `--stdio --fullscreen`, RDP/RustDesk/VNC). |
| `--uninstall` | Unload the `LaunchAgent` and remove the installed server bundle and symlink. |
| `--no-tray` | Disable the macOS menu bar status icon (run headless in SSH server mode). |
| `--control <side>` | Edge-control mode (`left`, `right`, `above`, `below`): input + clipboard only, no video. |
| `--check-permissions` | Print Screen Recording & Accessibility TCC status (prompting macOS if missing). |
| `--add-key "<pubkey>"` | Add an OpenSSH public key to `authorized_keys` (can be combined with `--install`). |
| `--no-prompt-new-keys` | Disable interactive macOS confirmation alerts for unknown SSH keys. |
| `--ssh <addr:port>` | Listen address for the embedded SSH server (default: `0.0.0.0:2222`). |
| `--list-outputs` | Print attached macOS displays and exit. |
| `--output <name>` | Mirror a specific display (`DISPLAY1`, `2`, `all`, or `auto`). |
| `--low-bandwidth` | Force single-stream 4:2:0 instead of 4:4:4. |
| `--video <gpu\|cpu>` | Force `gpu` (Metal + VideoToolbox with CPU fallback) or `cpu` (OpenH264). |
| `--bitrate <bps>` | Override maximum target bitrate in bits per second. |
| `--stdio` | Serve one session over stdin/stdout (for external macOS Remote Login / `sshd`). |
| `--allow-cua` | Enable CUA agent control (persisted in `cua.json`; combine with `--install` or run on its own). |
| `--disable-cua` | Disable CUA agent control and stop the driver and every agent session. |
| `--cua-permission-mode <mode>` | Persist the CUA permission mode: `standard` (default) or `unrestricted`. |
| `--install-cua` | Download and checksum-verify `cua-driver` without enabling CUA (can be combined with `--install`). |

## Build from source

Requires macOS 12.3+, Xcode Command Line Tools (`xcode-select --install`), and Rust stable:

```bash
cargo build --release --locked
```

The shared CUA crate (`gliff-cua`) is a git dependency on the gliff repository, pinned in `Cargo.lock`; Cargo fetches it on the first build, so no sibling checkout is needed. Run `cargo update -p gliff-cua` to pick up a newer revision.

### Local Developer ID signing (maintainers, no repo secrets)

To sign and upload the unified `Gliff.app` bundle locally using your macOS Keychain `Developer ID Application` certificate:

```bash
./scripts/sign-macos-release.sh --bundle-server target/release/gliff-osx
```

Add `--bundle-cua path/to/cua-driver` to ship a verified driver inside `Gliff.app/Contents/MacOS/cua-driver`; it is signed with the same identity before the app bundle, and gliff-osx finds it next to its own binary.

See [docs/architecture.md](docs/architecture.md) for the video pipeline, Metal compute shader, shared capture hub, and security model.

## License

MIT — see [LICENSE](LICENSE) and [NOTICE](NOTICE) (OpenH264 CPU fallback).
