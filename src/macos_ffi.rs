//! Safe-wrapper FFI declarations matching `native/macos_bridge.h`.

#![allow(dead_code)]

use std::ffi::{c_char, c_void};

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GliffDisplayInfo {
    pub display_id: u32,
    pub width: u32,
    pub height: u32,
    pub logical_width: u32,
    pub logical_height: u32,
    pub origin_x: i32,
    pub origin_y: i32,
    pub scale: f32,
    pub primary: i32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct GliffBuf {
    pub data: *mut u8,
    pub len: usize,
}

impl Default for GliffBuf {
    fn default() -> Self {
        Self {
            data: std::ptr::null_mut(),
            len: 0,
        }
    }
}

impl GliffBuf {
    /// Copy the buffer contents into a Rust `Vec<u8>` and free the C allocation.
    ///
    /// # Safety
    /// `self` must have been populated by a `gliff_*` bridge call and not yet freed.
    pub unsafe fn into_vec(self) -> Vec<u8> {
        let v = if self.data.is_null() || self.len == 0 {
            Vec::new()
        } else {
            // SAFETY: Caller guarantees `self.data` is valid for `self.len` bytes.
            unsafe { std::slice::from_raw_parts(self.data, self.len) }.to_vec()
        };
        // SAFETY: Matches `malloc`/`calloc` in `native/macos_bridge.m`.
        unsafe { gliff_buf_free(self) };
        v
    }
}

pub type GliffFrameCallback = extern "C" fn(*mut c_void, *mut c_void, u32, u32);
pub type GliffStopCallback = extern "C" fn(*mut c_void, *const c_char);
pub type GliffTrayMenuOpenCallback = extern "C" fn(*mut c_void);
pub type GliffTrayActionCallback = extern "C" fn(*mut c_void, i32);

extern "C" {
    pub fn gliff_buf_free(buf: GliffBuf);

    pub fn gliff_has_screen_capture_access() -> i32;
    pub fn gliff_request_screen_capture_access() -> i32;
    pub fn gliff_has_accessibility_access(prompt: i32) -> i32;
    pub fn gliff_begin_user_activity() -> *mut c_void;
    pub fn gliff_end_user_activity(token: *mut c_void);
    pub fn gliff_prompt_yes_no(
        title: *const c_char,
        message: *const c_char,
        timeout_secs: u32,
    ) -> i32;

    pub fn gliff_list_displays(out: *mut GliffDisplayInfo, cap: u32) -> i32;

    pub fn gliff_metal_create(
        shader_src: *const c_char,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> *mut c_void;
    pub fn gliff_metal_destroy(dev: *mut c_void);
    pub fn gliff_metal_adapter_name(dev: *mut c_void, out_buf: *mut c_char, out_cap: usize);

    pub fn gliff_pixel_buffer_retain(pb: *mut c_void);
    pub fn gliff_pixel_buffer_release(pb: *mut c_void);
    pub fn gliff_pixel_buffer_read_bgra(
        pb: *mut c_void,
        dst: *mut u8,
        dst_cap: usize,
        out_w: *mut u32,
        out_h: *mut u32,
    ) -> i32;
    pub fn gliff_create_bgra_pixel_buffer(width: u32, height: u32) -> *mut c_void;
    pub fn gliff_metal_blit_subrect(
        metal_dev: *mut c_void,
        src_bgra_pb: *mut c_void,
        dst_bgra_pb: *mut c_void,
        dst_x: i32,
        dst_y: i32,
        dst_w: i32,
        dst_h: i32,
    ) -> i32;

    pub fn gliff_sc_stream_start(
        display_id: u32,
        width: u32,
        height: u32,
        max_fps: u32,
        on_frame: GliffFrameCallback,
        on_stop: GliffStopCallback,
        ctx: *mut c_void,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> *mut c_void;
    pub fn gliff_sc_stream_stop(stream: *mut c_void);

    pub fn gliff_vt_probe(
        name_buf: *mut c_char,
        name_cap: usize,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> i32;
    pub fn gliff_vt_encoder_create(
        metal_dev: *mut c_void,
        width: u32,
        height: u32,
        bitrate: u32,
        framerate: u32,
        dual: i32,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> *mut c_void;
    pub fn gliff_vt_encoder_destroy(enc: *mut c_void);
    pub fn gliff_vt_encoder_set_rate(enc: *mut c_void, bitrate: u32, framerate: u32);
    pub fn gliff_vt_encoder_encode(
        enc: *mut c_void,
        src_bgra_pb: *mut c_void,
        force_keyframe: i32,
        out_main: *mut GliffBuf,
        out_aux: *mut GliffBuf,
        out_is_keyframe: *mut i32,
        err_buf: *mut c_char,
        err_cap: usize,
    ) -> i32;

    pub fn gliff_input_key(keycode: u16, pressed: i32, cg_flags: u64);
    pub fn gliff_input_mouse_move(x: f64, y: f64, held_buttons_mask: u8);
    pub fn gliff_input_mouse_button(x: f64, y: f64, button_id: u8, pressed: i32, click_count: i32);
    pub fn gliff_input_scroll(dy: i32, dx: i32, is_pixel: i32);
    pub fn gliff_cursor_pos(out_x: *mut f64, out_y: *mut f64) -> i32;
    pub fn gliff_cursor_shape(
        out_w: *mut u32,
        out_h: *mut u32,
        out_hot_x: *mut i32,
        out_hot_y: *mut i32,
        out_argb: *mut GliffBuf,
    ) -> i32;

    pub fn gliff_pb_change_count() -> i64;
    pub fn gliff_pb_is_own_source() -> i32;
    pub fn gliff_pb_probe(has_text: *mut i32, has_png: *mut i32, out_files_nul: *mut GliffBuf);
    pub fn gliff_pb_read_text(out_text: *mut GliffBuf) -> i32;
    pub fn gliff_pb_read_png(out_png: *mut GliffBuf) -> i32;
    pub fn gliff_pb_write_text(data: *const u8, len: usize, mark_own_source: i32) -> i64;
    pub fn gliff_pb_write_png(data: *const u8, len: usize, mark_own_source: i32) -> i64;
    pub fn gliff_pb_write_files(
        paths: *const *const c_char,
        count: usize,
        mark_own_source: i32,
    ) -> i64;

    pub fn gliff_tray_run(
        on_menu_open: GliffTrayMenuOpenCallback,
        on_action: GliffTrayActionCallback,
        ctx: *mut c_void,
    );
    pub fn gliff_tray_stop();
    pub fn gliff_tray_set_badge(active_sessions: i32, perms_ok: i32, tooltip: *const c_char);
    pub fn gliff_tray_menu_clear();
    pub fn gliff_tray_menu_add_item(
        title: *const c_char,
        action_id: i32,
        enabled: i32,
        checked: i32,
    );
    pub fn gliff_tray_menu_add_separator();
    pub fn gliff_open_url(url: *const c_char);
    pub fn gliff_open_path(path: *const c_char);
    pub fn gliff_show_client_window();
    pub fn gliff_notify_info(title: *const c_char, message: *const c_char, timeout_secs: u32);
}

/// Convert a C error buffer filled by `macos_bridge.m` into a Rust `String`.
pub fn c_buf_to_string(buf: &[c_char]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}
