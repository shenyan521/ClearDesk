//! Directory change watcher: a single shared IOCP `ReadDirectoryChangesW` multiplexer thread
//! serves all watched directories (User Desktop, Public Desktop, and every folder portal),
//! exiting cleanly when no directories remain watched.

use crate::bindings::*;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use windows_core::{Error, PCWSTR, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FsEvent {
    Added(PathBuf),
    Removed(PathBuf),
    Modified(PathBuf),
    RenamedOld(PathBuf),
    RenamedNew(PathBuf),
    /// The buffer overflowed; callers must re-enumerate.
    Overflow,
}

const KEY_CONTROL: usize = 0;
const WATCH_BUF_BYTES: usize = 16 * 1024;

windows_core::link!("kernel32.dll" "system" fn CreateIoCompletionPort(
    file_handle: HANDLE,
    existing_completion_port: HANDLE,
    completion_key: usize,
    number_of_concurrent_threads: u32
) -> HANDLE);

windows_core::link!("kernel32.dll" "system" fn PostQueuedCompletionStatus(
    completion_port: HANDLE,
    bytes_transferred: u32,
    completion_key: usize,
    overlapped: *const OVERLAPPED
) -> windows_core::BOOL);

windows_core::link!("kernel32.dll" "system" fn GetQueuedCompletionStatus(
    completion_port: HANDLE,
    bytes_transferred: *mut u32,
    completion_key: *mut usize,
    overlapped: *mut *mut OVERLAPPED,
    milliseconds: u32
) -> windows_core::BOOL);

const FILTER: u32 = (FILE_NOTIFY_CHANGE_FILE_NAME
    | FILE_NOTIFY_CHANGE_DIR_NAME
    | FILE_NOTIFY_CHANGE_ATTRIBUTES
    | FILE_NOTIFY_CHANGE_LAST_WRITE) as u32;

struct DoneSignal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl DoneSignal {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn signal(&self) {
        let mut g = self.done.lock().unwrap_or_else(|e| e.into_inner());
        *g = true;
        self.cv.notify_all();
    }

    fn wait(&self) {
        let mut g = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !*g {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct ActiveWatch {
    id: usize,
    handle: HANDLE,
    dir: PathBuf,
    buf: Vec<u8>,
    overlapped: OVERLAPPED,
    pending: bool,
    removed: bool,
    running: Arc<AtomicBool>,
    done: Option<Arc<DoneSignal>>,
    on_events: Box<dyn Fn(Vec<FsEvent>) + Send + 'static>,
}

// SAFETY: ActiveWatch is moved once into the IOCP hub thread and owned exclusively there.
unsafe impl Send for ActiveWatch {}

impl ActiveWatch {
    fn arm(&mut self) -> bool {
        self.overlapped = OVERLAPPED::default();
        // SAFETY: `self` is heap-pinned inside `Box<ActiveWatch>` owned by the IOCP thread and is
        // never dropped until any pending overlapped I/O completes.
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.handle,
                self.buf.as_mut_ptr().cast(),
                self.buf.len() as u32,
                false,
                FILTER,
                None,
                Some(&mut self.overlapped),
                None,
            )
        };
        if ok.as_bool() {
            self.pending = true;
            true
        } else {
            self.pending = false;
            false
        }
    }

    fn close_handle(&mut self) {
        if !self.handle.0.is_null() && self.handle != INVALID_HANDLE_VALUE {
            // SAFETY: no I/O remains pending on this handle.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
            self.handle = HANDLE::default();
        }
    }
}

impl Drop for ActiveWatch {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if self.pending {
            // A hub shutdown may bypass the normal completion-packet cleanup.
            // SAFETY: keep the handle, buffer and OVERLAPPED alive through completion.
            unsafe {
                let _ = CancelIoEx(self.handle, Some(&self.overlapped));
                let mut bytes = 0;
                let _ = GetOverlappedResult(self.handle, &self.overlapped, &mut bytes, true);
            }
            self.pending = false;
        }
        self.close_handle();
        if let Some(done) = self.done.take() {
            done.signal();
        }
    }
}

enum HubMsg {
    Add(Box<ActiveWatch>),
    Remove { id: usize, done: Arc<DoneSignal> },
}

struct HubState {
    iocp: HANDLE,
    queue: VecDeque<HubMsg>,
    thread_alive: bool,
}

// SAFETY: kernel IOCP handle is thread-safe.
unsafe impl Send for HubState {}

struct WatcherHub {
    state: Mutex<HubState>,
}

impl WatcherHub {
    fn global() -> Result<&'static Self> {
        static HUB: OnceLock<std::result::Result<WatcherHub, i32>> = OnceLock::new();
        let res = HUB.get_or_init(|| {
            // SAFETY: creating a new standalone IOCP handle.
            let iocp = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, HANDLE::default(), 0, 1) };
            if iocp.0.is_null() {
                Err(Error::from_thread().code().0)
            } else {
                Ok(WatcherHub {
                    state: Mutex::new(HubState {
                        iocp,
                        queue: VecDeque::new(),
                        thread_alive: false,
                    }),
                })
            }
        });
        match res {
            Ok(hub) => Ok(hub),
            Err(code) => Err(Error::from_hresult(windows_core::HRESULT(*code))),
        }
    }

    fn iocp(&self) -> HANDLE {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).iocp
    }

    fn send(&self, msg: HubMsg) -> Result<()> {
        let iocp = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let iocp = g.iocp;
            g.queue.push_back(msg);
            if !g.thread_alive {
                g.thread_alive = true;
                let iocp_raw = iocp.0 as usize;
                let spawn_res = std::thread::Builder::new()
                    .name("cleardesk-fs-watch".into())
                    .stack_size(128 * 1024)
                    .spawn(move || hub_loop(HANDLE(iocp_raw as *mut core::ffi::c_void)));
                if let Err(e) = spawn_res {
                    g.thread_alive = false;
                    let _ = g.queue.pop_back();
                    return Err(Error::new(windows_core::HRESULT(E_FAIL.0), e.to_string()));
                }
            }
            iocp
        };
        // SAFETY: waking the IOCP worker thread with the reserved control completion key.
        unsafe {
            let _ = PostQueuedCompletionStatus(iocp, 0, KEY_CONTROL, core::ptr::null());
        }
        Ok(())
    }

    fn remove(&self, id: usize) {
        let done = DoneSignal::new();
        let iocp = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !g.thread_alive {
                return;
            }
            g.queue.push_back(HubMsg::Remove {
                id,
                done: done.clone(),
            });
            g.iocp
        };
        // SAFETY: waking the IOCP worker thread to cancel & drop watch `id`.
        unsafe {
            let _ = PostQueuedCompletionStatus(iocp, 0, KEY_CONTROL, core::ptr::null());
        }
        done.wait();
    }
}

