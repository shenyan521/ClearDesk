//! Take one Win32 clipboard lock for all text representations of a copy operation.

use crate::clipboard::AtomicClipboardTextSnapshot;
use std::{sync::OnceLock, thread, time::Duration};
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
    RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::core::w;

pub(crate) fn sequence() -> Option<u64> {
    let seq = unsafe { GetClipboardSequenceNumber() };
    (seq != 0).then_some(u64::from(seq))
}

struct ClipboardLock;

impl Drop for ClipboardLock {
    fn drop(&mut self) {
        // SAFETY: This thread owns the clipboard until the guard goes out of scope.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

impl ClipboardLock {
    fn bytes(&self, format: u32, limit: usize, truncate: bool) -> Option<Vec<u8>> {
        // SAFETY: Windows retains ownership of the HGLOBAL. The clipboard stays open
        // and the allocation stays locked throughout the bounded copy.
        unsafe {
            let handle = HGLOBAL(GetClipboardData(format).ok()?.0);
            let size = GlobalSize(handle);
            if size == 0 || (size > limit && !truncate) {
                return None;
            }
            let ptr = GlobalLock(handle).cast::<u8>();
            if ptr.is_null() {
                return None;
            }
            let bytes = std::slice::from_raw_parts(ptr, size.min(limit)).to_vec();
            let _ = GlobalUnlock(handle);
            Some(bytes)
        }
    }

    fn string(&self, format: u32, limit: usize) -> Option<String> {
        let bytes = self.bytes(format, limit, false)?;
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        (end != 0).then(|| String::from_utf8_lossy(&bytes[..end]).into_owned())
    }
}

pub(crate) fn read(limit: usize) -> Option<AtomicClipboardTextSnapshot> {
    static RICH: OnceLock<(u32, u32)> = OnceLock::new();
    let &(html, rtf) = RICH.get_or_init(|| unsafe {
        (
            RegisterClipboardFormatW(w!("HTML Format")),
            RegisterClipboardFormatW(w!("Rich Text Format")),
        )
    });
    for attempt in 0..3 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(8));
        }
        if unsafe { OpenClipboard(None) }.is_err() {
            continue;
        }
        let lock = ClipboardLock;
        let before = sequence();
        let mut snapshot = AtomicClipboardTextSnapshot {
            sequence: before,
            ..Default::default()
        };
        if let Some(mut raw) = lock.bytes(13, limit * 2 + 2, true) {
            let units: Vec<u16> = raw
                .chunks_exact(2)
                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                .take_while(|&u| u != 0)
                .collect();
            raw.truncate(units.len() * 2);
            snapshot.plain_text = Some(String::from_utf16_lossy(&units));
            snapshot.plain_utf16_le_bytes = Some(raw);
        }
        snapshot.html_raw = lock.string(html, limit);
        snapshot.rtf_raw = lock.string(rtf, limit);
        snapshot.locale_lcid = lock
            .bytes(16, 4, true)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes);
        if sequence() == before {
            return Some(snapshot);
        }
    }
    None
}
