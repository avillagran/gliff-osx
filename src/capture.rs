//! Display capture on macOS through ScreenCaptureKit + Metal compositing.
//!
//! Each physical display is captured by at most one `SCStream` inside a
//! process-wide [`SharedFeed`] hub and fanned out as zero-copy reference-counted
//! `CVPixelBuffer` handles (`Arc<PixelBufferHandle>`) to every subscribed client
//! (`mac`, `2@mac`, `all@mac`, or simultaneous Linux machines).
//!
//! Hardware cursor position and shape are tracked alongside frames and emitted
//! as [`CaptureEvent::CursorShape`] / [`CaptureEvent::CursorPos`].

use anyhow::{bail, Result};

use crate::platform::MonitorInfo;

#[cfg(target_os = "macos")]
pub use mac::{list_monitors, CapturedFrame, Capturer, SharedDevice};
#[cfg(not(target_os = "macos"))]
pub use stub::{list_monitors, CapturedFrame, Capturer, SharedDevice};

/// Pick the monitor to capture by name and return it with the full list.
pub fn select_monitor(name: Option<&str>) -> Result<(MonitorInfo, Vec<MonitorInfo>)> {
    let monitors = list_monitors()?;
    let chosen = pick_monitor(&monitors, name)?;
    Ok((chosen, monitors))
}

/// Pick the monitor sitting on `side` (`left`, `right`, `above`, `below`) of
/// the macOS desktop for `--control` edge-driving mode.
pub fn select_edge_monitor(side: &str) -> Result<MonitorInfo> {
    let monitors = list_monitors()?;
    pick_edge_monitor(&monitors, side)
}

fn pick_edge_monitor(monitors: &[MonitorInfo], side: &str) -> Result<MonitorInfo> {
    if monitors.is_empty() {
        bail!("no displays attached to macOS");
    }
    let chosen = match side.trim().to_ascii_lowercase().as_str() {
        "left" => monitors.iter().min_by_key(|m| m.origin_x),
        "right" => monitors
            .iter()
            .max_by_key(|m| m.origin_x + m.logical_size().0 as i32),
        "above" => monitors.iter().min_by_key(|m| m.origin_y),
        "below" => monitors
            .iter()
            .max_by_key(|m| m.origin_y + m.logical_size().1 as i32),
        other => bail!("invalid --control side {other:?} (expected left, right, above, or below)"),
    };
    Ok(chosen.expect("monitors is non-empty").clone())
}

/// Selection logic behind [`select_monitor`], separated for testing.
///
/// Accepts:
/// - `None`, `""`, `"auto"`, or `"primary"` -> primary display (or first)
/// - `"all"`, `"both"`, or `"combined"` -> synthetic bounding-box desktop
///   spanning every attached display (`name = "ALL"`)
/// - Output name (`DISPLAY1`, `display2`)
/// - Shorthand 1-based index or prefix (`1`, `2`, `m2`, `monitor2`, `display2`)
fn pick_monitor(monitors: &[MonitorInfo], name: Option<&str>) -> Result<MonitorInfo> {
    if monitors.is_empty() {
        bail!("no displays attached to macOS");
    }
    let wanted = name.map(str::trim).filter(|n| {
        !n.is_empty() && !n.eq_ignore_ascii_case("auto") && !n.eq_ignore_ascii_case("primary")
    });
    match wanted {
        None => Ok(monitors
            .iter()
            .find(|m| m.primary)
            .unwrap_or(&monitors[0])
            .clone()),
        Some(wanted)
            if wanted.eq_ignore_ascii_case("all")
                || wanted.eq_ignore_ascii_case("both")
                || wanted.eq_ignore_ascii_case("combined") =>
        {
            if monitors.len() == 1 {
                Ok(monitors[0].clone())
            } else {
                Ok(composite_monitor(monitors)?.0)
            }
        }
        Some(wanted) => {
            let key = normalize_output_name(wanted);
            if let Some(m) = monitors
                .iter()
                .find(|m| normalize_output_name(&m.name) == key)
            {
                return Ok(m.clone());
            }
            if let Some(idx) = parse_monitor_index(&key) {
                let display_name = format!("DISPLAY{idx}");
                if let Some(m) = monitors
                    .iter()
                    .find(|m| normalize_output_name(&m.name) == display_name)
                {
                    return Ok(m.clone());
                }
                if let Some(m) = idx.checked_sub(1).and_then(|i| monitors.get(i)) {
                    return Ok(m.clone());
                }
            }
            let names: Vec<&str> = monitors.iter().map(|m| m.name.as_str()).collect();
            bail!(
                "display {wanted:?} not found (available: {}, or `all`)",
                names.join(", ")
            )
        }
    }
}

