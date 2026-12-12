#![forbid(unsafe_code)]

use std::io::Cursor;
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clipboard_rs::common::RustImage;
use clipboard_rs::{
    Clipboard, ClipboardContext, ClipboardHandler, ClipboardWatcher, ClipboardWatcherContext,
    ContentFormat, RustImageData, WatcherShutdown,
};
use clipboardx_model::{
    CapturedClipboardEvent, ClipboardEventHandler, ClipboardPayload, PlatformError,
};
use image::ImageFormat;
#[cfg(any(target_os = "linux", test))]
use sha2::{Digest, Sha256};

mod codec;
use codec::{ClipboardReadOutcome, MAX_CLIP_TEXT_BYTES, payload_hash};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AtomicClipboardTextSnapshot {
    pub sequence: Option<u64>,
    pub plain_utf16_le_bytes: Option<Vec<u8>>,
    pub plain_text: Option<String>,
    pub html_raw: Option<String>,
    pub rtf_raw: Option<String>,
    pub locale_lcid: Option<u32>,
}

use crate::ffi;
use crate::privacy::{CaptureGate, SelfWriteSuppressor};

enum WatcherBackend {
    Native(WatcherShutdown),
    #[cfg(target_os = "linux")]
    WaylandPolling(Arc<AtomicBool>),
}

/// Guard handle that stops the background clipboard watcher when dropped.
pub struct ClipboardWatcherHandle {
    backend: Option<WatcherBackend>,
}

impl Drop for ClipboardWatcherHandle {
    fn drop(&mut self) {
        match self.backend.take() {
            Some(WatcherBackend::Native(shutdown)) => shutdown.stop(),
            #[cfg(target_os = "linux")]
            Some(WatcherBackend::WaylandPolling(stop_flag)) => {
                stop_flag.store(true, Ordering::Release);
            }
            None => {}
        }
    }
}

struct HandlerAdapter {
    gate: CaptureGate,
    suppressor: SelfWriteSuppressor,
    on_event: ClipboardEventHandler,
}

impl ClipboardHandler for HandlerAdapter {
    fn on_clipboard_change(&mut self) {
        if self.gate.is_paused() {
            return;
        }
        let Ok(ctx) = ClipboardContext::new() else {
            return;
        };
        #[cfg(windows)]
        let sequence = ffi::clipboard_text::sequence();
        let formats = ctx.available_formats().unwrap_or_default();
        let win_info = ffi::query_active_window_info();

        if self.gate.should_skip_capture(
            win_info.app_name.as_deref(),
            win_info.app_id.as_deref(),
            &formats,
        ) {
            return;
        }

        let Some((payload, hash)) = read_clipboard_payload(&ctx) else {
            return;
        };

        #[cfg(windows)]
        if sequence != ffi::clipboard_text::sequence() {
            // A new owner supplied different formats while the capture gate or image reader ran.
            return;
        }

        if self.suppressor.should_ignore(&hash) {
            return;
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);

        (self.on_event)(CapturedClipboardEvent {
            payload,
            source_app_name: win_info.app_name,
            source_app_id: win_info.app_id,
            captured_at_ms: now_ms,
        });
    }
}

/// Starts the background OS clipboard watcher thread.
pub fn start_clipboard_watcher(
    gate: CaptureGate,
    suppressor: SelfWriteSuppressor,
    on_event: ClipboardEventHandler,
) -> Result<ClipboardWatcherHandle, PlatformError> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && let Ok(initial_ctx) = ClipboardContext::new()
    {
        return start_wayland_polling_watcher(initial_ctx, gate, suppressor, on_event);
    }

    let mut watcher = ClipboardWatcherContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("init clipboard watcher failed: {err}")))?;
    let shutdown = watcher.get_shutdown_channel();
    watcher.add_handler(HandlerAdapter {
        gate,
        suppressor,
        on_event,
    });

    thread::Builder::new()
        .name("clipboardx-watcher".to_owned())
        .spawn(move || {
            watcher.start_watch();
        })
        .map_err(|err| PlatformError::Clipboard(format!("spawn watcher thread failed: {err}")))?;

    Ok(ClipboardWatcherHandle {
        backend: Some(WatcherBackend::Native(shutdown)),
    })
}

