//! Shared platform-independent types and contracts between the session loop
//! and the macOS ScreenCaptureKit, Metal/VideoToolbox GPU, CoreGraphics input,
//! and NSPasteboard clipboard backends.

use std::path::PathBuf;

use anyhow::Result;

/// Metadata for a macOS display output.
#[derive(Debug, Clone)]
pub struct MonitorInfo {
    /// Output name advertised to the Gliff client (e.g. `"DISPLAY1"` or `"ALL"`).
    pub name: String,
    /// Physical capture width in pixels (backing pixel resolution).
    pub width: u32,
    /// Physical capture height in pixels (backing pixel resolution).
    pub height: u32,
    /// Display backing scale factor (e.g. `1.0` on standard displays, `2.0` on Retina).
    pub scale: f32,
    /// Top-left X coordinate in CoreGraphics global display space (logical points).
    pub origin_x: i32,
    /// Top-left Y coordinate in CoreGraphics global display space (logical points).
    pub origin_y: i32,
    /// Logical width in CoreGraphics points (`CGDisplayBounds.size.width`).
    pub logical_width: u32,
    /// Logical height in CoreGraphics points (`CGDisplayBounds.size.height`).
    pub logical_height: u32,
    /// True if this is the primary macOS display (`CGDisplayIsMain`).
    pub primary: bool,
    /// Native `CGDirectDisplayID` (`0` for the synthetic `"ALL"` composite desktop).
    pub display_id: u32,
}

#[allow(dead_code)]
impl MonitorInfo {
    /// Logical extent in macOS points.
    pub fn logical_size(&self) -> (u32, u32) {
        if self.logical_width > 0 && self.logical_height > 0 {
            (self.logical_width, self.logical_height)
        } else {
            let s = self.scale.max(0.5);
            (
                (self.width as f32 / s).round().max(1.0) as u32,
                (self.height as f32 / s).round().max(1.0) as u32,
            )
        }
    }
}

/// Video encoder configuration (mirrors `gliff_vk::EncoderSettings`).
#[derive(Debug, Clone)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    /// Target bitrate in bits per second (average/CBR), per stream.
    pub bitrate: u32,
    pub framerate: u32,
    /// Rate-control VBV buffer window in milliseconds.
    pub vbv_ms: u32,
}

impl EncoderSettings {
    /// Fit `(w, h)` inside `max` preserving aspect ratio, rounding down to
    /// even dimensions (required by 4:2:0 chroma).
    pub fn fit_extent(w: u32, h: u32, max: (u32, u32)) -> (u32, u32) {
        let w = w.max(2) & !1;
        let h = h.max(2) & !1;
        if w <= max.0 && h <= max.1 {
            return (w, h);
        }
        let sx = max.0 as f64 / w as f64;
        let sy = max.1 as f64 / h as f64;
        let s = sx.min(sy);
        let fw = ((w as f64 * s).floor() as u32).clamp(2, max.0) & !1;
        let fh = ((h as f64 * s).floor() as u32).clamp(2, max.1) & !1;
        (fw.max(2), fh.max(2))
    }
}

/// Output of one encoded video frame (main 4:2:0 + optional aux 4:2:0 for AVC444).
pub struct EncodedFrame {
    pub main: Vec<u8>,
    pub aux: Option<Vec<u8>>,
    pub keyframe: bool,
}

/// Raw packed BGRA frame in CPU memory (for `gliff-sw` CPU fallback).
pub struct BgraImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

/// Events produced by the display capture thread.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum CaptureEvent {
    Frame(crate::capture::CapturedFrame),
    CursorShape {
        width: u32,
        height: u32,
        hot_x: i32,
        hot_y: i32,
        /// Straight B8G8R8A8 pixels (`width * height * 4` bytes).
        argb: Vec<u8>,
    },
    CursorPos {
        x: f64,
        y: f64,
        visible: bool,
    },
    /// Output resolution or scale changed; new monitor geometry attached.
    #[allow(dead_code)]
    MonitorChanged(MonitorInfo),
    Stopped,
    Error(String),
}

/// Commands sent from the session loop to the input injector.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone)]
pub enum InputCmd {
    SetMonitor(MonitorInfo),
    Key {
        code: u32,
        pressed: bool,
    },
    Motion {
        x: f64,
        y: f64,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    Axis {
        axis: gliff_proto::Axis,
        value: f64,
        discrete: Option<i32>,
        stop: bool,
    },
    ReleaseAll,
}

/// Clipboard events coming from the local macOS pasteboard listener.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug)]
pub enum LocalClipboardEvent {
    /// Local macOS `NSPasteboard` contents changed.
    Changed {
        mime_types: Vec<String>,
        /// File paths if file URLs are present on the pasteboard.
        files: Vec<PathBuf>,
    },
}

/// Default per-user config/data directory (`~/Library/Application Support/gliff-osx`
/// on macOS, `~/.local/share/gliff-osx` on Linux).
pub fn data_dir() -> Result<PathBuf> {
    let base = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .ok_or_else(|| anyhow::anyhow!("could not determine user data directory"))?;
    Ok(base.join("gliff-osx"))
}

/// Optional system-wide data directory (`/Library/Application Support/gliff-osx`).
pub fn system_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/gliff-osx")
    }
    #[cfg(not(target_os = "macos"))]
    {
        PathBuf::from("/var/lib/gliff-osx")
    }
}