/// Build a synthetic bounding-box [`MonitorInfo`] (`name = "ALL"`) spanning all
/// active macOS displays in global point space, rendered at a unified composite
/// backing scale capped to fit within `(4096, 4096)`.
pub(crate) fn composite_monitor(
    monitors: &[MonitorInfo],
) -> Result<(MonitorInfo, Vec<MonitorInfo>)> {
    if monitors.is_empty() {
        bail!("no displays attached to macOS");
    }
    let min_x = monitors.iter().map(|m| m.origin_x).min().unwrap_or(0);
    let min_y = monitors.iter().map(|m| m.origin_y).min().unwrap_or(0);
    let max_x = monitors
        .iter()
        .map(|m| m.origin_x + m.logical_size().0 as i32)
        .max()
        .unwrap_or(0);
    let max_y = monitors
        .iter()
        .map(|m| m.origin_y + m.logical_size().1 as i32)
        .max()
        .unwrap_or(0);

    let logical_w = (max_x - min_x).max(2) as u32;
    let logical_h = (max_y - min_y).max(2) as u32;

    // Prefer the highest display backing scale if the resulting canvas fits within
    // VideoToolbox's 4096x4096 hardware ceiling; otherwise scale cleanly to fit.
    let max_scale = monitors
        .iter()
        .map(|m| m.scale)
        .fold(1.0f32, f32::max)
        .clamp(1.0, 2.0);
    let fit_scale = (4096.0 / logical_w as f32)
        .min(4096.0 / logical_h as f32)
        .min(max_scale)
        .max(0.5);
    let width = (((logical_w as f32 * fit_scale).round() as u32).clamp(2, 4096)) & !1;
    let height = (((logical_h as f32 * fit_scale).round() as u32).clamp(2, 4096)) & !1;
    let effective_scale = width as f32 / logical_w as f32;

    let bounds = MonitorInfo {
        name: "ALL".into(),
        width,
        height,
        logical_width: logical_w,
        logical_height: logical_h,
        scale: effective_scale,
        origin_x: min_x,
        origin_y: min_y,
        primary: true,
        display_id: 0,
    };
    Ok((bounds, monitors.to_vec()))
}

fn normalize_output_name(name: &str) -> String {
    name.trim().to_ascii_uppercase()
}