/// On Linux Wayland (`wlr-data-control` / `ext-data-control`), `clipboard-rs`'s built-in watcher
/// only compares MIME type lists and plain text, which misses consecutive copies of different
/// `image/png` images or `text/uri-list` file selections. This watcher hashes the raw bytes of
/// offered payload formats (without decoding PNG pixels) to reliably detect every change.
#[cfg(target_os = "linux")]
fn start_wayland_polling_watcher(
    initial_ctx: ClipboardContext,
    gate: CaptureGate,
    suppressor: SelfWriteSuppressor,
    on_event: ClipboardEventHandler,
) -> Result<ClipboardWatcherHandle, PlatformError> {
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_flag);
    let mut handler = HandlerAdapter {
        gate,
        suppressor,
        on_event,
    };

    thread::Builder::new()
        .name("clipboardx-wayland-watcher".to_owned())
        .spawn(move || {
            const POLL_INTERVAL_MS: u64 = 350;
            const SLEEP_SLICE_MS: u64 = 50;

            let mut last_fp = probe_wayland_fingerprint(&initial_ctx);
            drop(initial_ctx);

            while !stop_worker.load(Ordering::Acquire) {
                let mut slept = 0u64;
                while slept < POLL_INTERVAL_MS {
                    if stop_worker.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(SLEEP_SLICE_MS));
                    slept += SLEEP_SLICE_MS;
                }

                let Ok(ctx) = ClipboardContext::new() else {
                    continue;
                };
                let next_fp = probe_wayland_fingerprint(&ctx);
                if next_fp != last_fp {
                    last_fp = next_fp;
                    if last_fp.is_some() {
                        handler.on_clipboard_change();
                    }
                }
            }
        })
        .map_err(|err| {
            PlatformError::Clipboard(format!("spawn wayland watcher thread failed: {err}"))
        })?;

    Ok(ClipboardWatcherHandle {
        backend: Some(WatcherBackend::WaylandPolling(stop_flag)),
    })
}

#[cfg(target_os = "linux")]
fn probe_wayland_fingerprint(ctx: &ClipboardContext) -> Option<[u8; 32]> {
    let formats = ctx.available_formats().ok()?;
    if formats.is_empty() {
        return None;
    }

    let probe_mimes = collect_probe_mimes(&formats);
    let mut owned_buffers: Vec<(&'static str, Vec<u8>)> = Vec::with_capacity(probe_mimes.len());
    for mime in probe_mimes {
        let bytes = if mime == "text/plain" {
            ctx.get_text().ok().map(String::into_bytes)
        } else {
            ctx.get_buffer(mime).ok()
        };
        if let Some(data) = bytes {
            owned_buffers.push((mime, data));
        }
    }

    let borrowed: Vec<(&str, &[u8])> = owned_buffers
        .iter()
        .map(|(mime, data)| (*mime, data.as_slice()))
        .collect();
    compute_probe_fingerprint(&formats, &borrowed)
}

#[cfg(any(target_os = "linux", test))]
fn collect_probe_mimes(formats: &[String]) -> Vec<&'static str> {
    let mut selected = Vec::with_capacity(5);
    if formats.iter().any(|f| f == "text/uri-list") {
        selected.push("text/uri-list");
    }
    if formats.iter().any(|f| f.starts_with("text/plain")) {
        selected.push("text/plain");
    }
    if formats.iter().any(|f| f == "text/html") {
        selected.push("text/html");
    }
    if formats.iter().any(|f| f == "text/rtf") {
        selected.push("text/rtf");
    }
    if formats.iter().any(|f| f == "image/png") {
        selected.push("image/png");
    }
    selected
}

#[cfg(any(target_os = "linux", test))]
fn compute_probe_fingerprint(formats: &[String], buffers: &[(&str, &[u8])]) -> Option<[u8; 32]> {
    if formats.is_empty() {
        return None;
    }
    let mut sorted_formats: Vec<&str> = formats.iter().map(String::as_str).collect();
    sorted_formats.sort_unstable();
    sorted_formats.dedup();

    let mut hasher = Sha256::new();
    hasher.update(b"formats:");
    for fmt in sorted_formats {
        hasher.update((fmt.len() as u64).to_le_bytes());
        hasher.update(fmt.as_bytes());
    }
    hasher.update(b"payloads:");
    for (mime, bytes) in buffers {
        hasher.update((mime.len() as u64).to_le_bytes());
        hasher.update(mime.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    Some(hasher.finalize().into())
}

pub fn read_payload_snapshot() -> Result<Option<ClipboardPayload>, PlatformError> {
    let ctx = ClipboardContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("open clipboard failed: {err}")))?;
    Ok(read_clipboard_payload(&ctx).map(|(payload, _)| payload))
}

pub fn clear_clipboard() -> Result<(), PlatformError> {
    let ctx = ClipboardContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("open clipboard failed: {err}")))?;
    ctx.clear()
        .map_err(|err| PlatformError::Clipboard(format!("clear clipboard failed: {err}")))
}

pub fn write_clipboard_payload(
    payload: &ClipboardPayload,
    suppressor: &SelfWriteSuppressor,
) -> Result<(), PlatformError> {
    let ctx = ClipboardContext::new()
        .map_err(|err| PlatformError::Clipboard(format!("open clipboard failed: {err}")))?;

    let hash = payload_hash(payload);
    suppressor.suppress_for(hash, Duration::from_millis(800));

    match payload {
        ClipboardPayload::Text { plain } => ctx
            .set_text(plain.clone())
            .map_err(|err| PlatformError::Clipboard(format!("set text failed: {err}")))?,
        ClipboardPayload::RichText { plain, html, rtf } => {
            let mut contents = vec![clipboard_rs::ClipboardContent::Text(plain.clone())];
            if let Some(h) = html {
                contents.push(clipboard_rs::ClipboardContent::Html(codec::normalize_html_for_clipboard_write(h)));
            }
            if let Some(r) = rtf {
                contents.push(clipboard_rs::ClipboardContent::Rtf(r.clone()));
            }
            ctx.set(contents)
                .map_err(|err| PlatformError::Clipboard(format!("set rich text failed: {err}")))?;
        }
        ClipboardPayload::Image { png_bytes, .. } => {
            let img = RustImageData::from_bytes(png_bytes)
                .map_err(|err| PlatformError::Clipboard(format!("decode png failed: {err}")))?;
            ctx.set_image(img)
                .map_err(|err| PlatformError::Clipboard(format!("set image failed: {err}")))?;
        }
        ClipboardPayload::Files { paths } => {
            ctx.set_files(paths.clone())
                .map_err(|err| PlatformError::Clipboard(format!("set files failed: {err}")))?;
        }
    }

    Ok(())
}

