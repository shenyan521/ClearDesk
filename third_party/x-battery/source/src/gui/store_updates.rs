use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StorePreparationAction {
    Install,
    Restart,
    ExitToStore,
}

pub(super) struct StorePreparation {
    pub(super) action: StorePreparationAction,
    pub(super) started: std::time::Instant,
    pub(super) worker: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
    pub(super) result: Option<Result<(), String>>,
    pub(super) canceled: bool,
}

impl StorePreparation {
    pub(super) fn can_finish(&self) -> bool {
        let complete = self.canceled || self.result.is_some();
        complete && (self.worker.is_none() || self.result.is_some())
    }
}

pub(super) struct StoreUpdates {
    pub(super) controller: crate::store::Controller,
    pub(super) preparation: RefCell<Option<StorePreparation>>,
    pub(super) writes_blocked: Cell<bool>,
    pub(super) ticking: Cell<bool>,
}

pub(super) fn save_store_checkpoint(shared: &Arc<Mutex<Shared>>) -> Result<(), String> {
    let gate = lock_shared(shared).history_gate.clone();
    let _guard = gate.lock().unwrap_or_else(|error| error.into_inner());
    let (samples, aliases) = {
        let mut state = lock_shared(shared);
        settings::save(&state.cfg)?;
        let (samples, mut aliases) = state.history_tracker.take_pending();
        aliases.extend(state.key_aliases.iter().map(|(old, new)| (old.clone(), new.clone())));
        (samples, aliases)
    };
    if !samples.is_empty() || !aliases.is_empty() {
        if let Err(error) = crate::history::update_device_history(&samples, &aliases, None) {
            lock_shared(shared).history_tracker.retry(samples, aliases);
            return Err(error);
        }
    }
    Ok(())
}

impl StoreUpdates {
    pub(super) fn new(hwnd: win32::Handle) -> Self {
        Self {
            controller: crate::store::Controller::new(hwnd),
            preparation: RefCell::new(None),
            writes_blocked: Cell::new(false),
            ticking: Cell::new(false),
        }
    }

    pub(super) fn view(&self) -> crate::store::View {
        let mut view = self.controller.view();
        if let Some(job) = self.preparation.borrow().as_ref() {
            view.phase = crate::store::Phase::Preparing;
            view.failure = None;
            view.restart_wait_secs = if job.action == StorePreparationAction::Install {
                self.controller.restart_wait_secs()
            } else {
                None
            };
        }
        view
    }

    pub(super) fn busy(&self) -> bool {
        self.controller.installing() || self.preparation.borrow().is_some()
    }

    /// 是否需要高频（200ms）轮询商店状态（包括检查中、下载中、准备中与安装中）。
    pub(super) fn polling(&self) -> bool {
        self.busy() || self.controller.view().phase.busy()
    }

    pub(super) fn close_action(&self, mode: &str, tray_enabled: bool, taskbar_available: bool) -> WindowCloseAction {
        if self.busy() { WindowCloseAction::Quit }
        else { window_close_action(mode, tray_enabled, taskbar_available) }
    }

    pub(super) fn begin(&self, action: StorePreparationAction, shared: &Arc<Mutex<Shared>>) -> bool {
        if self.busy() {
            return false;
        }
        if action == StorePreparationAction::Install {
            if !self.controller.begin_install() {
                return false;
            }
        } else if action == StorePreparationAction::Restart {
            if self.controller.view().phase != crate::store::Phase::RestartFailed { return false; }
        } else {
            self.controller.cancel();
        }
        let mut state = lock_shared(shared);
        state.observe_history();
        state.store_update_pending = true;
        drop(state);
        self.writes_blocked.set(true);
        self.preparation.replace(Some(StorePreparation {
            action,
            started: std::time::Instant::now(),
            worker: None,
            result: None,
            canceled: false,
        }));
        true
    }

    pub(super) fn cancel(&self) {
        let mut preparation = self.preparation.borrow_mut();
        if let Some(job) = preparation.as_mut() {
            job.canceled = true;
            return;
        }
        drop(preparation);
        self.controller.cancel();
    }

    pub(super) fn tick(&self, shared: &Arc<Mutex<Shared>>, signal: &Signal) -> (bool, Option<String>) {
        if self.ticking.replace(true) {
            return (false, None);
        }
        let before = self.view();
        let auto_check = lock_shared(shared).cfg.auto_check_updates;
        self.controller.tick(auto_check);
        if self.controller.view().phase == crate::store::Phase::AwaitingPreparation {
            self.begin(StorePreparationAction::Install, shared);
        }
        let mut error = None;
        let preparation = self.preparation.borrow_mut().take();
        if let Some(mut job) = preparation {
            if job.worker.is_none() && job.result.is_none() {
                if job.canceled {
                    job.result = Some(Ok(()));
                } else if job.action == StorePreparationAction::Install && !self.controller.restart_ready() {
                    job.started = std::time::Instant::now();
                } else if lock_shared(shared).writes_pending() {
                    if job.started.elapsed() >= Duration::from_secs(30) {
                        job.result = Some(Err(crate::ui::feedback::text(
                            "设备操作仍未完成，请稍后再安装。", "Device operations have not finished. Try installing later.",
                        ).into()));
                    }
                } else {
                    let (sender, receiver) = std::sync::mpsc::channel();
                    let shared_save = Arc::clone(shared);
                    std::thread::spawn(move || {
                        let _ = sender.send(save_store_checkpoint(&shared_save));
                    });
                    job.worker = Some(receiver);
                }
            }
            if job.result.is_none() {
                if let Some(worker) = &job.worker {
                    match worker.try_recv() {
                        Ok(result) => job.result = Some(result),
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => job.result = Some(Err(
                            crate::ui::feedback::text("保存任务未完成，请重试。", "The save task did not finish. Please retry.").into(),
                        )),
                        Err(std::sync::mpsc::TryRecvError::Empty) => {}
                    }
                }
            }
            if job.can_finish() {
                let result = job.result.take().unwrap_or(Ok(()));
                if job.canceled || result.is_err() {
                    if job.action == StorePreparationAction::Install {
                        if job.canceled { self.controller.preparation_canceled(); }
                        else { self.controller.preparation_failed(); }
                    }
                    error = result.err();
                    if let Some(error) = &error {
                        crate::diagnostics::event("store_update_prepare_failed", error);
                    }
                } else if job.action == StorePreparationAction::Install {
                    self.controller.install(self.controller.window_hidden());
                } else if job.action == StorePreparationAction::Restart {
                    self.controller.restart();
                } else if let Err(open_error) = crate::dynlight::shell_open(crate::store::UPDATES_URL) {
                    error = Some(open_error);
                } else {
                    signal.request_quit();
                    nwg::stop_thread_dispatch();
                }
            } else {
                self.preparation.replace(Some(job));
            }
        }
        if self.view().phase == crate::store::Phase::Restarting {
            signal.request_quit();
            nwg::stop_thread_dispatch();
        }
        if !self.busy() && self.writes_blocked.replace(false) {
            let mut state = lock_shared(shared);
            state.store_update_pending = false;
            state.observe_history();
        }
        let changed = before != self.view();
        self.ticking.set(false);
        (changed, error)
    }
}