/// Parse a 1-based monitor index from forms like `"2"`, `"m2"`, `"monitor2"`,
/// `"display2"`. Returns `None` for zero or non-numeric names.
pub fn parse_monitor_index(s: &str) -> Option<usize> {
    let trimmed = s.trim();
    let rest = if let Some(r) = trimmed
        .strip_prefix("DISPLAY")
        .or_else(|| trimmed.strip_prefix("display"))
    {
        r
    } else if let Some(r) = trimmed
        .strip_prefix("MONITOR")
        .or_else(|| trimmed.strip_prefix("monitor"))
    {
        r
    } else if let Some(r) = trimmed
        .strip_prefix('M')
        .or_else(|| trimmed.strip_prefix('m'))
    {
        r
    } else {
        trimmed
    };
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: usize = rest.parse().ok()?;
    (idx >= 1).then_some(idx)
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(target_os = "macos")]
mod mac {
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context, Result};
    use tokio::sync::mpsc::UnboundedSender;

    use super::{composite_monitor, fnv1a_hash};
    use crate::macos_ffi::{self, c_buf_to_string, GliffBuf, GliffDisplayInfo};
    use crate::platform::{BgraImage, CaptureEvent, MonitorInfo};

    const SPLIT_METAL_SRC: &str = include_str!("../shaders/split.metal");
    const CURSOR_POLL_ACTIVE: Duration = Duration::from_millis(16);
    const CURSOR_POLL_IDLE: Duration = Duration::from_millis(120);
    const ACTIVE_WINDOW: Duration = Duration::from_millis(750);

    // -----------------------------------------------------------------------
    // Shared Metal device singleton
    // -----------------------------------------------------------------------

    struct MetalInner {
        raw: *mut c_void,
        name: String,
    }

    // SAFETY: `GliffMetalState` holds `MTLDevice`, `MTLCommandQueue`, compiled
    // compute pipelines, and a `CVMetalTextureCache`; Apple documents `MTLDevice`
    // and `MTLCommandQueue` as thread-safe.
    unsafe impl Send for MetalInner {}
    // SAFETY: `GliffMetalState` is shared read-only via `Arc` across Metal threads.
    unsafe impl Sync for MetalInner {}

    impl Drop for MetalInner {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                // SAFETY: `self.raw` was created by `gliff_metal_create`.
                unsafe { macos_ffi::gliff_metal_destroy(self.raw) };
                self.raw = std::ptr::null_mut();
            }
        }
    }

    static SHARED_METAL: OnceLock<Mutex<Option<Weak<MetalInner>>>> = OnceLock::new();

    #[derive(Clone)]
    pub struct SharedDevice {
        inner: Arc<MetalInner>,
    }

    impl SharedDevice {
        pub fn new() -> Result<Self> {
            let slot = SHARED_METAL.get_or_init(|| Mutex::new(None));
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = guard.as_ref().and_then(Weak::upgrade) {
                return Ok(Self { inner: existing });
            }

            let c_src = CString::new(SPLIT_METAL_SRC).context("NUL byte in split.metal")?;
            let mut err_buf = [0 as c_char; 256];
            // SAFETY: Valid NUL-terminated shader source and writable error buffer.
            let raw = unsafe {
                macos_ffi::gliff_metal_create(c_src.as_ptr(), err_buf.as_mut_ptr(), err_buf.len())
            };
            if raw.is_null() {
                bail!("Metal init failed: {}", c_buf_to_string(&err_buf));
            }
            let mut name_buf = [0 as c_char; 128];
            // SAFETY: `raw` is a live `GliffMetalState` handle.
            unsafe {
                macos_ffi::gliff_metal_adapter_name(raw, name_buf.as_mut_ptr(), name_buf.len());
            }
            let inner = Arc::new(MetalInner {
                raw,
                name: c_buf_to_string(&name_buf),
            });
            *guard = Some(Arc::downgrade(&inner));
            Ok(Self { inner })
        }

        pub fn adapter_name(&self) -> &str {
            &self.inner.name
        }

        pub fn raw_ptr(&self) -> *mut c_void {
            self.inner.raw
        }
    }

    // -----------------------------------------------------------------------
    // Reference-counted CVPixelBuffer frame wrapper
    // -----------------------------------------------------------------------

    pub(crate) struct PixelBufferHandle {
        ptr: *mut c_void,
    }

    // SAFETY: `CVPixelBufferRef` is a CoreFoundation reference-counted object whose
    // retain/release and read-only Metal/VideoToolbox consumption are thread-safe.
    unsafe impl Send for PixelBufferHandle {}
    // SAFETY: `PixelBufferHandle` only exposes read-only access to the immutable CVPixelBuffer.
    unsafe impl Sync for PixelBufferHandle {}

    impl PixelBufferHandle {
        /// Adopt ownership of an already-retained `CVPixelBufferRef`.
        ///
        /// # Safety
        /// `ptr` must be a non-null retained `CVPixelBufferRef`.
        unsafe fn from_retained(ptr: *mut c_void) -> Self {
            Self { ptr }
        }

        fn as_ptr(&self) -> *mut c_void {
            self.ptr
        }
    }

    impl Drop for PixelBufferHandle {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: Paired with the retain transferred into `from_retained`.
                unsafe { macos_ffi::gliff_pixel_buffer_release(self.ptr) };
                self.ptr = std::ptr::null_mut();
            }
        }
    }

    #[derive(Clone)]
    pub struct CapturedFrame {
        pb: Arc<PixelBufferHandle>,
        width: u32,
        height: u32,
    }

    impl CapturedFrame {
        pub fn extent(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        pub fn pixel_buffer_ptr(&self) -> *mut c_void {
            self.pb.as_ptr()
        }

        pub fn read_bgra(&self) -> Result<BgraImage> {
            let cap = self.width as usize * self.height as usize * 4;
            let mut pixels = vec![0u8; cap];
            let mut out_w = 0u32;
            let mut out_h = 0u32;
            // SAFETY: `self.pb` is a valid retained CVPixelBuffer; `pixels` has `cap` bytes.
            let rc = unsafe {
                macos_ffi::gliff_pixel_buffer_read_bgra(
                    self.pb.as_ptr(),
                    pixels.as_mut_ptr(),
                    pixels.len(),
                    &mut out_w,
                    &mut out_h,
                )
            };
            if rc != 0 {
                bail!("failed to read BGRA pixels from CVPixelBuffer");
            }
            pixels.truncate(out_w as usize * out_h as usize * 4);
            Ok(BgraImage {
                width: out_w as usize,
                height: out_h as usize,
                pixels,
            })
        }
    }

    // -----------------------------------------------------------------------
    // Display enumeration
    // -----------------------------------------------------------------------

    pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
        let mut raw = [GliffDisplayInfo::default(); 32];
        // SAFETY: `raw` is a valid writable array of 32 `GliffDisplayInfo` structs.
        let count = unsafe { macos_ffi::gliff_list_displays(raw.as_mut_ptr(), raw.len() as u32) };
        if count < 0 {
            bail!("CGGetActiveDisplayList failed");
        }
        let mut items: Vec<GliffDisplayInfo> = raw[..count as usize].to_vec();
        // Deterministic order: primary first, then left-to-right, top-to-bottom.
        items.sort_by_key(|d| (d.primary == 0, d.origin_x, d.origin_y, d.display_id));

        Ok(items
            .into_iter()
            .enumerate()
            .map(|(idx, d)| MonitorInfo {
                name: format!("DISPLAY{}", idx + 1),
                width: d.width,
                height: d.height,
                logical_width: d.logical_width,
                logical_height: d.logical_height,
                scale: d.scale,
                origin_x: d.origin_x,
                origin_y: d.origin_y,
                primary: d.primary != 0,
                display_id: d.display_id,
            })
            .collect())
    }

    // -----------------------------------------------------------------------
    // Process-wide SharedFeed hub (one SCStream per display_id)
    // -----------------------------------------------------------------------

    struct FeedState {
        seq: u64,
        latest: Option<CapturedFrame>,
        stopped: bool,
        error: Option<String>,
    }

    struct FeedInner {
        display_id: u32,
        state: Mutex<FeedState>,
        cv: Condvar,
    }

    struct SharedFeed {
        inner: Arc<FeedInner>,
        stream: Mutex<*mut c_void>,
    }

    // SAFETY: `stream` is only mutated under its Mutex during construction and Drop.
    unsafe impl Send for SharedFeed {}
    // SAFETY: All interior state in `SharedFeed` is synchronized via `Mutex` and `Condvar`.
    unsafe impl Sync for SharedFeed {}

    impl Drop for SharedFeed {
        fn drop(&mut self) {
            let ptr = {
                let mut g = self.stream.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::replace(&mut *g, std::ptr::null_mut())
            };
            if !ptr.is_null() {
                // SAFETY: Stops the ScreenCaptureKit stream and waits until callbacks cease
                // before `FeedInner` is released.
                unsafe { macos_ffi::gliff_sc_stream_stop(ptr) };
            }
            // Drop the Arc<FeedInner> clone that was handed to the C callback context.
            // SAFETY: Paired with `Arc::into_raw` in `SharedFeed::get_or_start`.
            let _ = unsafe { Arc::from_raw(Arc::as_ptr(&self.inner)) };
            if let Some(hub) = FEED_HUB.get() {
                let mut map = hub.lock().unwrap_or_else(|e| e.into_inner());
                map.retain(|_, w| w.strong_count() > 0);
            }
        }
    }

    extern "C" fn on_sc_frame(ctx: *mut c_void, pb: *mut c_void, w: u32, h: u32) {
        if ctx.is_null() || pb.is_null() {
            if !pb.is_null() {
                // SAFETY: Release orphaned retained buffer.
                unsafe { macos_ffi::gliff_pixel_buffer_release(pb) };
            }
            return;
        }
        // SAFETY: `ctx` is a valid `Arc<FeedInner>` kept alive until after `gliff_sc_stream_stop`.
        let feed = unsafe { &*(ctx as *const FeedInner) };
        // SAFETY: `pb` was retained by `macos_bridge.m` for Rust ownership.
        let handle = Arc::new(unsafe { PixelBufferHandle::from_retained(pb) });
        let frame = CapturedFrame {
            pb: handle,
            width: w,
            height: h,
        };
        let mut st = feed.state.lock().unwrap_or_else(|e| e.into_inner());
        st.seq = st.seq.wrapping_add(1);
        st.latest = Some(frame);
        feed.cv.notify_all();
    }

    extern "C" fn on_sc_stop(ctx: *mut c_void, err_msg: *const c_char) {
        if ctx.is_null() {
            return;
        }
        // SAFETY: `ctx` is a valid `Arc<FeedInner>` kept alive until after `gliff_sc_stream_stop`.
        let feed = unsafe { &*(ctx as *const FeedInner) };
        let msg = if err_msg.is_null() {
            None
        } else {
            // SAFETY: `err_msg` is a NUL-terminated UTF-8 string provided by `macos_bridge.m`.
            Some(
                unsafe { CStr::from_ptr(err_msg) }
                    .to_string_lossy()
                    .into_owned(),
            )
        };
        let mut st = feed.state.lock().unwrap_or_else(|e| e.into_inner());
        st.stopped = true;
        st.error = msg;
        feed.cv.notify_all();
    }

    static FEED_HUB: OnceLock<Mutex<HashMap<u32, Weak<SharedFeed>>>> = OnceLock::new();

    impl SharedFeed {
        fn get_or_start(monitor: &MonitorInfo) -> Result<Arc<Self>> {
            let hub = FEED_HUB.get_or_init(|| Mutex::new(HashMap::new()));
            let mut map = hub.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&monitor.display_id).and_then(Weak::upgrade) {
                let st = existing
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if !st.stopped {
                    drop(st);
                    return Ok(existing);
                }
            }

            let inner = Arc::new(FeedInner {
                display_id: monitor.display_id,
                state: Mutex::new(FeedState {
                    seq: 0,
                    latest: None,
                    stopped: false,
                    error: None,
                }),
                cv: Condvar::new(),
            });
            let ctx_ptr = Arc::into_raw(inner.clone()) as *mut c_void;
            let mut err_buf = [0 as c_char; 256];

            // SAFETY: `ctx_ptr` stays valid until after `gliff_sc_stream_stop` in Drop
            // (or is reclaimed immediately below if startup fails).
            let stream = unsafe {
                macos_ffi::gliff_sc_stream_start(
                    monitor.display_id,
                    monitor.width,
                    monitor.height,
                    60,
                    on_sc_frame,
                    on_sc_stop,
                    ctx_ptr,
                    err_buf.as_mut_ptr(),
                    err_buf.len(),
                )
            };
            if stream.is_null() {
                // SAFETY: Reclaim the Arc clone we minted for `ctx_ptr`.
                let _ = unsafe { Arc::from_raw(ctx_ptr as *const FeedInner) };
                bail!("ScreenCaptureKit failed: {}", c_buf_to_string(&err_buf));
            }

            let feed = Arc::new(SharedFeed {
                inner,
                stream: Mutex::new(stream),
            });
            map.insert(monitor.display_id, Arc::downgrade(&feed));
            tracing::info!(
                display_id = monitor.display_id,
                width = monitor.width,
                height = monitor.height,
                "started shared ScreenCaptureKit feed"
            );
            Ok(feed)
        }

        fn wait_for_frame(
            &self,
            last_seq: u64,
            timeout: Duration,
        ) -> Result<Option<(u64, CapturedFrame)>> {
            let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = self
                .inner
                .cv
                .wait_timeout_while(guard, timeout, |s| s.seq == last_seq && !s.stopped)
                .unwrap_or_else(|e| e.into_inner());
            if guard.stopped {
                if let Some(err) = &guard.error {
                    bail!("ScreenCaptureKit stream stopped: {err}");
                }
                bail!("ScreenCaptureKit stream stopped");
            }
            if guard.seq != last_seq {
                if let Some(f) = &guard.latest {
                    return Ok(Some((guard.seq, f.clone())));
                }
            }
            Ok(None)
        }

        fn latest(&self) -> Option<(u64, CapturedFrame)> {
            let guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.latest.as_ref().map(|f| (guard.seq, f.clone()))
        }

        fn display_id(&self) -> u32 {
            self.inner.display_id
        }
    }

    // -----------------------------------------------------------------------
    // Demand-driven Capturer (single display or `all@mac` GPU composite)
    // -----------------------------------------------------------------------

    struct Control {
        want_frame: bool,
        want_recapture: bool,
        last_activity: Instant,
        stop: bool,
    }

    pub struct Capturer {
        ctrl: Arc<(Mutex<Control>, Condvar)>,
        stop_flag: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Capturer {
        pub fn start(
            device: SharedDevice,
            monitor: MonitorInfo,
            tx: UnboundedSender<CaptureEvent>,
        ) -> Result<Self> {
            let ctrl = Arc::new((
                Mutex::new(Control {
                    want_frame: true,
                    want_recapture: false,
                    last_activity: Instant::now(),
                    stop: false,
                }),
                Condvar::new(),
            ));
            let stop_flag = Arc::new(AtomicBool::new(false));

            let thread = if monitor.name == "ALL" {
                let all = list_monitors()?;
                let (bounds, outputs) = composite_monitor(&all)?;
                let mut feeds = Vec::with_capacity(outputs.len());
                for m in &outputs {
                    feeds.push((m.clone(), SharedFeed::get_or_start(m)?));
                }
                let ctrl_c = ctrl.clone();
                let stop_c = stop_flag.clone();
                std::thread::Builder::new()
                    .name("gliff-composite".into())
                    .spawn(move || {
                        composite_loop(device, bounds, feeds, ctrl_c, stop_c, tx);
                    })
                    .context("spawn composite capture thread")?
            } else {
                let feed = SharedFeed::get_or_start(&monitor)?;
                let ctrl_c = ctrl.clone();
                let stop_c = stop_flag.clone();
                std::thread::Builder::new()
                    .name("gliff-capture".into())
                    .spawn(move || {
                        single_display_loop(monitor, feed, ctrl_c, stop_c, tx);
                    })
                    .context("spawn display capture thread")?
            };

            Ok(Self {
                ctrl,
                stop_flag,
                thread: Some(thread),
            })
        }

        pub fn request_frame(&self) -> Result<()> {
            let (lock, cv) = &*self.ctrl;
            let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
            c.want_frame = true;
            cv.notify_all();
            Ok(())
        }

        pub fn recapture(&self) -> Result<()> {
            let (lock, cv) = &*self.ctrl;
            let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
            c.want_recapture = true;
            cv.notify_all();
            Ok(())
        }

        pub fn notify_activity(&self) {
            let (lock, cv) = &*self.ctrl;
            let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
            c.last_activity = Instant::now();
            cv.notify_all();
        }
    }

    impl Drop for Capturer {
        fn drop(&mut self) {
            self.stop_flag.store(true, Ordering::Relaxed);
            let (lock, cv) = &*self.ctrl;
            {
                let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                c.stop = true;
                cv.notify_all();
            }
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    struct CursorTracker {
        last_pos: Option<(f64, f64, bool)>,
        last_shape_hash: u64,
        last_check: Instant,
    }

    impl CursorTracker {
        fn new() -> Self {
            Self {
                last_pos: None,
                last_shape_hash: 0,
                last_check: Instant::now() - Duration::from_secs(1),
            }
        }

        fn poll(
            &mut self,
            monitor: &MonitorInfo,
            active: bool,
            tx: &UnboundedSender<CaptureEvent>,
        ) {
            let interval = if active {
                CURSOR_POLL_ACTIVE
            } else {
                CURSOR_POLL_IDLE
            };
            if self.last_check.elapsed() < interval {
                return;
            }
            self.last_check = Instant::now();

            let mut gx = 0.0f64;
            let mut gy = 0.0f64;
            // SAFETY: Valid writable out pointers.
            let ok = unsafe { macos_ffi::gliff_cursor_pos(&mut gx, &mut gy) };
            if ok != 0 {
                let (lw, lh) = monitor.logical_size();
                let lx = gx - f64::from(monitor.origin_x);
                let ly = gy - f64::from(monitor.origin_y);
                let visible = lx >= 0.0 && ly >= 0.0 && lx < f64::from(lw) && ly < f64::from(lh);
                let clamped = (
                    lx.clamp(0.0, f64::from(lw.saturating_sub(1))),
                    ly.clamp(0.0, f64::from(lh.saturating_sub(1))),
                    visible,
                );
                let moved = self.last_pos.is_none_or(|(ox, oy, ov)| {
                    (ox - clamped.0).abs() > 0.25
                        || (oy - clamped.1).abs() > 0.25
                        || ov != clamped.2
                });
                if moved {
                    self.last_pos = Some(clamped);
                    let _ = tx.send(CaptureEvent::CursorPos {
                        x: clamped.0,
                        y: clamped.1,
                        visible: clamped.2,
                    });
                }
            }

            // Refresh cursor shape on first poll and when cursor is active.
            if self.last_shape_hash == 0 || active {
                let mut w = 0u32;
                let mut h = 0u32;
                let mut hx = 0i32;
                let mut hy = 0i32;
                let mut buf = GliffBuf::default();
                // SAFETY: Valid writable out pointers.
                let got = unsafe {
                    macos_ffi::gliff_cursor_shape(&mut w, &mut h, &mut hx, &mut hy, &mut buf)
                };
                if got != 0 {
                    // SAFETY: `buf` was populated by `gliff_cursor_shape`.
                    let argb = unsafe { buf.into_vec() };
                    let mut hash = fnv1a_hash(&argb);
                    hash ^= (u64::from(w) << 32) ^ u64::from(h);
                    hash ^= (hx as u64).wrapping_shl(16) ^ (hy as u64);
                    if hash != self.last_shape_hash && !argb.is_empty() {
                        self.last_shape_hash = hash;
                        let _ = tx.send(CaptureEvent::CursorShape {
                            width: w,
                            height: h,
                            hot_x: hx,
                            hot_y: hy,
                            argb,
                        });
                    }
                }
            }
        }
    }

    fn single_display_loop(
        monitor: MonitorInfo,
        feed: Arc<SharedFeed>,
        ctrl: Arc<(Mutex<Control>, Condvar)>,
        stop_flag: Arc<AtomicBool>,
        tx: UnboundedSender<CaptureEvent>,
    ) {
        let mut last_seq = 0u64;
        let mut cursor = CursorTracker::new();
        let (lock, cv) = &*ctrl;

        while !stop_flag.load(Ordering::Relaxed) {
            let (want_frame, want_recapture, active) = {
                let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                if c.stop {
                    break;
                }
                let active = c.last_activity.elapsed() < ACTIVE_WINDOW;
                if !c.want_frame && !c.want_recapture {
                    let wait = if active {
                        CURSOR_POLL_ACTIVE
                    } else {
                        CURSOR_POLL_IDLE
                    };
                    let (nc, _) = cv.wait_timeout(c, wait).unwrap_or_else(|e| e.into_inner());
                    c = nc;
                }
                let active = c.last_activity.elapsed() < ACTIVE_WINDOW;
                (c.want_frame, c.want_recapture, active)
            };

            cursor.poll(&monitor, active, &tx);

            if want_recapture {
                if let Some((seq, frame)) = feed.latest() {
                    last_seq = seq;
                    let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                    c.want_recapture = false;
                    c.want_frame = false;
                    drop(c);
                    if tx.send(CaptureEvent::Frame(frame)).is_err() {
                        break;
                    }
                    continue;
                }
            }

            if want_frame {
                let wait = if active {
                    Duration::from_millis(16)
                } else {
                    Duration::from_millis(80)
                };
                match feed.wait_for_frame(last_seq, wait) {
                    Ok(Some((seq, frame))) => {
                        last_seq = seq;
                        let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                        c.want_frame = false;
                        c.want_recapture = false;
                        drop(c);
                        if tx.send(CaptureEvent::Frame(frame)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = tx.send(CaptureEvent::Error(format!("{e:#}")));
                        return;
                    }
                }
            }
        }
        let _ = tx.send(CaptureEvent::Stopped);
    }

    fn composite_loop(
        device: SharedDevice,
        bounds: MonitorInfo,
        feeds: Vec<(MonitorInfo, Arc<SharedFeed>)>,
        ctrl: Arc<(Mutex<Control>, Condvar)>,
        stop_flag: Arc<AtomicBool>,
        tx: UnboundedSender<CaptureEvent>,
    ) {
        // SAFETY: Allocates an IOSurface-backed Metal-compatible BGRA CVPixelBuffer.
        let canvas_raw =
            unsafe { macos_ffi::gliff_create_bgra_pixel_buffer(bounds.width, bounds.height) };
        if canvas_raw.is_null() {
            let _ = tx.send(CaptureEvent::Error(
                "failed to allocate composite canvas CVPixelBuffer".into(),
            ));
            return;
        }
        // SAFETY: `canvas_raw` is a fresh retained CVPixelBuffer.
        let canvas = Arc::new(unsafe { PixelBufferHandle::from_retained(canvas_raw) });
        let mut last_seqs: HashMap<u32, u64> = HashMap::new();
        let mut has_any = false;
        let mut cursor = CursorTracker::new();
        let (lock, cv) = &*ctrl;

        while !stop_flag.load(Ordering::Relaxed) {
            let (want_frame, want_recapture, active) = {
                let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                if c.stop {
                    break;
                }
                let active = c.last_activity.elapsed() < ACTIVE_WINDOW;
                if !c.want_frame && !c.want_recapture {
                    let wait = if active {
                        CURSOR_POLL_ACTIVE
                    } else {
                        CURSOR_POLL_IDLE
                    };
                    let (nc, _) = cv.wait_timeout(c, wait).unwrap_or_else(|e| e.into_inner());
                    c = nc;
                }
                let active = c.last_activity.elapsed() < ACTIVE_WINDOW;
                (c.want_frame, c.want_recapture, active)
            };

            cursor.poll(&bounds, active, &tx);

            let mut dirty = false;
            for (m, feed) in &feeds {
                let prev = *last_seqs.get(&feed.display_id()).unwrap_or(&0);
                if let Some((seq, frame)) = feed.latest() {
                    if seq != prev {
                        let (lw, lh) = m.logical_size();
                        let dst_x = ((f64::from(m.origin_x - bounds.origin_x))
                            * f64::from(bounds.scale))
                        .round() as i32;
                        let dst_y = ((f64::from(m.origin_y - bounds.origin_y))
                            * f64::from(bounds.scale))
                        .round() as i32;
                        let dst_w =
                            (f64::from(lw) * f64::from(bounds.scale)).round().max(1.0) as i32;
                        let dst_h =
                            (f64::from(lh) * f64::from(bounds.scale)).round().max(1.0) as i32;
                        // SAFETY: Metal device and both CVPixelBuffer handles are live.
                        let rc = unsafe {
                            macos_ffi::gliff_metal_blit_subrect(
                                device.raw_ptr(),
                                frame.pixel_buffer_ptr(),
                                canvas.as_ptr(),
                                dst_x,
                                dst_y,
                                dst_w,
                                dst_h,
                            )
                        };
                        if rc == 0 {
                            last_seqs.insert(feed.display_id(), seq);
                            dirty = true;
                            has_any = true;
                        }
                    }
                }
            }

            if (dirty && want_frame) || (want_recapture && has_any) {
                let mut c = lock.lock().unwrap_or_else(|e| e.into_inner());
                c.want_frame = false;
                c.want_recapture = false;
                drop(c);
                let out = CapturedFrame {
                    pb: canvas.clone(),
                    width: bounds.width,
                    height: bounds.height,
                };
                if tx.send(CaptureEvent::Frame(out)).is_err() {
                    break;
                }
            } else {
                std::thread::sleep(if active {
                    Duration::from_millis(8)
                } else {
                    Duration::from_millis(32)
                });
            }
        }
        let _ = tx.send(CaptureEvent::Stopped);
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    #![allow(dead_code)]

    use anyhow::{bail, Result};
    use tokio::sync::mpsc::UnboundedSender;

    use crate::platform::{BgraImage, CaptureEvent, MonitorInfo};

    #[derive(Clone)]
    pub struct SharedDevice;

    impl SharedDevice {
        pub fn new() -> Result<Self> {
            bail!("macOS only")
        }

        pub fn adapter_name(&self) -> &str {
            "unsupported"
        }
    }

    pub struct CapturedFrame;

    impl CapturedFrame {
        pub fn extent(&self) -> (u32, u32) {
            (0, 0)
        }

        pub fn read_bgra(&self) -> Result<BgraImage> {
            bail!("macOS only")
        }
    }

    pub struct Capturer;

    impl Capturer {
        pub fn start(
            _device: SharedDevice,
            _monitor: MonitorInfo,
            _tx: UnboundedSender<CaptureEvent>,
        ) -> Result<Self> {
            bail!("macOS only")
        }

        pub fn request_frame(&self) -> Result<()> {
            bail!("macOS only")
        }

        pub fn recapture(&self) -> Result<()> {
            bail!("macOS only")
        }

        pub fn notify_activity(&self) {}
    }

    pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
        bail!("macOS only")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn mon(
        name: &str,
        width: u32,
        height: u32,
        logical_w: u32,
        logical_h: u32,
        scale: f32,
        origin_x: i32,
        origin_y: i32,
        primary: bool,
        display_id: u32,
    ) -> MonitorInfo {
        MonitorInfo {
            name: name.into(),
            width,
            height,
            logical_width: logical_w,
            logical_height: logical_h,
            scale,
            origin_x,
            origin_y,
            primary,
            display_id,
        }
    }

    #[test]
    fn picks_primary_named_indexed_and_all_monitors() {
        let monitors = vec![
            mon("DISPLAY1", 3024, 1964, 1512, 982, 2.0, 0, 0, true, 1),
            mon("DISPLAY2", 1920, 1080, 1920, 1080, 1.0, 1512, 0, false, 2),
        ];

        assert_eq!(pick_monitor(&monitors, None).unwrap().name, "DISPLAY1");
        assert_eq!(
            pick_monitor(&monitors, Some("auto")).unwrap().name,
            "DISPLAY1"
        );
        assert_eq!(pick_monitor(&monitors, Some("2")).unwrap().name, "DISPLAY2");
        assert_eq!(
            pick_monitor(&monitors, Some("display2")).unwrap().name,
            "DISPLAY2"
        );

        let all = pick_monitor(&monitors, Some("all")).unwrap();
        assert_eq!(all.name, "ALL");

        assert_eq!(
            pick_edge_monitor(&monitors, "left").unwrap().name,
            "DISPLAY1"
        );
        assert_eq!(
            pick_edge_monitor(&monitors, "right").unwrap().name,
            "DISPLAY2"
        );
        assert!(pick_edge_monitor(&monitors, "sideways").is_err());
        assert_eq!(all.origin_x, 0);
        assert_eq!(all.origin_y, 0);
        assert_eq!(all.logical_width, 1512 + 1920);
        assert_eq!(all.logical_height, 1080);
        // Fits safely inside 4096x4096 even with mixed Retina + 1x displays.
        assert!(all.width <= 4096 && (all.width & 1) == 0);
        assert!(all.height <= 4096 && (all.height & 1) == 0);
    }

    #[test]
    fn parses_monitor_index_variants() {
        assert_eq!(parse_monitor_index("1"), Some(1));
        assert_eq!(parse_monitor_index("2"), Some(2));
        assert_eq!(parse_monitor_index("display3"), Some(3));
        assert_eq!(parse_monitor_index("MONITOR2"), Some(2));
        assert_eq!(parse_monitor_index("m4"), Some(4));
        assert_eq!(parse_monitor_index("0"), None);
        assert_eq!(parse_monitor_index("alice"), None);
    }
}
