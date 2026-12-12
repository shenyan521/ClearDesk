use super::feedback::text;
use super::gfx::{Align, Painter, R};
use super::pages::button;
use super::widget::{Act, Ui};
use crate::store::{Failure, InstallProgress, InstallStage, Phase, View};

fn title(view: &View) -> String {
    if view.portable {
        return match view.phase {
            Phase::Unsupported => text("版本更新", "App updates").into(),
            Phase::Idle => text("尚未检查更新", "Not checked yet").into(),
            Phase::Checking => text("正在检查新版本…", "Checking for updates…").into(),
            Phase::Available => match view.latest_version.as_deref() {
                Some(ver) if !ver.is_empty() => {
                    let v = ver.trim_start_matches(['v', 'V']);
                    if crate::i18n::english() {
                        format!("New version v{v} available")
                    } else {
                        format!("发现新版本 v{v}")
                    }
                }
                _ => text("发现新版本", "New version available").into(),
            },
            Phase::Current => text("当前已是最新版本", "You're up to date").into(),
            Phase::CheckFailed => text("暂时无法检查更新", "Unable to check for updates").into(),
            Phase::Downloading => text("正在下载更新…", "Downloading update…").into(),
            Phase::AwaitingPreparation | Phase::Preparing => {
                text("正在准备更新…", "Preparing update…").into()
            }
            Phase::Installing => match view.progress.map(|p| p.stage) {
                Some(InstallStage::Deploying) => {
                    text("正在替换并重启…", "Applying update & restarting…").into()
                }
                _ => text("正在下载更新…", "Downloading update…").into(),
            },
            Phase::Installed | Phase::Restarting => text("正在重启…", "Restarting…").into(),
            Phase::RestartFailed => text("更新已完成，重启失败", "Update applied; restart failed").into(),
            Phase::Canceled => text("本次更新操作已取消", "Update operation canceled").into(),
            Phase::UpdateFailed => text("本次更新未完成", "Update did not complete").into(),
        };
    }
    match view.phase {
        Phase::Unsupported => text("微软商店更新", "Microsoft Store updates"),
        Phase::Idle => text("尚未检查更新", "Not checked yet"),
        Phase::Checking => text("正在检查微软商店更新…", "Checking Microsoft Store…"),
        Phase::Available => {
            if view.mandatory {
                text(
                    "微软商店有重要修复更新",
                    "Important update available in Microsoft Store",
                )
            } else {
                text(
                    "微软商店有可用更新",
                    "An update is available in Microsoft Store",
                )
            }
        }
        Phase::Current => text(
            "微软商店暂无可用更新",
            "No updates available in Microsoft Store",
        ),
        Phase::CheckFailed => text("暂时无法检查更新", "Unable to check for updates"),
        Phase::Downloading => text("正在下载更新…", "Downloading update…"),
        Phase::AwaitingPreparation | Phase::Preparing => {
            if view.downloaded {
                text("更新已下载，准备安装…", "Update downloaded; preparing to install…")
            } else {
                text("正在准备更新…", "Preparing update…")
            }
        }
        Phase::Installing => match view.progress.map(|p| p.stage) {
            Some(InstallStage::Downloading) => text("正在下载更新…", "Downloading update…"),
            Some(InstallStage::Deploying) => text("正在安装更新…", "Installing update…"),
            _ if view.downloaded => text("正在安装更新…", "Installing update…"),
            _ => text(
                "正在下载并安装更新…",
                "Downloading and installing update…",
            ),
        },
        Phase::Installed | Phase::Restarting => text("正在重启…", "Restarting…"),
        Phase::RestartFailed => text("更新已安装，重启失败", "Update installed; restart failed"),
        Phase::Canceled => text("本次更新操作已取消", "Update operation canceled"),
        Phase::UpdateFailed => text("本次更新未完成", "Update did not complete"),
    }
    .into()
}

