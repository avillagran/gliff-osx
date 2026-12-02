//! Keyboard and mouse injection on macOS through CoreGraphics (`CGEventPost`).
//!
//! Commands from the session loop run on a dedicated thread that tracks every
//! held key, modifier flag, mouse button, pointer position, and click streak so
//! drags, double-clicks, Cmd/Ctrl shortcuts, and clean disconnect releases all
//! behave natively on macOS.

use gliff_proto::Axis;

use crate::platform::MonitorInfo;

#[cfg(target_os = "macos")]
pub use mac::Input;
#[cfg(not(target_os = "macos"))]
pub use stub::Input;

/// Map monitor-local logical coordinates (sent by the Gliff client) to global
/// CoreGraphics display coordinates in macOS points, clamped to the monitor so
/// the pointer stays inside the targeted display.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn logical_to_cg_points(monitor: &MonitorInfo, x: f64, y: f64) -> (f64, f64) {
    let (lw, lh) = monitor.logical_size();
    let max_x = f64::from(lw.saturating_sub(1));
    let max_y = f64::from(lh.saturating_sub(1));
    (
        f64::from(monitor.origin_x) + x.clamp(0.0, max_x),
        f64::from(monitor.origin_y) + y.clamp(0.0, max_y),
    )
}

/// Convert a Wayland-style pointer axis event into `(dy, dx, is_pixel)` for
/// `CGEventCreateScrollWheelEvent2`.
///
/// Wayland's vertical axis increases scrolling down while macOS CoreGraphics
/// vertical scroll deltas are positive when scrolling up (non-natural) and
/// negative when scrolling down, so both axes are negated to match natural
/// pointer direction.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn scroll_event_deltas(
    axis: Axis,
    value: f64,
    discrete: Option<i32>,
    stop: bool,
) -> Option<(i32, i32, bool)> {
    if stop && value == 0.0 && discrete.is_none() {
        return None;
    }
    if let Some(d) = discrete.filter(|&d| d != 0) {
        let lines = d.saturating_mul(-3);
        return Some(match axis {
            Axis::Vertical => (lines, 0, false),
            Axis::Horizontal => (0, lines, false),
        });
    }
    let px = (-value * 2.5).round() as i32;
    if px == 0 {
        return None;
    }
    Some(match axis {
        Axis::Vertical => (px, 0, true),
        Axis::Horizontal => (0, px, true),
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::HashSet;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, Context, Result};

    use super::{logical_to_cg_points, scroll_event_deltas};
    use crate::keymap::{
        evdev_modifier_flag, evdev_to_mac_keycode, evdev_to_mouse_button, MouseButton,
        FLAG_ALPHA_SHIFT,
    };
    use crate::macos_ffi;
    use crate::platform::{InputCmd, MonitorInfo};

    const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);
    const DOUBLE_CLICK_RADIUS_SQ: f64 = 25.0; // 5 pt radius

    const ALL_BUTTONS: [MouseButton; 5] = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::X1,
        MouseButton::X2,
    ];

    enum Msg {
        Cmd(InputCmd),
        Shutdown,
    }

    /// CoreGraphics `CGEventPost` injector running on its own thread.
    pub struct Input {
        tx: Sender<Msg>,
        thread: Option<JoinHandle<()>>,
    }

    impl Input {
        pub fn start(monitor: MonitorInfo) -> Result<Self> {
            let (tx, rx) = channel();
            let thread = std::thread::Builder::new()
                .name("gliff-input".into())
                .spawn(move || input_thread(monitor, rx))
                .context("failed to spawn input thread")?;
            Ok(Self {
                tx,
                thread: Some(thread),
            })
        }

        pub fn send(&self, cmd: InputCmd) -> Result<()> {
            self.tx
                .send(Msg::Cmd(cmd))
                .map_err(|_| anyhow!("input thread has stopped"))
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            let _ = self.tx.send(Msg::Shutdown);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn input_thread(monitor: MonitorInfo, rx: Receiver<Msg>) {
        if !crate::platform::check_permissions().accessibility {
            tracing::warn!(
                "macOS Accessibility permission not granted; keyboard/mouse events will be ignored by macOS until GliffOSX is enabled in System Settings -> Privacy & Security -> Accessibility"
            );
        }

        let (init_x, init_y) = {
            let mut x = f64::from(monitor.origin_x);
            let mut y = f64::from(monitor.origin_y);
            // SAFETY: Valid writable out pointers for CGEventGetLocation.
            unsafe {
                let _ = macos_ffi::gliff_cursor_pos(&mut x, &mut y);
            }
            (x, y)
        };

        let mut injector = Injector {
            monitor,
            keys: HashSet::new(),
            caps_lock: false,
            buttons: 0,
            pos_x: init_x,
            pos_y: init_y,
            last_click_btn: None,
            last_click_at: None,
            last_click_pos: (init_x, init_y),
            click_count: 1,
        };
        while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Cmd(cmd) => injector.handle(cmd),
                Msg::Shutdown => break,
            }
        }
        injector.release_all();
    }

    struct Injector {
        monitor: MonitorInfo,
        /// Evdev keycodes currently held down.
        keys: HashSet<u32>,
        caps_lock: bool,
        /// Bitmask of held mouse buttons (`MouseButton::bit`).
        buttons: u8,
        /// Last known pointer position in CoreGraphics points.
        pos_x: f64,
        pos_y: f64,
        last_click_btn: Option<MouseButton>,
        last_click_at: Option<Instant>,
        last_click_pos: (f64, f64),
        click_count: i32,
    }

    impl Injector {
        fn current_flags(&self) -> u64 {
            let mut flags = 0u64;
            for &code in &self.keys {
                if let Some(f) = evdev_modifier_flag(code) {
                    if f != FLAG_ALPHA_SHIFT {
                        flags |= f;
                    }
                }
            }
            if self.caps_lock {
                flags |= FLAG_ALPHA_SHIFT;
            }
            flags
        }

        fn handle(&mut self, cmd: InputCmd) {
            match cmd {
                InputCmd::SetMonitor(m) => self.monitor = m,
                InputCmd::Motion { x, y } => self.motion(x, y),
                InputCmd::Button { button, pressed } => {
                    if let Some(b) = evdev_to_mouse_button(button) {
                        self.button(b, pressed);
                    } else {
                        tracing::debug!(button, "unmapped mouse button");
                    }
                }
                InputCmd::Axis {
                    axis,
                    value,
                    discrete,
                    stop,
                } => {
                    if let Some((dy, dx, is_pixel)) =
                        scroll_event_deltas(axis, value, discrete, stop)
                    {
                        // SAFETY: Stateless CoreGraphics scroll event post.
                        unsafe {
                            macos_ffi::gliff_input_scroll(dy, dx, i32::from(is_pixel));
                        }
                    }
                }
                InputCmd::Key { code, pressed } => self.key(code, pressed),
                InputCmd::ReleaseAll => self.release_all(),
            }
        }

        fn motion(&mut self, x: f64, y: f64) {
            let (px, py) = logical_to_cg_points(&self.monitor, x, y);
            self.pos_x = px;
            self.pos_y = py;
            // SAFETY: Stateless CoreGraphics mouse move/drag event post.
            unsafe {
                macos_ffi::gliff_input_mouse_move(px, py, self.buttons);
            }
        }

        fn button(&mut self, button: MouseButton, pressed: bool) {
            let bit = button.bit();
            if pressed {
                self.buttons |= bit;
                let now = Instant::now();
                let dx = self.pos_x - self.last_click_pos.0;
                let dy = self.pos_y - self.last_click_pos.1;
                let within_streak = self.last_click_btn == Some(button)
                    && self
                        .last_click_at
                        .is_some_and(|t| now.duration_since(t) <= DOUBLE_CLICK_WINDOW)
                    && (dx * dx + dy * dy) <= DOUBLE_CLICK_RADIUS_SQ;
                if within_streak {
                    self.click_count = (self.click_count + 1).min(3);
                } else {
                    self.click_count = 1;
                }
                self.last_click_btn = Some(button);
                self.last_click_at = Some(now);
                self.last_click_pos = (self.pos_x, self.pos_y);
            } else {
                self.buttons &= !bit;
            }
            let count = self.click_count;
            // SAFETY: Stateless CoreGraphics mouse button event post.
            unsafe {
                macos_ffi::gliff_input_mouse_button(
                    self.pos_x,
                    self.pos_y,
                    button.cg_id(),
                    i32::from(pressed),
                    count,
                );
            }
        }

        fn key(&mut self, code: u32, pressed: bool) {
            let Some(mac_code) = evdev_to_mac_keycode(code) else {
                tracing::debug!(code, "unmapped key");
                return;
            };
            if code == 58 && pressed {
                self.caps_lock = !self.caps_lock;
            }
            if pressed {
                self.keys.insert(code);
            } else {
                self.keys.remove(&code);
            }
            let flags = self.current_flags();
            // SAFETY: Stateless CoreGraphics keyboard event post.
            unsafe {
                macos_ffi::gliff_input_key(mac_code, i32::from(pressed), flags);
            }
        }

        fn release_all(&mut self) {
            let held_keys: Vec<u32> = self.keys.drain().collect();
            for code in held_keys {
                if let Some(mac_code) = evdev_to_mac_keycode(code) {
                    // SAFETY: Releases each previously pressed key with cleared modifiers.
                    unsafe {
                        macos_ffi::gliff_input_key(mac_code, 0, 0);
                    }
                }
            }
            for button in ALL_BUTTONS {
                if self.buttons & button.bit() != 0 {
                    // SAFETY: Releases each previously held mouse button.
                    unsafe {
                        macos_ffi::gliff_input_mouse_button(
                            self.pos_x,
                            self.pos_y,
                            button.cg_id(),
                            0,
                            1,
                        );
                    }
                }
            }
            self.buttons = 0;
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    #![allow(dead_code)]

    use anyhow::{bail, Result};

    use crate::platform::{InputCmd, MonitorInfo};

    /// Placeholder; CoreGraphics input exists only on macOS.
    pub struct Input {
        _private: (),
    }

    impl Input {
        pub fn start(_monitor: MonitorInfo) -> Result<Self> {
            bail!("macOS only")
        }

        pub fn send(&self, _cmd: InputCmd) -> Result<()> {
            bail!("macOS only")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(
        width: u32,
        height: u32,
        logical_width: u32,
        logical_height: u32,
        scale: f32,
        origin_x: i32,
        origin_y: i32,
    ) -> MonitorInfo {
        MonitorInfo {
            name: "DISPLAY1".into(),
            width,
            height,
            logical_width,
            logical_height,
            scale,
            origin_x,
            origin_y,
            primary: origin_x == 0 && origin_y == 0,
            display_id: 1,
        }
    }

    #[test]
    fn retina_logical_coordinates_map_directly_to_cg_points() {
        // 14" MacBook Pro Retina: 3024x1964 physical, 1512x982 logical @ 2x
        let m = monitor(3024, 1964, 1512, 982, 2.0, 0, 0);
        assert_eq!(logical_to_cg_points(&m, 0.0, 0.0), (0.0, 0.0));
        assert_eq!(logical_to_cg_points(&m, 500.5, 250.0), (500.5, 250.0));
        assert_eq!(logical_to_cg_points(&m, 5000.0, -10.0), (1511.0, 0.0));
    }

    #[test]
    fn secondary_monitor_with_negative_origin_maps_correctly() {
        let m = monitor(1920, 1080, 1920, 1080, 1.0, -1920, -120);
        assert_eq!(
            logical_to_cg_points(&m, 800.0, 400.0),
            (-1920.0 + 800.0, -120.0 + 400.0)
        );
    }

    #[test]
    fn discrete_and_smooth_scroll_deltas() {
        assert_eq!(
            scroll_event_deltas(Axis::Vertical, 10.0, Some(1), false),
            Some((-3, 0, false))
        );
        assert_eq!(
            scroll_event_deltas(Axis::Vertical, -10.0, Some(-2), false),
            Some((6, 0, false))
        );
        assert_eq!(
            scroll_event_deltas(Axis::Horizontal, 10.0, Some(1), false),
            Some((0, -3, false))
        );
        assert_eq!(
            scroll_event_deltas(Axis::Vertical, 10.0, None, false),
            Some((-25, 0, true))
        );
        assert_eq!(scroll_event_deltas(Axis::Vertical, 0.0, None, true), None);
        assert_eq!(scroll_event_deltas(Axis::Vertical, 0.05, None, false), None);
    }
}