fn hub_loop(iocp: HANDLE) {
    let Ok(hub) = WatcherHub::global() else {
        return;
    };
    let mut watches: HashMap<usize, Box<ActiveWatch>> = HashMap::new();
    loop {
        // Drain queued control messages first.
        loop {
            let msg = {
                let mut g = hub.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = g.queue.pop_front() {
                    Some(m)
                } else if watches.is_empty() {
                    // No active watches and no pending commands: exit cleanly until next watch.
                    g.thread_alive = false;
                    return;
                } else {
                    None
                }
            };
            let Some(msg) = msg else { break };
            match msg {
                HubMsg::Add(mut watch) => {
                    let id = watch.id;
                    if watch.arm() {
                        watches.insert(id, watch);
                    } else {
                        let err = unsafe { GetLastError() };
                        tracing::warn!(error = err, dir = %watch.dir.display(), "ReadDirectoryChangesW arm failed");
                        (watch.on_events)(vec![FsEvent::Overflow]);
                        drop(watch);
                    }
                }
                HubMsg::Remove { id, done } => {
                    if let Some(watch) = watches.get_mut(&id) {
                        watch.removed = true;
                        watch.done = Some(done);
                        if watch.pending {
                            // SAFETY: cancels pending overlapped I/O; completion delivers cleanup.
                            unsafe {
                                let _ = CancelIoEx(watch.handle, Some(&watch.overlapped));
                            }
                        } else {
                            watches.remove(&id);
                        }
                    } else {
                        done.signal();
                    }
                }
            }
        }

        let mut bytes: u32 = 0;
        let mut key: usize = 0;
        let mut ov: *mut OVERLAPPED = core::ptr::null_mut();
        // SAFETY: blocking wait on our valid IOCP handle.
        let ok = unsafe { GetQueuedCompletionStatus(iocp, &mut bytes, &mut key, &mut ov, INFINITE) };
        if key == KEY_CONTROL {
            continue;
        }
        let Some(mut watch) = watches.remove(&key) else {
            continue;
        };
        watch.pending = false;
        if watch.removed {
            // Dropping `watch` closes its handle and signals `done`.
            drop(watch);
            continue;
        }
        if !ok.as_bool() {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOTIFY_ENUM_DIR as u32 {
                (watch.on_events)(vec![FsEvent::Overflow]);
                if watch.arm() {
                    watches.insert(key, watch);
                }
            } else {
                tracing::warn!(error = err, dir = %watch.dir.display(), "ReadDirectoryChangesW failed; watcher exiting");
                (watch.on_events)(vec![FsEvent::Overflow]);
                drop(watch);
            }
            continue;
        }
        if bytes == 0 {
            (watch.on_events)(vec![FsEvent::Overflow]);
        } else {
            let n = (bytes as usize).min(watch.buf.len());
            let events = parse(&watch.buf[..n], &watch.dir);
            if !events.is_empty() {
                (watch.on_events)(events);
            }
        }
        if watch.arm() {
            watches.insert(key, watch);
        } else {
            let err = unsafe { GetLastError() };
            tracing::warn!(error = err, dir = %watch.dir.display(), "ReadDirectoryChangesW re-arm failed; watcher exiting");
            (watch.on_events)(vec![FsEvent::Overflow]);
            drop(watch);
        }
    }
}