fn progress_bar(view: &View) -> Option<(f32, String)> {
    match view.phase {
        Phase::Downloading => match view.progress {
            Some(InstallProgress {
                stage: InstallStage::Downloading,
                percent,
            }) => Some(((f32::from(percent) / 100.0).clamp(0.03, 1.0), format!("{percent}%"))),
            Some(InstallProgress {
                stage: InstallStage::Deploying,
                ..
            }) => Some((1.0, "100%".into())),
            _ => Some((0.06, text("等待下载", "Queued").into())),
        },
        Phase::AwaitingPreparation | Phase::Preparing => {
            if view.downloaded {
                let label = match view.restart_wait_secs {
                    Some(secs) => format!("{secs}s"),
                    None => text("准备安装", "Ready").into(),
                };
                Some((1.0, label))
            } else {
                let label = match view.restart_wait_secs {
                    Some(secs) => format!("{secs}s"),
                    None => text("准备中", "Preparing").into(),
                };
                Some((0.12, label))
            }
        }
        Phase::Installing => match view.progress {
            Some(InstallProgress {
                stage: InstallStage::Downloading,
                percent,
            }) => Some(((f32::from(percent) / 100.0).clamp(0.03, 1.0), format!("{percent}%"))),
            Some(InstallProgress {
                stage: InstallStage::Deploying,
                ..
            }) => Some((1.0, text("安装中", "Installing").into())),
            _ if view.downloaded => Some((1.0, text("安装中", "Installing").into())),
            _ => Some((0.06, text("等待下载", "Queued").into())),
        },
        Phase::Installed | Phase::Restarting => Some((1.0, "100%".into())),
        _ => None,
    }
}

fn description(view: &View) -> String {
    let message: String = match view.phase {
        Phase::Unsupported => String::new(),
        Phase::Idle => text("点击「检查更新」查看最新版本。", "Select Check for updates to check the latest version.").into(),
        Phase::Checking | Phase::Current => String::new(),
        Phase::Available => {
            if view.portable {
                text(
                    "将下载新版程序并校验 SHA-256，完成后自动替换并重启。",
                    "Downloads the latest release, verifies SHA-256, replaces the executable, and restarts.",
                )
                .into()
            } else if view.mandatory {
                text(
                    "微软商店已发布重要修复更新，建议立即更新，完成后自动重启。",
                    "An important fix is available in Microsoft Store. Update now and restart automatically.",
                )
                .into()
            } else {
                text("更新完成后自动重启。", "Restarts automatically after updating.").into()
            }
        }
        Phase::CheckFailed | Phase::UpdateFailed | Phase::RestartFailed => text("请稍后重试。", "Try again later.").into(),
        Phase::Downloading => match view.progress.map(|p| p.stage) {
            Some(InstallStage::Downloading | InstallStage::Deploying) => {
                text("下载完成后将自动安装并重启。", "Installs and restarts automatically when download finishes.").into()
            }
            _ => text("正在等待微软商店开始下载…", "Waiting for Microsoft Store download…").into(),
        },
        Phase::AwaitingPreparation | Phase::Preparing => match (view.downloaded, view.restart_wait_secs) {
            (true, Some(secs)) => {
                if crate::i18n::english() {
                    format!("Update downloaded. Waiting for auto-restart readiness (~{secs}s)…")
                } else {
                    format!("更新包已下载，等待系统自动重启就绪（约 {secs} 秒）…")
                }
            }
            (false, Some(secs)) => {
                if crate::i18n::english() {
                    format!("Waiting for auto-restart readiness (~{secs}s)…")
                } else {
                    format!("正在等待系统自动重启就绪（约 {secs} 秒）…")
                }
            }
            (true, None) => text("正在保存设置并开始安装更新。", "Saving settings and starting installation.").into(),
            (false, None) => text("正在保存设置并准备安全更新。", "Saving settings and preparing to update.").into(),
        },
        Phase::Installing => match view.progress.map(|p| p.stage) {
            Some(InstallStage::Downloading) => text("下载完成后将自动安装并重启。", "Installs and restarts automatically when download finishes.").into(),
            Some(InstallStage::Deploying) => text("下载已完成，正在部署并准备重启。", "Download complete; deploying and preparing to restart.").into(),
            _ if view.downloaded => text("下载已完成，正在部署并准备重启。", "Download complete; deploying and preparing to restart.").into(),
            _ => text("正在等待微软商店开始下载…", "Waiting for Microsoft Store download…").into(),
        },
        Phase::Installed | Phase::Restarting => text("更新已安装完成，正在重启应用。", "Update installed; restarting app.").into(),
        Phase::Canceled => String::new(),
    };
    let detail = match view.failure {
        Some(Failure::Windows(code)) => format!(" (0x{:08X})", code as u32),
        Some(Failure::TimedOut) => {
            if view.portable {
                format!(
                    " {}",
                    text(
                        "连接 GitHub 超时，请检查网络或手动前往发布页下载。",
                        "Connection to GitHub timed out. Check your network or open Releases.",
                    )
                )
            } else {
                format!(
                    " {}",
                    text(
                        "连接微软商店超时，请检查网络后重试。",
                        "The Store connection timed out. Check your network and try again.",
                    )
                )
            }
        }
        Some(Failure::LowBattery) => format!(
            " {}",
            text("当前电脑电量较低，接通电源后再试会更稳妥。", "Your computer's battery is low. Plug in power and try again.")
        ),
        Some(Failure::WifiRecommended) => format!(
            " {}",
            text("当前网络环境受限，商店建议切换至 Wi-Fi 后更新。", "The connection is metered. Microsoft Store recommends Wi-Fi to update.")
        ),
        Some(Failure::WifiRequired) => format!(
            " {}",
            text("当前网络受限，需要连接 Wi-Fi 才能通过商店下载更新。", "Microsoft Store requires a Wi-Fi connection to download updates.")
        ),
        _ => String::new(),
    };
    format!("{message}{detail}")
}