fn read_clipboard_payload(ctx: &ClipboardContext) -> Option<(ClipboardPayload, String)> {
    // 1. Files take precedence when Explorer/Finder puts path lists + text representation.
    if ctx.has(ContentFormat::Files)
        && let Ok(files) = ctx.get_files()
        && !files.is_empty()
    {
        let payload = ClipboardPayload::Files { paths: files };
        let hash = payload_hash(&payload);
        return Some((payload, hash));
    }

    #[cfg(windows)]
    let (plain, html, rtf) = {
        let read = || ffi::clipboard_text::read(MAX_CLIP_TEXT_BYTES);
        let initial = read()?;
        let sequence = initial.sequence;
        let reread = || read().filter(|s| s.sequence == sequence);
        match codec::resolve_atomic_text_snapshot(initial, reread, thread::sleep) {
            codec::AtomicTextResolution::Ready { plain, html, rtf } => (plain, html, rtf),
            codec::AtomicTextResolution::SkipCorrupted => return None,
        }
    };
    #[cfg(not(windows))]
    let (plain, html, rtf) = (ctx.get_text().ok(), ctx.get_html().ok(), ctx.get_rich_text().ok());

    let html = html.map(|body| codec::normalize_html_for_clipboard_write(&body));
    match codec::resolve_clipboard_text_or_image_payload(
        plain, html, rtf, ctx.has(ContentFormat::Image), false, MAX_CLIP_TEXT_BYTES,
        || read_clipboard_image(ctx),
    ) {
        ClipboardReadOutcome::Captured(payload, hash) => Some((payload, hash)),
        _ => None,
    }
}

fn read_clipboard_image(ctx: &ClipboardContext) -> Option<(ClipboardPayload, String)> {
    let png = ctx.get_buffer("PNG").or_else(|_| ctx.get_buffer("image/png")).ok();
    codec::resolve_clipboard_image_payload(png, || {
        let img = ctx.get_image().ok()?;
        let pixels = img.get_dynamic_image().ok()?;
        let (width, height) = (pixels.width(), pixels.height());
        if !codec::dimensions_within_decode_budget(width, height) {
            return None;
        }
        let mut buf = Cursor::new(Vec::new());
        pixels.write_to(&mut buf, ImageFormat::Png).ok()?;
        let payload = ClipboardPayload::Image { png_bytes: buf.into_inner(), width, height };
        let hash = payload_hash(&payload);
        Some((payload, hash))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_fingerprint_detects_consecutive_different_png_images() {
        let formats = vec!["image/png".to_owned()];
        assert_eq!(collect_probe_mimes(&formats), vec!["image/png"]);

        let png_a = b"\x89PNG\r\n\x1a\nfirst-screenshot-bytes";
        let png_b = b"\x89PNG\r\n\x1a\nsecond-screenshot-bytes";

        let fp_a1 = compute_probe_fingerprint(&formats, &[("image/png", png_a)]);
        let fp_a2 = compute_probe_fingerprint(&formats, &[("image/png", png_a)]);
        let fp_b = compute_probe_fingerprint(&formats, &[("image/png", png_b)]);

        assert!(fp_a1.is_some());
        assert_eq!(fp_a1, fp_a2);
        assert_ne!(fp_a1, fp_b);
    }

    #[test]
    fn wayland_fingerprint_detects_consecutive_different_files_and_rich_text() {
        let file_formats = vec!["text/uri-list".to_owned()];
        let f1 =
            compute_probe_fingerprint(&file_formats, &[("text/uri-list", b"file:///tmp/a.png")]);
        let f2 =
            compute_probe_fingerprint(&file_formats, &[("text/uri-list", b"file:///tmp/b.png")]);
        assert_ne!(f1, f2);

        let rich_formats = vec![
            "text/plain;charset=utf-8".to_owned(),
            "text/html".to_owned(),
        ];
        assert_eq!(
            collect_probe_mimes(&rich_formats),
            vec!["text/plain", "text/html"]
        );
        let r1 = compute_probe_fingerprint(
            &rich_formats,
            &[("text/plain", b"hello"), ("text/html", b"<b>hello</b>")],
        );
        let r2 = compute_probe_fingerprint(
            &rich_formats,
            &[("text/plain", b"hello"), ("text/html", b"<i>hello</i>")],
        );
        assert_ne!(r1, r2);
        assert!(compute_probe_fingerprint(&[], &[]).is_none());
    }
}
