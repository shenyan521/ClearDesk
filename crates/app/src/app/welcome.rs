//! ClearDesk modification: offline manual and a non-takeover first-run welcome.

use super::*;

impl App {
    pub(super) fn offer_welcome(&mut self) {
        match crate::notice::Notice::show(
            &self.ctx,
            "ClearDesk",
            "右键托盘图标即可新建分区或切换模式。",
            "打开设置",
            crate::notice::locale(),
        ) {
            Ok(notice) => self.welcome = Some(notice),
            Err(error) => tracing::warn!(%error, "welcome notice not shown"),
        }
    }

    pub(super) fn open_manual(&mut self) {
        // Keep manual viewing inside ClearDesk Settings instead of launching an OS browser.
        self.open_settings();
        if let Some(host) = &self.settings {
            host.navigate_manual();
        }
    }
}

impl App {
    pub(super) fn on_notice(&mut self, event: crate::notice::NoticeEvent) {
        if self.welcome.take().is_some() && event == crate::notice::NoticeEvent::Action {
            self.open_manual();
        }
    }

    pub(super) fn redraw_notices(&self) {
        if let Some(notice) = &self.welcome { notice.redraw(); }
    }
}