static NEXT_WATCH_ID: AtomicUsize = AtomicUsize::new(1);

/// Watches a single directory (non-recursive). Dropping unregisters it from the shared IOCP thread.
pub struct DirWatcher {
    id: usize,
    running: Arc<AtomicBool>,
    /// Creation time of the folder the handle was opened on (see [`Self::still_at`]).
    created: Option<u64>,
}

impl DirWatcher {
    /// Starts watching `dir`; `on_events` runs on the shared watcher thread for every batch.
    pub fn start(dir: &Path, on_events: impl Fn(Vec<FsEvent>) + Send + 'static) -> Result<Self> {
        use std::os::windows::ffi::OsStrExt;
        let hub = WatcherHub::global()?;
        let wide: Vec<u16> = dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: opening an overlapped directory handle for change notification.
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_LIST_DIRECTORY as u32,
                (FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE) as u32,
                None,
                OPEN_EXISTING as u32,
                (FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED) as u32,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
            return Err(Error::from_thread());
        }
        let id = NEXT_WATCH_ID.fetch_add(1, Ordering::Relaxed);
        // SAFETY: associating the newly opened overlapped handle with our shared IOCP.
        let associated = unsafe { CreateIoCompletionPort(handle, hub.iocp(), id, 0) };
        if associated.0.is_null() {
            let err = Error::from_thread();
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(err);
        }
        let running = Arc::new(AtomicBool::new(true));
        let created = folder_created(dir);
        let watch = Box::new(ActiveWatch {
            id,
            handle,
            dir: dir.to_path_buf(),
            buf: vec![0u8; WATCH_BUF_BYTES],
            overlapped: OVERLAPPED::default(),
            pending: false,
            removed: false,
            running: running.clone(),
            done: None,
            on_events: Box::new(on_events),
        });
        hub.send(HubMsg::Add(watch))?;
        Ok(Self {
            id,
            running,
            created,
        })
    }

    /// False when the folder this watcher follows is no longer the one at `dir`: the handle
    /// moves with a folder that is renamed or moved away, so the watcher keeps running on it,
    /// and a new folder made at `dir` has another creation time.
    pub fn still_at(&self, dir: &Path) -> bool {
        self.created.is_none() || folder_created(dir) == self.created
    }

    /// False once the watcher has exited (its folder was deleted, renamed or unmounted).
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        if let Ok(hub) = WatcherHub::global() {
            hub.remove(self.id);
        }
    }
}

fn folder_created(dir: &Path) -> Option<u64> {
    use std::os::windows::fs::MetadataExt;
    std::fs::metadata(dir).ok().map(|m| m.creation_time())
}

fn parse(buf: &[u8], dir: &Path) -> Vec<FsEvent> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    loop {
        if offset + 12 > buf.len() {
            break;
        }
        // SAFETY: bounds checked above; FILE_NOTIFY_INFORMATION header is three u32s followed by
        // a UTF-16 name of FileNameLength bytes.
        let next = u32::from_ne_bytes(buf[offset..offset + 4].try_into().unwrap()) as usize;
        let action = u32::from_ne_bytes(buf[offset + 4..offset + 8].try_into().unwrap());
        let name_len =
            u32::from_ne_bytes(buf[offset + 8..offset + 12].try_into().unwrap()) as usize;
        let name_start = offset + 12;
        let name_end = (name_start + name_len).min(buf.len());
        let name_u16: Vec<u16> = buf[name_start..name_end]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_ne_bytes([c[0], c[1]]))
            .collect();
        let name = String::from_utf16_lossy(&name_u16);
        let path = dir.join(name);
        let ev = match action {
            a if a == FILE_ACTION_ADDED as u32 => Some(FsEvent::Added(path)),
            a if a == FILE_ACTION_REMOVED as u32 => Some(FsEvent::Removed(path)),
            a if a == FILE_ACTION_MODIFIED as u32 => Some(FsEvent::Modified(path)),
            a if a == FILE_ACTION_RENAMED_OLD_NAME as u32 => Some(FsEvent::RenamedOld(path)),
            a if a == FILE_ACTION_RENAMED_NEW_NAME as u32 => Some(FsEvent::RenamedNew(path)),
            _ => None,
        };
        if let Some(ev) = ev {
            out.push(ev);
        }
        if next == 0 {
            break;
        }
        offset += next;
    }
    out
}
