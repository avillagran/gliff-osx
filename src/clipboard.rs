//! macOS clipboard bridge joining `NSPasteboard` (`generalPasteboard`) to
//! Gliff's `gliff_transport::clipboard::Transfers`.
//!
//! Supported formats:
//! - UTF-8 text (`text/plain;charset=utf-8`, `text/plain`) <-> `NSPasteboardTypeString`
//! - PNG images (`image/png`) <-> `NSPasteboardTypePNG` / `NSPasteboardTypeTIFF`
//! - Files (`text/uri-list`) <-> `NSPasteboardTypeFileURL` (using `gliff_transport`'s disk spool)

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use tokio::sync::OnceCell;

use gliff_proto::clipboard::{forwardable_mimes, local_mimes_for_offer, resolve_mime, MAX_ITEM};
use gliff_proto::{ClipboardFile, ClipboardItem, ClipboardMsg};
use gliff_transport::clipboard::files::{
    fetch_files, list_files, open_source, retire, LocalFiles, Spool,
};
use gliff_transport::clipboard::progress::{describe_files, describe_mime, Jobs};
use gliff_transport::clipboard::{ChunkSink, ChunkSource, Event, TransferError, Transfers};

use crate::platform::LocalClipboardEvent;

const EAGER_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const EAGER_TEXT_MAX: usize = 1024 * 1024;
/// Window during which identical text rewritten by another clipboard manager
/// (e.g. Raycast, Maccy, or Universal Clipboard) right after gliff-osx wrote
/// remote text is treated as an echo rather than a new local copy.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const REMOTE_TEXT_ECHO_WINDOW: Duration = Duration::from_secs(3);

static RECENT_REMOTE_TEXT: OnceLock<Mutex<Option<(u64, Instant)>>> = OnceLock::new();