fn actions(view: &View, home: bool) -> Vec<(&'static str, Act, bool)> {
    let mut actions = Vec::new();
    if view.phase == Phase::Unsupported {
        return actions;
    }
    match view.phase {
        Phase::RestartFailed => actions.push((text("重启软件", "Restart app"), Act::RestartUpdatedApp, true)),
        Phase::Available | Phase::Canceled | Phase::CheckFailed | Phase::UpdateFailed
            if view.available =>
        {
            actions.push((
                text("立即更新", "Update now"),
                Act::UpdateNow,
                true,
            ));
        }
        Phase::Checking => {
            actions.push((text("取消", "Cancel"), Act::CancelUpdate, false));
        }
        Phase::Downloading | Phase::AwaitingPreparation | Phase::Preparing if !view.mandatory => {
            actions.push((text("取消", "Cancel"), Act::CancelUpdate, false));
        }
        _ => {}
    }
    if !matches!(
        view.phase,
        Phase::Downloading | Phase::Preparing | Phase::Installing | Phase::Installed | Phase::Restarting
    ) {
        if view.portable {
            actions.push((
                text("查看发布页", "GitHub Releases"),
                Act::OpenRepo,
                false,
            ));
        } else {
            actions.push((
                text("商店更新说明", "Store release information"),
                Act::OpenStore,
                false,
            ));
        }
    }
    if !view.portable
        && !home
        && !view.phase.busy()
        && matches!(
            view.phase,
            Phase::Available
                | Phase::CheckFailed
                | Phase::UpdateFailed
                | Phase::Canceled
        )
    {
        actions.push((
            text("退出并在商店更新", "Exit and update in Store"),
            Act::ExitToStoreUpdate,
            false,
        ));
    }
    if home
        && view.home_visible
        && !view.mandatory
        && !view.phase.busy()
        && view.phase != Phase::Installed
    {
        actions.push((text("稍后", "Later"), Act::DismissUpdate, false));
    }
    actions
}

