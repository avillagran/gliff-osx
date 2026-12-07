#ifndef GLIFF_MACOS_BRIDGE_H
#define GLIFF_MACOS_BRIDGE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t logical_width;
    uint32_t logical_height;
    int32_t origin_x;
    int32_t origin_y;
    float scale;
    int32_t primary;
} GliffDisplayInfo;

typedef struct {
    uint8_t *data;
    size_t len;
} GliffBuf;

void gliff_buf_free(GliffBuf buf);

// TCC permissions, App Nap guard, native alert
int32_t gliff_has_screen_capture_access(void);
int32_t gliff_request_screen_capture_access(void);
int32_t gliff_has_accessibility_access(int32_t prompt);
void *gliff_begin_user_activity(void);
void gliff_end_user_activity(void *token);
// Returns: 1 = Approved, 0 = Denied, 2 = TimedOut, -1 = Unavailable
int32_t gliff_prompt_yes_no(const char *title, const char *message, uint32_t timeout_secs);

// Displays
int32_t gliff_list_displays(GliffDisplayInfo *out, uint32_t cap);

// Metal device & shader pipelines
void *gliff_metal_create(const char *shader_src, char *err_buf, size_t err_cap);
void gliff_metal_destroy(void *dev);
void gliff_metal_adapter_name(void *dev, char *out_buf, size_t out_cap);

// CVPixelBuffer helpers
void gliff_pixel_buffer_retain(void *pb);
void gliff_pixel_buffer_release(void *pb);
int32_t gliff_pixel_buffer_read_bgra(
    void *pb,
    uint8_t *dst,
    size_t dst_cap,
    uint32_t *out_w,
    uint32_t *out_h
);
void *gliff_create_bgra_pixel_buffer(uint32_t width, uint32_t height);
int32_t gliff_metal_blit_subrect(
    void *metal_dev,
    void *src_bgra_pb,
    void *dst_bgra_pb,
    int32_t dst_x,
    int32_t dst_y,
    int32_t dst_w,
    int32_t dst_h
);

// ScreenCaptureKit stream
typedef void (*GliffFrameCallback)(void *ctx, void *cv_pixel_buffer, uint32_t w, uint32_t h);
typedef void (*GliffStopCallback)(void *ctx, const char *err_msg);

void *gliff_sc_stream_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t max_fps,
    GliffFrameCallback on_frame,
    GliffStopCallback on_stop,
    void *ctx,
    char *err_buf,
    size_t err_cap
);
void gliff_sc_stream_stop(void *stream);

// VideoToolbox + Metal 4:4:4 GPU encoder
int32_t gliff_vt_probe(char *name_buf, size_t name_cap, char *err_buf, size_t err_cap);
void *gliff_vt_encoder_create(
    void *metal_dev,
    uint32_t width,
    uint32_t height,
    uint32_t bitrate,
    uint32_t framerate,
    int32_t dual,
    char *err_buf,
    size_t err_cap
);
void gliff_vt_encoder_destroy(void *enc);
void gliff_vt_encoder_set_rate(void *enc, uint32_t bitrate, uint32_t framerate);
int32_t gliff_vt_encoder_encode(
    void *enc,
    void *src_bgra_pb,
    int32_t force_keyframe,
    GliffBuf *out_main,
    GliffBuf *out_aux,
    int32_t *out_is_keyframe,
    char *err_buf,
    size_t err_cap
);

// CoreGraphics input & cursor
void gliff_input_key(uint16_t keycode, int32_t pressed, uint64_t cg_flags);
void gliff_input_mouse_move(double x, double y, uint8_t held_buttons_mask);
void gliff_input_mouse_button(
    double x,
    double y,
    uint8_t button_id,
    int32_t pressed,
    int32_t click_count
);
void gliff_input_scroll(int32_t dy, int32_t dx, int32_t is_pixel);
int32_t gliff_cursor_pos(double *out_x, double *out_y);
// Returns 1 if cursor shape retrieved into out_argb (caller frees with gliff_buf_free), 0 if unavailable.
int32_t gliff_cursor_shape(
    uint32_t *out_w,
    uint32_t *out_h,
    int32_t *out_hot_x,
    int32_t *out_hot_y,
    GliffBuf *out_argb
);

// NSPasteboard clipboard
int64_t gliff_pb_change_count(void);
int32_t gliff_pb_is_own_source(void);
void gliff_pb_probe(int32_t *has_text, int32_t *has_png, GliffBuf *out_files_nul);
int32_t gliff_pb_read_text(GliffBuf *out_text);
int32_t gliff_pb_read_png(GliffBuf *out_png);
int64_t gliff_pb_write_text(const uint8_t *data, size_t len, int32_t mark_own_source);
int64_t gliff_pb_write_png(const uint8_t *data, size_t len, int32_t mark_own_source);
int64_t gliff_pb_write_files(const char *const *paths, size_t count, int32_t mark_own_source);

// Menu bar status item (NSStatusItem) & desktop helpers
typedef void (*GliffTrayMenuOpenCallback)(void *ctx);
typedef void (*GliffTrayActionCallback)(void *ctx, int32_t action_id);

void gliff_tray_run(
    GliffTrayMenuOpenCallback on_menu_open,
    GliffTrayActionCallback on_action,
    void *ctx
);
void gliff_tray_stop(void);
void gliff_tray_set_badge(int32_t active_sessions, int32_t perms_ok, const char *tooltip);
void gliff_tray_menu_clear(void);
void gliff_tray_menu_add_item(
    const char *title,
    int32_t action_id,
    int32_t enabled,
    int32_t checked
);
void gliff_tray_menu_add_separator(void);
void gliff_open_url(const char *url);
void gliff_open_path(const char *path);
void gliff_show_client_window(void);
void gliff_notify_info(const char *title, const char *message, uint32_t timeout_secs);

#ifdef __cplusplus
}
#endif

#endif // GLIFF_MACOS_BRIDGE_H