fn hash_bytes(data: &[u8]) -> u64 {
    let normalized = String::from_utf8_lossy(data).replace("\r\n", "\n");
    let mut hasher = DefaultHasher::new();
    normalized.as_bytes().hash(&mut hasher);
    hasher.finish()
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn remember_remote_text(bytes: &[u8], now: Instant) {
    let lock = RECENT_REMOTE_TEXT.get_or_init(|| Mutex::new(None));
    *lock.lock().unwrap_or_else(|e| e.into_inner()) = Some((hash_bytes(bytes), now));
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn is_recent_remote_text(bytes: &[u8], now: Instant) -> bool {
    let Some(lock) = RECENT_REMOTE_TEXT.get() else {
        return false;
    };
    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    match *guard {
        Some((h, at)) => {
            h == hash_bytes(bytes) && now.saturating_duration_since(at) <= REMOTE_TEXT_ECHO_WINDOW
        }
        None => false,
    }
}

#[cfg(target_os = "macos")]
pub use mac::MacClipboard;
#[cfg(not(target_os = "macos"))]
pub use stub::MacClipboard;

fn pick_text_mime(mimes: &[String]) -> Option<String> {
    for preferred in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
        if let Some(found) = mimes.iter().find(|m| m.eq_ignore_ascii_case(preferred)) {
            return Some(found.clone());
        }
    }
    None
}

#[derive(Default)]
struct LocalOffer {
    serial: u32,
    mime_types: Vec<String>,
    files: LocalFiles,
}

#[derive(Default)]
struct RemoteOffer {
    serial: u32,
    spooled: Rc<OnceCell<Vec<PathBuf>>>,
    spool: Option<Rc<Spool>>,
}

/// Asynchronous bridge living on the session's `LocalSet` runtime.
pub struct Bridge {
    transfers: Transfers,
    jobs: Jobs,
    backend: Option<MacClipboard>,
    local: Rc<RefCell<LocalOffer>>,
    remote: Rc<RefCell<RemoteOffer>>,
    selection_gen: Rc<Cell<u64>>,
}

impl Bridge {
    pub fn new(transfers: Transfers, jobs: Jobs, backend: Option<MacClipboard>) -> Self {
        Self {
            transfers,
            jobs,
            backend,
            local: Rc::default(),
            remote: Rc::default(),
            selection_gen: Rc::new(Cell::new(0)),
        }
    }

    pub fn on_peer_msg(&self, msg: ClipboardMsg, payload: Bytes) {
        match self.transfers.on_msg(msg, payload) {
            Some(Event::Offer {
                serial,
                mime_types,
                files,
            }) => self.on_remote_offer(serial, mime_types, files),
            Some(Event::Request { id, serial, item }) => self.on_request(id, serial, item),
            None => {}
        }
    }

    pub fn on_local_event(&self, ev: LocalClipboardEvent) {
        match ev {
            LocalClipboardEvent::Changed { mime_types, files } => {
                self.on_local_changed(mime_types, files);
            }
        }
    }

    fn on_remote_offer(&self, serial: u32, mime_types: Vec<String>, files: Vec<ClipboardFile>) {
        let advertise = local_mimes_for_offer(&mime_types, !files.is_empty());
        let text_mime = pick_text_mime(&mime_types);
        let has_png = advertise.iter().any(|m| m == "image/png");
        let has_files = !files.is_empty();

        let previous = std::mem::replace(
            &mut *self.remote.borrow_mut(),
            RemoteOffer {
                serial,
                ..RemoteOffer::default()
            },
        );
        if let Some(spool) = previous.spool {
            retire(spool);
        }

        let Some(backend) = self.backend.clone() else {
            return;
        };
        if advertise.is_empty() && !has_files {
            return;
        }

        // Priority: files -> PNG image -> UTF-8 text.
        if has_files {
            let Ok(spool) = Spool::create() else {
                return;
            };
            let spool = Rc::new(spool);
            let spooled = Rc::new(OnceCell::new());
            {
                let mut r = self.remote.borrow_mut();
                r.spool = Some(spool.clone());
                r.spooled = spooled.clone();
            }
            let transfers = self.transfers.clone();
            let remote = self.remote.clone();
            let (label, total) = describe_files(&files);
            self.jobs.run(label, total, |meter| async move {
                let res = fetch_files(&transfers, &files, serial, &spool, &meter).await;
                if remote.borrow().serial != serial {
                    return Ok(());
                }
                match res {
                    Ok(paths) => {
                        let _ = spooled.set(paths.clone());
                        backend.write_files(&paths);
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            });
            return;
        }

        if has_png {
            let transfers = self.transfers.clone();
            let remote = self.remote.clone();
            self.jobs
                .run(describe_mime("image/png"), None, |meter| async move {
                    let buf = Rc::new(RefCell::new(Vec::new()));
                    let sink = VecSink::new(buf.clone(), MAX_ITEM as usize);
                    let res = tokio::time::timeout(
                        EAGER_FETCH_TIMEOUT,
                        transfers.fetch(
                            ClipboardItem::Mime("image/png".into()),
                            serial,
                            meter.wrap(sink),
                            Some(MAX_ITEM),
                        ),
                    )
                    .await;
                    if remote.borrow().serial != serial {
                        return Ok(());
                    }
                    match res {
                        Ok(Ok(_)) => {
                            let data = std::mem::take(&mut *buf.borrow_mut());
                            if !data.is_empty() {
                                backend.write_png(&data);
                            }
                            Ok(())
                        }
                        Ok(Err(e)) => Err(e),
                        Err(_) => Err(TransferError::Timeout),
                    }
                });
            return;
        }

        if let Some(mime) = text_mime {
            let transfers = self.transfers.clone();
            let remote = self.remote.clone();
            tokio::task::spawn_local(async move {
                let buf = Rc::new(RefCell::new(Vec::new()));
                let sink = VecSink::new(buf.clone(), EAGER_TEXT_MAX);
                let res = tokio::time::timeout(
                    EAGER_FETCH_TIMEOUT,
                    transfers.fetch(
                        ClipboardItem::Mime(mime),
                        serial,
                        sink,
                        Some(EAGER_TEXT_MAX as u64),
                    ),
                )
                .await;
                if remote.borrow().serial != serial {
                    return;
                }
                if let Ok(Ok(_)) = res {
                    let data = std::mem::take(&mut *buf.borrow_mut());
                    backend.write_text(&data);
                }
            });
        }
    }

    fn on_local_changed(&self, mime_types: Vec<String>, file_paths: Vec<PathBuf>) {
        let offered = forwardable_mimes(&mime_types);
        if offered.is_empty() && file_paths.is_empty() {
            return;
        }
        let gen = self.selection_gen.get() + 1;
        self.selection_gen.set(gen);
        {
            let mut local = self.local.borrow_mut();
            local.serial = gen as u32;
            local.mime_types = mime_types.clone();
            local.files = LocalFiles::default();
        }
        let transfers = self.transfers.clone();
        let local = self.local.clone();
        let selection_gen = self.selection_gen.clone();
        tokio::task::spawn_local(async move {
            let files = if file_paths.is_empty() {
                LocalFiles::default()
            } else {
                match tokio::task::spawn_blocking(move || list_files(&file_paths)).await {
                    Ok(Ok(f)) => f,
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "clipboard files not offered");
                        LocalFiles::default()
                    }
                    Err(_) => LocalFiles::default(),
                }
            };
            if selection_gen.get() != gen {
                return;
            }
            let entries = files.entries.clone();
            local.borrow_mut().files = files;
            let _ = transfers
                .send(ClipboardMsg::Offer {
                    serial: gen as u32,
                    mime_types: offered,
                    files: entries,
                })
                .await;
        });
    }

    fn on_request(&self, id: u32, serial: u32, item: ClipboardItem) {
        let Some(backend) = &self.backend else {
            self.transfers.refuse(id);
            return;
        };
        if serial != self.local.borrow().serial {
            self.transfers.refuse(id);
            return;
        }
        match item {
            ClipboardItem::Mime(requested) => {
                let actual = {
                    let local = self.local.borrow();
                    resolve_mime(&requested, &local.mime_types).map(str::to_owned)
                };
                let Some(actual) = actual else {
                    self.transfers.refuse(id);
                    return;
                };
                match backend.read_mime(&actual) {
                    Ok(Some(bytes)) => {
                        self.transfers.serve(id, BytesSource::new(bytes));
                    }
                    Ok(None) => self.transfers.refuse(id),
                    Err(e) => {
                        tracing::warn!(id, error = %e, "NSPasteboard read failed");
                        self.transfers.refuse(id);
                    }
                }
            }
            ClipboardItem::File(_) => {
                let Some(path) = self.local.borrow().files.path_for(&item).map(PathBuf::from)
                else {
                    self.transfers.refuse(id);
                    return;
                };
                let transfers = self.transfers.clone();
                tokio::task::spawn_local(async move {
                    match open_source(&path).await {
                        Ok(src) => transfers.serve(id, src),
                        Err(e) => {
                            tracing::warn!(id, path = %path.display(), error = %e, "clipboard file open failed");
                            transfers.refuse(id);
                        }
                    }
                });
            }
        }
    }
}

struct VecSink {
    buf: Rc<RefCell<Vec<u8>>>,
    max_bytes: usize,
}

impl VecSink {
    fn new(buf: Rc<RefCell<Vec<u8>>>, max_bytes: usize) -> Self {
        Self { buf, max_bytes }
    }
}

impl ChunkSink for VecSink {
    async fn write(&mut self, chunk: Bytes) -> std::io::Result<()> {
        let mut buf = self.buf.borrow_mut();
        if buf.len().saturating_add(chunk.len()) > self.max_bytes {
            return Err(std::io::Error::other("clipboard item exceeds size limit"));
        }
        buf.extend_from_slice(&chunk);
        Ok(())
    }

    async fn finish(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct BytesSource {
    data: Bytes,
}

impl BytesSource {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data: Bytes::from(data),
        }
    }
}

impl ChunkSource for BytesSource {
    async fn next(&mut self) -> std::io::Result<Option<Bytes>> {
        if self.data.is_empty() {
            return Ok(None);
        }
        let n = self.data.len().min(gliff_proto::clipboard::CHUNK);
        Ok(Some(self.data.split_to(n)))
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, CString};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::Duration;

    use anyhow::{Context, Result};
    use tokio::sync::mpsc::UnboundedSender;

    use crate::macos_ffi::{self, GliffBuf};
    use crate::platform::LocalClipboardEvent;

    const POLL_INTERVAL: Duration = Duration::from_millis(150);

    /// Process-wide last `changeCount` produced by any session's remote-to-local
    /// `NSPasteboard` write, preventing concurrent sessions from echoing each
    /// other's remote clipboard offers back as local copies.
    static LAST_OWN_CHANGE_COUNT: AtomicI64 = AtomicI64::new(i64::MIN);

    struct Inner {
        stop: AtomicBool,
        thread: std::sync::Mutex<Option<JoinHandle<()>>>,
    }

    impl Drop for Inner {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Ok(mut g) = self.thread.lock() {
                if let Some(t) = g.take() {
                    let _ = t.join();
                }
            }
        }
    }

    #[derive(Clone)]
    pub struct MacClipboard {
        /// Keeps the clipboard polling thread's shared state alive for this handle.
        _inner: Arc<Inner>,
    }

    impl MacClipboard {
        pub fn start(tx: UnboundedSender<LocalClipboardEvent>) -> Result<Self> {
            // SAFETY: Stateless integer read from NSPasteboard.generalPasteboard.
            let initial_count = unsafe { macos_ffi::gliff_pb_change_count() };
            let inner = Arc::new(Inner {
                stop: AtomicBool::new(false),
                thread: std::sync::Mutex::new(None),
            });
            let inner_c = inner.clone();
            let handle = std::thread::Builder::new()
                .name("gliff-clipboard".into())
                .spawn(move || poll_loop(initial_count, inner_c, tx))
                .context("spawn macOS clipboard thread")?;
            *inner.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            Ok(Self { _inner: inner })
        }

        pub fn write_text(&self, data: &[u8]) {
            super::remember_remote_text(data, std::time::Instant::now());
            // SAFETY: Valid slice pointer and length for NSPasteboard write.
            let new_count = unsafe { macos_ffi::gliff_pb_write_text(data.as_ptr(), data.len(), 1) };
            LAST_OWN_CHANGE_COUNT.store(new_count, Ordering::Release);
        }

        pub fn write_png(&self, data: &[u8]) {
            // SAFETY: Valid slice pointer and length for NSPasteboard write.
            let new_count = unsafe { macos_ffi::gliff_pb_write_png(data.as_ptr(), data.len(), 1) };
            LAST_OWN_CHANGE_COUNT.store(new_count, Ordering::Release);
        }

        pub fn write_files(&self, paths: &[PathBuf]) {
            let cstrings: Vec<CString> = paths
                .iter()
                .filter_map(|p| p.to_str())
                .filter_map(|s| CString::new(s).ok())
                .collect();
            if cstrings.is_empty() {
                return;
            }
            let ptrs: Vec<*const c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
            // SAFETY: `ptrs` holds valid NUL-terminated C strings for the call duration.
            let new_count =
                unsafe { macos_ffi::gliff_pb_write_files(ptrs.as_ptr(), ptrs.len(), 1) };
            LAST_OWN_CHANGE_COUNT.store(new_count, Ordering::Release);
        }

        pub fn read_mime(&self, mime: &str) -> Result<Option<Vec<u8>>> {
            // SAFETY: Checks private Gliff pasteboard marker before reading.
            if unsafe { macos_ffi::gliff_pb_is_own_source() } != 0 {
                return Ok(None);
            }
            let mut buf = GliffBuf::default();
            let got = if mime == "image/png" {
                // SAFETY: Valid writable GliffBuf slot.
                unsafe { macos_ffi::gliff_pb_read_png(&mut buf) }
            } else {
                // SAFETY: Valid writable GliffBuf slot.
                unsafe { macos_ffi::gliff_pb_read_text(&mut buf) }
            };
            if got == 0 {
                return Ok(None);
            }
            // SAFETY: `buf` was populated by `gliff_pb_read_*`.
            Ok(Some(unsafe { buf.into_vec() }))
        }
    }

    fn poll_loop(mut last_count: i64, inner: Arc<Inner>, tx: UnboundedSender<LocalClipboardEvent>) {
        while !inner.stop.load(Ordering::Relaxed) {
            std::thread::sleep(POLL_INTERVAL);
            if inner.stop.load(Ordering::Relaxed) {
                break;
            }
            // SAFETY: Stateless integer read from NSPasteboard.
            let count = unsafe { macos_ffi::gliff_pb_change_count() };
            if count == last_count {
                continue;
            }
            last_count = count;
            if count == LAST_OWN_CHANGE_COUNT.load(Ordering::Acquire) {
                continue;
            }
            // SAFETY: Checks private Gliff pasteboard marker across concurrent sessions.
            if unsafe { macos_ffi::gliff_pb_is_own_source() } != 0 {
                continue;
            }

            let mut has_text = 0i32;
            let mut has_png = 0i32;
            let mut files_buf = GliffBuf::default();
            // SAFETY: Valid writable out slots.
            unsafe {
                macos_ffi::gliff_pb_probe(&mut has_text, &mut has_png, &mut files_buf);
            }
            // SAFETY: `files_buf` was populated by `gliff_pb_probe`.
            let files_raw = unsafe { files_buf.into_vec() };
            let files: Vec<PathBuf> = files_raw
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| PathBuf::from(String::from_utf8_lossy(s).into_owned()))
                .collect();

            // Suppress identical text echoes rewritten within 3s by clipboard
            // managers (Raycast, Maccy, Universal Clipboard).
            if has_text != 0 && has_png == 0 && files.is_empty() {
                let mut text_buf = GliffBuf::default();
                // SAFETY: Valid writable GliffBuf slot.
                if unsafe { macos_ffi::gliff_pb_read_text(&mut text_buf) } != 0 {
                    // SAFETY: `text_buf` was populated by `gliff_pb_read_text`.
                    let text_bytes = unsafe { text_buf.into_vec() };
                    if super::is_recent_remote_text(&text_bytes, std::time::Instant::now()) {
                        continue;
                    }
                }
            }

            let mut mime_types = Vec::new();
            if has_text != 0 {
                mime_types.push("text/plain;charset=utf-8".into());
                mime_types.push("text/plain".into());
            }
            if has_png != 0 {
                mime_types.push("image/png".into());
            }
            if !files.is_empty() {
                mime_types.push("text/uri-list".into());
            }

            if (!mime_types.is_empty() || !files.is_empty())
                && tx
                    .send(LocalClipboardEvent::Changed { mime_types, files })
                    .is_err()
            {
                break;
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod stub {
    #![allow(dead_code)]

    use std::path::PathBuf;

    use anyhow::{bail, Result};
    use tokio::sync::mpsc::UnboundedSender;

    use crate::platform::LocalClipboardEvent;

    #[derive(Clone)]
    pub struct MacClipboard;

    impl MacClipboard {
        pub fn start(_tx: UnboundedSender<LocalClipboardEvent>) -> Result<Self> {
            bail!("macOS only")
        }

        pub fn write_text(&self, _data: &[u8]) {}

        pub fn write_png(&self, _data: &[u8]) {}

        pub fn write_files(&self, _paths: &[PathBuf]) {}

        pub fn read_mime(&self, _mime: &str) -> Result<Option<Vec<u8>>> {
            bail!("macOS only")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_remote_text_suppresses_immediate_echo_and_expires() {
        let t0 = Instant::now();
        remember_remote_text(b"copied on linux", t0);
        assert!(is_recent_remote_text(
            b"copied on linux",
            t0 + Duration::from_millis(500)
        ));
        assert!(!is_recent_remote_text(
            b"different text",
            t0 + Duration::from_millis(500)
        ));
        assert!(!is_recent_remote_text(
            b"copied on linux",
            t0 + REMOTE_TEXT_ECHO_WINDOW + Duration::from_millis(1)
        ));
    }
}