fn dialog_actions() -> [(&'static str, Act, bool); 2] {
    [
        (text("稍后", "Later"), Act::CloseUpdateDialog, false),
        (text("立即更新", "Update now"), Act::UpdateNow, true),
    ]
}

pub fn dialog(painter: &mut Painter, ui: &mut Ui, width: f32, height: f32, mandatory: bool) {
    let theme = painter.t;
    painter.rect(R::new(0.0, 0.0, width, height), 0x7500_0000);
    let dialog_width = if crate::i18n::english() { 480.0 } else { 400.0 };
    let area = R::new((width - dialog_width) / 2.0, (height - 190.0) / 2.0, dialog_width, 190.0);
    painter.card(area, 12.0, theme.card, theme.border);
    let heading = if mandatory {
        text("发现重要修复更新", "Important update available")
    } else {
        text("发现新版本", "Update available")
    };
    let body = if mandatory {
        text(
            "微软商店已发布重要修复更新，建议立即更新，完成后自动重启。",
            "An important fix is available in Microsoft Store. Update now and restart automatically.",
        )
    } else {
        text("立即更新 X-Battery，完成后自动重启。", "Update X-Battery and restart automatically.")
    };
    painter.text(heading,
        R::new(area.x + 24.0, area.y + 22.0, area.w - 48.0, 26.0),
        16.0, true, theme.text, Align::Left);
    painter.text_wrap(body,
        R::new(area.x + 24.0, area.y + 60.0, area.w - 48.0, 48.0),
        13.0, theme.text2);
    let update = R::new(area.right() - 140.0, area.bottom() - 58.0, 116.0, 34.0);
    let later = R::new(update.x - 100.0, update.y, 88.0, update.h);
    let [later_act, update_act] = dialog_actions();
    for (rect, (label, action, primary)) in [(later, later_act), (update, update_act)] {
        painter.round(rect, 6.0, if primary { theme.accent } else { theme.card });
        if !primary { painter.round_stroke(rect, 6.0, theme.border, 1.0); }
        painter.text(label, rect, 13.0, primary,
            if primary { 0xFFFF_FFFF } else { theme.text }, Align::Center);
        ui.dialog_hot(rect, action);
    }
}

fn format_last_checked(day: u32) -> String {
    format!(
        "{} {:04}-{:02}-{:02}",
        text("最近成功检查：", "Last successful check:"),
        day / 10000,
        day / 100 % 100,
        day % 100
    )
}

/// 根据测量宽度估算说明文字换行高度，避免卡片内出现多余空白。
fn estimate_desc_height(text_w: f32, line_w: f32) -> f32 {
    if line_w <= 0.0 {
        return 0.0;
    }
    let lines = ((line_w * 1.08) / text_w.max(60.0)).ceil().clamp(1.0, 4.0);
    lines * 18.0
}

pub fn card(painter: &mut Painter, ui: &mut Ui, view: &View, area: R, home: bool) -> f32 {
    if view.phase == Phase::Unsupported {
        return 0.0;
    }
    let theme = painter.t;
    let controls = actions(view, home);
    let description = description(view);
    let progress = progress_bar(view);
    let checked = (!home).then_some(view.last_checked_day).flatten().map(format_last_checked);
    let text_width = (area.w - 36.0).max(100.0);
    let title_str = title(view);
    let title_color = if view.failure.is_some() {
        theme.warn
    } else {
        theme.text
    };
    let status_dot = if view.failure.is_some() {
        Some(theme.warn)
    } else if view.phase == Phase::Available {
        Some(theme.accent)
    } else {
        None
    };

    // 关于页在无说明、无进度条且至多一个操作按钮时（如“暂无可用更新”），采用紧凑单行布局，
    // 与下方“项目主页”卡片高度和视觉节奏保持一致。
    if !home && description.is_empty() && progress.is_none() && controls.len() <= 1 {
        let height = 74.0;
        let card = R::new(area.x, area.y, area.w, height);
        painter.card(card, 10.0, theme.card, theme.border);
        let mut right_edge = card.right() - 18.0;
        if let Some((label, action, primary)) = controls.into_iter().next() {
            let btn_w = (painter.measure(label, 12.5, primary).0 + 26.0)
                .max(76.0)
                .min(text_width * 0.5);
            let btn = R::new(card.right() - 18.0 - btn_w, card.cy() - 16.0, btn_w, 32.0);
            button(painter, ui, btn, label, primary, action);
            right_edge = btn.x - 16.0;
        }
        let left_w = (right_edge - (card.x + 18.0)).max(60.0);
        if let Some(ref checked_text) = checked {
            painter.text(
                &title_str,
                R::new(card.x + 18.0, card.y + 15.0, left_w, 22.0),
                14.0,
                true,
                title_color,
                Align::Left,
            );
            painter.text(
                checked_text,
                R::new(card.x + 18.0, card.y + 41.0, left_w, 18.0),
                12.0,
                false,
                theme.text3,
                Align::Left,
            );
        } else {
            painter.text(
                &title_str,
                R::new(card.x + 18.0, card.y, left_w, height),
                14.0,
                true,
                title_color,
                Align::Left,
            );
        }
        return height;
    }

    let dot_offset = if status_dot.is_some() { 15.0 } else { 0.0 };
    let title_w = painter.measure(&title_str, 14.0, true).0 + dot_offset;
    let checked_w = checked
        .as_deref()
        .map(|s| painter.measure(s, 11.5, false).0 + 4.0)
        .unwrap_or(0.0);
    let inline_checked = checked.is_some() && title_w + 16.0 + checked_w <= text_width;

    let desc_h = if description.is_empty() {
        0.0
    } else {
        estimate_desc_height(text_width, painter.measure(&description, 12.0, false).0)
    };
    let title_y = area.y + 15.0;
    let desc_y = title_y + 25.0;
    let mut cursor_y = if desc_h > 0.0 {
        desc_y + desc_h
    } else {
        title_y + 22.0
    };
    let progress_y = if progress.is_some() {
        let py = cursor_y + 10.0;
        cursor_y = py + 20.0;
        Some(py)
    } else {
        None
    };

    let mut control_rects = Vec::new();
    if !controls.is_empty() {
        let mut control_x = area.x + 18.0;
        let mut control_y = cursor_y + 14.0;
        for (label, action, primary) in controls {
            let width = (painter.measure(label, 12.5, primary).0 + 26.0)
                .max(72.0)
                .min(text_width);
            if control_x > area.x + 18.0 && control_x + width > area.right() - 18.0 {
                control_x = area.x + 18.0;
                control_y += 40.0;
            }
            let rect = R::new(control_x, control_y, width, 32.0);
            control_rects.push((rect, label, action, primary));
            control_x += width + 8.0;
        }
        cursor_y = control_y + 32.0;
    }

    let stacked_checked_y = if checked.is_some() && !inline_checked {
        let y = cursor_y + 10.0;
        cursor_y = y + 16.0;
        Some(y)
    } else {
        None
    };

    let height = (cursor_y - area.y + 16.0).max(58.0);
    let card = R::new(area.x, area.y, area.w, height);
    painter.card(
        card,
        10.0,
        theme.card,
        if home || view.phase == Phase::Available {
            theme.accent
        } else {
            theme.border
        },
    );
    if let Some(dot_color) = status_dot {
        painter.round(
            R::new(card.x + 18.0, title_y + 7.0, 8.0, 8.0),
            4.0,
            dot_color,
        );
    }
    let title_box_w = if inline_checked {
        (text_width - checked_w - 12.0).max(80.0)
    } else {
        text_width
    };
    painter.text(
        &title_str,
        R::new(card.x + 18.0 + dot_offset, title_y, (title_box_w - dot_offset).max(60.0), 22.0),
        14.0,
        true,
        title_color,
        Align::Left,
    );
    if inline_checked {
        if let Some(ref checked_text) = checked {
            painter.text(
                checked_text,
                R::new(card.right() - 18.0 - checked_w, title_y + 2.0, checked_w, 18.0),
                11.5,
                false,
                theme.text3,
                Align::Right,
            );
        }
    }
    if desc_h > 0.0 {
        painter.text_wrap(
            &description,
            R::new(card.x + 18.0, desc_y, text_width, desc_h + 2.0),
            12.0,
            theme.text2,
        );
    }
    if let (Some((ratio, label)), Some(py)) = (progress, progress_y) {
        let label_w = (painter.measure(&label, 12.0, true).0 + 8.0).clamp(48.0, 96.0);
        let track_w = (text_width - label_w - 12.0).max(60.0);
        let track = R::new(card.x + 18.0, py + 5.0, track_w, 8.0);
        painter.round(track, 4.0, theme.bg_sunken);
        painter.round_stroke(track, 4.0, theme.border, 1.0);
        let fill_w = (track.w * ratio.clamp(0.0, 1.0)).max(8.0).min(track.w);
        painter.round(R::new(track.x, track.y, fill_w, track.h), 4.0, theme.accent);
        painter.text(
            &label,
            R::new(track.right() + 12.0, py, label_w, 18.0),
            12.0,
            true,
            theme.accent,
            Align::Right,
        );
    }
    for (rect, label, action, primary) in control_rects {
        button(painter, ui, rect, label, primary, action);
    }
    if let (Some(y), Some(ref checked_text)) = (stacked_checked_y, checked) {
        painter.text(
            checked_text,
            R::new(card.x + 18.0, y, text_width, 16.0),
            11.5,
            false,
            theme.text3,
            Align::Left,
        );
    }
    height
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(phase: Phase, available: bool) -> View {
        View {
            phase,
            available,
            mandatory: false,
            home_visible: available,
            failure: None,
            last_checked_day: None,
            progress: None,
            downloaded: false,
            restart_wait_secs: None,
            portable: false,
            latest_version: None,
        }
    }

    #[test]
    fn available_update_has_one_action_and_no_second_install_step() {
        let offered = actions(&view(Phase::Available, true), true);
        assert!(offered
            .iter()
            .any(|(_, action, _)| *action == Act::UpdateNow));
        for phase in [
            Phase::Downloading,
            Phase::AwaitingPreparation,
            Phase::Preparing,
            Phase::Installing,
            Phase::Installed,
        ] {
            assert!(!actions(&view(phase, true), true).iter()
                .any(|(_, action, _)| matches!(action, Act::UpdateNow | Act::DismissUpdate)));
        }
    }

    #[test]
    fn unsupported_and_failed_checks_never_offer_unconfirmed_downloads() {
        for phase in [
            Phase::Unsupported,
            Phase::Idle,
            Phase::Current,
            Phase::CheckFailed,
        ] {
            assert!(!actions(&view(phase, false), false)
                .iter()
                .any(|(_, action, _)| *action == Act::UpdateNow));
        }
    }

    #[test]
    fn unsupported_builds_have_no_store_update_controls() {
        for home in [false, true] {
            assert!(actions(&view(Phase::Unsupported, true), home).is_empty());
        }
    }

    #[test]
    fn official_install_cannot_be_interrupted_by_an_in_app_cancel() {
        assert!(actions(&view(Phase::Installing, true), false).is_empty());
        assert!(actions(&view(Phase::Downloading, true), false)
            .iter()
            .any(|(_, action, _)| *action == Act::CancelUpdate));
        assert!(actions(&view(Phase::Preparing, true), false)
            .iter()
            .any(|(_, action, _)| *action == Act::CancelUpdate));
    }

    #[test]
    fn postponing_is_only_offered_on_the_home_card() {
        assert!(actions(&view(Phase::Available, true), true)
            .iter()
            .any(|(_, action, _)| *action == Act::DismissUpdate));
        assert!(!actions(&view(Phase::Available, true), false)
            .iter()
            .any(|(_, action, _)| *action == Act::DismissUpdate));
    }

    #[test]
    fn update_dialog_later_only_closes_dialog_without_dismissing_home_card() {
        let [later, update] = dialog_actions();
        assert_eq!(later.1, Act::CloseUpdateDialog);
        assert_eq!(update.1, Act::UpdateNow);
    }

    #[test]
    fn update_progress_bar_reflects_preparation_download_and_deployment() {
        assert!(progress_bar(&view(Phase::Available, true)).is_none());
        assert!(progress_bar(&view(Phase::Preparing, true)).is_some());

        let mut downloading = view(Phase::Installing, true);
        downloading.progress = Some(InstallProgress {
            stage: InstallStage::Downloading,
            percent: 42,
        });
        let (ratio, label) = progress_bar(&downloading).unwrap();
        assert!((ratio - 0.42).abs() < 0.001);
        assert_eq!(label, "42%");

        downloading.progress = Some(InstallProgress {
            stage: InstallStage::Deploying,
            percent: 100,
        });
        let (deploy_ratio, _) = progress_bar(&downloading).unwrap();
        assert_eq!(deploy_ratio, 1.0);
        assert_eq!(progress_bar(&view(Phase::Installed, false)).unwrap().1, "100%");

        let mut pre_download = view(Phase::Downloading, true);
        pre_download.progress = Some(InstallProgress {
            stage: InstallStage::Downloading,
            percent: 65,
        });
        let (dl_ratio, dl_label) = progress_bar(&pre_download).unwrap();
        assert!((dl_ratio - 0.65).abs() < 0.001);
        assert_eq!(dl_label, "65%");

        let mut waiting_restart = view(Phase::Preparing, true);
        waiting_restart.downloaded = true;
        waiting_restart.restart_wait_secs = Some(28);
        let (wait_ratio, wait_label) = progress_bar(&waiting_restart).unwrap();
        assert_eq!(wait_ratio, 1.0);
        assert_eq!(wait_label, "28s");
        assert!(description(&waiting_restart).contains("28"));

        let mut deploy_after_download = view(Phase::Installing, true);
        deploy_after_download.downloaded = true;
        deploy_after_download.progress = Some(InstallProgress {
            stage: InstallStage::Pending,
            percent: 0,
        });
        assert_eq!(progress_bar(&deploy_after_download).unwrap().0, 1.0);
    }

    #[test]
    fn description_height_scales_tightly_with_line_count() {
        assert_eq!(estimate_desc_height(400.0, 0.0), 0.0);
        assert_eq!(estimate_desc_height(400.0, 180.0), 18.0);
        assert_eq!(estimate_desc_height(400.0, 500.0), 36.0);
        assert_eq!(estimate_desc_height(400.0, 2000.0), 72.0);
        assert!(format_last_checked(20261207).contains("2026-12-07"));
    }

    #[test]
    fn mandatory_update_hides_later_and_in_progress_cancel_actions() {
        let mut available = view(Phase::Available, true);
        available.mandatory = true;
        let home_actions = actions(&available, true);
        assert!(home_actions.iter().any(|(_, action, _)| *action == Act::UpdateNow));
        assert!(!home_actions.iter().any(|(_, action, _)| *action == Act::DismissUpdate));

        for phase in [Phase::Downloading, Phase::AwaitingPreparation, Phase::Preparing] {
            let mut active = view(phase, true);
            active.mandatory = true;
            assert!(!actions(&active, false)
                .iter()
                .any(|(_, action, _)| *action == Act::CancelUpdate));
        }
    }
}