/// macOS TCC permission status for Screen Recording and Accessibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacPermissions {
    pub screen_recording: bool,
    pub accessibility: bool,
}

/// Query macOS Screen Recording (`CGPreflightScreenCaptureAccess`) and
/// Accessibility (`AXIsProcessTrusted`) TCC permissions without prompting.
#[cfg(target_os = "macos")]
pub fn check_permissions() -> MacPermissions {
    MacPermissions {
        // SAFETY: Stateless macOS Screen Recording TCC preflight C call.
        screen_recording: unsafe { crate::macos_ffi::gliff_has_screen_capture_access() != 0 },
        // SAFETY: Stateless macOS Accessibility TCC preflight C call.
        accessibility: unsafe { crate::macos_ffi::gliff_has_accessibility_access(0) != 0 },
    }
}

#[cfg(not(target_os = "macos"))]
pub fn check_permissions() -> MacPermissions {
    MacPermissions {
        screen_recording: false,
        accessibility: false,
    }
}

/// Trigger macOS Screen Recording and Accessibility permission prompts if missing.
#[cfg(target_os = "macos")]
pub fn request_permissions() -> MacPermissions {
    // SAFETY: Stateless macOS Screen Recording TCC prompt C call.
    let screen_recording = unsafe { crate::macos_ffi::gliff_request_screen_capture_access() != 0 };
    // SAFETY: Stateless macOS Accessibility TCC prompt C call.
    let accessibility = unsafe { crate::macos_ffi::gliff_has_accessibility_access(1) != 0 };
    MacPermissions {
        screen_recording,
        accessibility,
    }
}

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
pub fn request_permissions() -> MacPermissions {
    check_permissions()
}

/// Prevent macOS App Nap while a client session is actively streaming so frame
/// pacing stays smooth at 60 fps without holding power assertions while idle.
pub struct ActiveSessionGuard {
    #[cfg(target_os = "macos")]
    token: *mut std::ffi::c_void,
}

impl ActiveSessionGuard {
    pub fn enable() -> Self {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: Calls NSProcessInfo beginActivityWithOptions in native bridge;
            // paired with gliff_end_user_activity in Drop.
            let token = unsafe { crate::macos_ffi::gliff_begin_user_activity() };
            Self { token }
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self {}
        }
    }
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        if !self.token.is_null() {
            // SAFETY: `self.token` was returned by `gliff_begin_user_activity` and is
            // ended once here.
            unsafe {
                crate::macos_ffi::gliff_end_user_activity(self.token);
            }
            self.token = std::ptr::null_mut();
        }
    }
}

/// Outcome of an interactive macOS desktop Yes/No confirmation dialog.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOutcome {
    /// The local macOS user explicitly clicked Allow / Yes.
    Approved,
    /// The local macOS user clicked Deny / No or dismissed the dialog.
    Denied,
    /// No response was received before the timeout elapsed.
    TimedOut,
    /// No interactive desktop session is available (or non-macOS host).
    Unavailable,
}

/// Display a native top-most confirmation alert on macOS via
/// `CFUserNotificationDisplayAlert`, defaulting to **Deny** and automatically
/// closing after `timeout_secs` seconds.
///
/// Works cleanly both when running interactively and from a LaunchAgent.
#[cfg(target_os = "macos")]
pub fn prompt_yes_no(title: &str, message: &str, timeout_secs: u32) -> PromptOutcome {
    use std::ffi::CString;

    let Ok(c_title) = CString::new(title.replace('\0', " ")) else {
        return PromptOutcome::Unavailable;
    };
    let Ok(c_message) = CString::new(message.replace('\0', " ")) else {
        return PromptOutcome::Unavailable;
    };
    // SAFETY: Both pointers are valid NUL-terminated UTF-8 strings for the duration of the call.
    let code = unsafe {
        crate::macos_ffi::gliff_prompt_yes_no(c_title.as_ptr(), c_message.as_ptr(), timeout_secs)
    };
    match code {
        1 => PromptOutcome::Approved,
        2 => PromptOutcome::TimedOut,
        0 => PromptOutcome::Denied,
        _ => PromptOutcome::Unavailable,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn prompt_yes_no(_title: &str, _message: &str, _timeout_secs: u32) -> PromptOutcome {
    PromptOutcome::Unavailable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_extent_preserves_aspect_and_even_size() {
        assert_eq!(
            EncoderSettings::fit_extent(1920, 1080, (4096, 4096)),
            (1920, 1080)
        );
        assert_eq!(
            EncoderSettings::fit_extent(5120, 2880, (4096, 4096)),
            (4096, 2304)
        );
        assert_eq!(
            EncoderSettings::fit_extent(3024, 1964, (4096, 4096)),
            (3024, 1964)
        );
        assert_eq!(
            EncoderSettings::fit_extent(1921, 1081, (4096, 4096)),
            (1920, 1080)
        );
        let (w, h) = EncoderSettings::fit_extent(3840, 2160, (1920, 1080));
        assert_eq!((w, h), (1920, 1080));
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }
}
