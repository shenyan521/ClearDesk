use std::sync::Once;
use windows::core::{HSTRING, Interface};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager, ToastNotifier};

pub const UPDATE_ACTION_URI: &str = "xbattery-action://update-now";
pub const DISMISS_ACTION_URI: &str = "xbattery-action://dismiss-update";
pub const FEEDBACK_ACTION_PREFIX: &str = "xbattery-action://feedback/";
/// 绿色便携版在 Windows 通知中心注册的独立 AppUserModelID（仅写入 HKCU，免管理员权限）。
pub const PORTABLE_AUMID: &str = "Sonder.XBattery.Portable";

const PORTABLE_ICON_PNG: &[u8] = include_bytes!("../msix/Assets/Square150x150Logo.png");
static PORTABLE_INIT: Once = Once::new();

pub fn feedback_action_uri(number: u64) -> String {
    format!("{FEEDBACK_ACTION_PREFIX}{number}")
}

/// 微软商店版与绿色便携版均支持 Windows 原生系统 Toast 通知。
pub fn supported() -> bool {
    true
}

fn reg_set_sz(subkey: &str, name: Option<&str>, value: &str) -> bool {
    use crate::win32::{RegCloseKey, RegCreateKeyExW, RegSetValueExW};
    const HKCU: usize = 0xFFFF_FFFF_8000_0001;
    const KEY_SET_VALUE: u32 = 0x0002;
    const REG_SZ: u32 = 1;

    let sub = crate::win32::to_wide(subkey);
    let mut hk: usize = 0;
    let mut disp: u32 = 0;
    unsafe {
        if RegCreateKeyExW(
            HKCU,
            sub.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null_mut(),
            &mut hk,
            &mut disp,
        ) != 0
        {
            return false;
        }
        let val = crate::win32::to_wide(value);
        let name_wide = name.map(crate::win32::to_wide);
        let name_ptr = name_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr());
        let rc = RegSetValueExW(
            hk,
            name_ptr,
            0,
            REG_SZ,
            val.as_ptr().cast::<u8>(),
            (val.len() * std::mem::size_of::<u16>()) as u32,
        );
        RegCloseKey(hk);
        rc == 0
    }
}

fn ensure_portable_icon_file() -> Option<String> {
    let path = crate::paths::cache_dir().join("toast-icon.png");
    let up_to_date = std::fs::metadata(&path)
        .is_ok_and(|meta| meta.len() == PORTABLE_ICON_PNG.len() as u64);
    if !up_to_date {
        let _ = crate::paths::write_atomic(&path, PORTABLE_ICON_PNG);
    }
    path.exists().then(|| path.to_string_lossy().into_owned())
}

/// 为绿色便携版初始化当前进程 AUMID，并在 HKCU 注册通知显示身份与 `xbattery-action://` 协议。
/// 商店打包版由 MSIX 清单接管，此函数自动空操作。
pub fn init_portable_identity() {
    if crate::autostart::is_packaged() || cfg!(test) {
        return;
    }
    PORTABLE_INIT.call_once(|| {
        let aumid_wide = crate::win32::to_wide(PORTABLE_AUMID);
        unsafe {
            let _ = windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(
                windows::core::PCWSTR(aumid_wide.as_ptr()),
            );
        }
        let aumid_key = format!(r"Software\Classes\AppUserModelId\{PORTABLE_AUMID}");
        let _ = reg_set_sz(&aumid_key, Some("DisplayName"), "X-Battery");
        let _ = reg_set_sz(&aumid_key, Some("IconBackgroundColor"), "0");
        if let Some(icon_path) = ensure_portable_icon_file() {
            let _ = reg_set_sz(&aumid_key, Some("IconUri"), &icon_path);
        }
        if let Ok(exe) = std::env::current_exe() {
            let exe_str = exe.to_string_lossy();
            let cmd = format!("\"{exe_str}\" \"%1\"");
            let _ = reg_set_sz(
                r"Software\Classes\xbattery-action",
                None,
                "URL:X-Battery Action Protocol",
            );
            let _ = reg_set_sz(r"Software\Classes\xbattery-action", Some("URL Protocol"), "");
            let _ = reg_set_sz(
                r"Software\Classes\xbattery-action\shell\open\command",
                None,
                &cmd,
            );
        }
    });
}

fn create_notifier() -> windows::core::Result<ToastNotifier> {
    if crate::autostart::is_packaged() {
        ToastNotificationManager::CreateToastNotifier()
    } else {
        init_portable_identity();
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(PORTABLE_AUMID))
    }
}

fn escape_xml(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '"' => output.push_str("&quot;"),
            '\'' => output.push_str("&apos;"),
            _ => output.push(character),
        }
    }
    output
}

fn toast_xml(device_name: &str, level: u8, threshold: u8) -> String {
    let name = escape_xml(device_name);
    if crate::i18n::english() {
        format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>Low battery</text><text>{name} is at {level}%, below the {threshold}% threshold. Please charge it soon.</text></binding></visual><audio silent=\"false\"/></toast>"
        )
    } else {
        format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>低电量提醒</text><text>{name} 电量仅剩 {level}%，已低于 {threshold}%，请及时充电。</text></binding></visual><audio silent=\"false\"/></toast>"
        )
    }
}

fn full_toast_xml(device_name: &str) -> String {
    let name = escape_xml(device_name);
    if crate::i18n::english() {
        format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>Battery full</text><text>{name} is fully charged (100%). You can unplug it now.</text></binding></visual><audio silent=\"false\"/></toast>"
        )
    } else {
        format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>充满电提醒</text><text>{name} 已充满（100%），可以拔掉充电线了。</text></binding></visual><audio silent=\"false\"/></toast>"
        )
    }
}

fn update_toast_xml(version: Option<&str>, packaged: bool) -> String {
    let ver_suffix_en = version
        .map(|v| format!(" (v{})", escape_xml(v.trim_start_matches(['v', 'V']))))
        .unwrap_or_default();
    let ver_suffix_zh = version
        .map(|v| format!("（v{}）", escape_xml(v.trim_start_matches(['v', 'V']))))
        .unwrap_or_default();
    if crate::i18n::english() {
        let body = if packaged {
            "A new version of X-Battery is available in Microsoft Store. Update quietly in the background.".to_string()
        } else {
            format!("A new version of X-Battery{ver_suffix_en} is available. Download and restart directly in the app.")
        };
        format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>Update available</text><text>{body}</text></binding></visual><actions><action content=\"Update now\" arguments=\"xbattery-action://update-now\" activationType=\"protocol\"/><action content=\"Later\" arguments=\"xbattery-action://dismiss-update\" activationType=\"protocol\"/></actions><audio silent=\"true\"/></toast>"
        )
    } else {
        let body = if packaged {
            "X-Battery 在微软商店有可用更新，可直接在后台静默更新。".to_string()
        } else {
            format!("X-Battery 发布了新版本{ver_suffix_zh}，可直接在应用内一键下载并更新。")
        };
        format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>发现新版本</text><text>{body}</text></binding></visual><actions><action content=\"立即更新\" arguments=\"xbattery-action://update-now\" activationType=\"protocol\"/><action content=\"稍后\" arguments=\"xbattery-action://dismiss-update\" activationType=\"protocol\"/></actions><audio silent=\"true\"/></toast>"
        )
    }
}

fn mandatory_update_toast_xml() -> &'static str {
    if crate::i18n::english() {
        "<toast><visual><binding template=\"ToastGeneric\"><text>Important update available</text><text>An important fix for X-Battery is ready in Microsoft Store. Update now to stay protected.</text></binding></visual><actions><action content=\"Update now\" arguments=\"xbattery-action://update-now\" activationType=\"protocol\"/></actions><audio silent=\"false\"/></toast>"
    } else {
        "<toast><visual><binding template=\"ToastGeneric\"><text>发现重要修复更新</text><text>X-Battery 在微软商店发布了重要修复更新，建议立即更新。</text></binding></visual><actions><action content=\"立即更新\" arguments=\"xbattery-action://update-now\" activationType=\"protocol\"/></actions><audio silent=\"false\"/></toast>"
    }
}

fn feedback_reply_toast_xml(number: u64, device_name: &str) -> String {
    let name = escape_xml(device_name);
    let uri = feedback_action_uri(number);
    if crate::i18n::english() {
        format!(
            "<toast launch=\"{uri}\" activationType=\"protocol\"><visual><binding template=\"ToastGeneric\"><text>New reply to your feedback</text><text>The developer replied to your feedback for {name} (#{number}).</text></binding></visual><actions><action content=\"View reply\" arguments=\"{uri}\" activationType=\"protocol\"/></actions><audio silent=\"false\"/></toast>"
        )
    } else {
        format!(
            "<toast launch=\"{uri}\" activationType=\"protocol\"><visual><binding template=\"ToastGeneric\"><text>反馈收到开发者回复</text><text>你提交的「{name}」(#{number}) 收到了新回复，点击查看详情。</text></binding></visual><actions><action content=\"查看回复\" arguments=\"{uri}\" activationType=\"protocol\"/></actions><audio silent=\"false\"/></toast>"
        )
    }
}

fn notification(device_key: &str, device_name: &str, level: u8, threshold: u8) -> windows::core::Result<ToastNotification> {
    let document: XmlDocument = unsafe {
        windows::Win32::System::WinRT::RoActivateInstance(&HSTRING::from("Windows.Data.Xml.Dom.XmlDocument"))
    }?.cast()?;
    document.LoadXml(&HSTRING::from(toast_xml(device_name, level, threshold)))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    let tag: String = device_key.chars().take(16).collect();
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from("battery-low"))?;
    Ok(toast)
}

fn full_notification(device_key: &str, device_name: &str) -> windows::core::Result<ToastNotification> {
    let document: XmlDocument = unsafe {
        windows::Win32::System::WinRT::RoActivateInstance(&HSTRING::from("Windows.Data.Xml.Dom.XmlDocument"))
    }?.cast()?;
    document.LoadXml(&HSTRING::from(full_toast_xml(device_name)))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    let tag: String = device_key.chars().take(16).collect();
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from("battery-full"))?;
    Ok(toast)
}

fn update_notification(mandatory: bool, version: Option<&str>) -> windows::core::Result<ToastNotification> {
    let document: XmlDocument = unsafe {
        windows::Win32::System::WinRT::RoActivateInstance(&HSTRING::from("Windows.Data.Xml.Dom.XmlDocument"))
    }?.cast()?;
    let xml = if mandatory {
        mandatory_update_toast_xml().to_string()
    } else {
        update_toast_xml(version, crate::autostart::is_packaged())
    };
    document.LoadXml(&HSTRING::from(xml))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    toast.SetTag(&HSTRING::from("store-update"))?;
    toast.SetGroup(&HSTRING::from("app-update"))?;
    Ok(toast)
}

fn feedback_reply_notification(number: u64, device_name: &str) -> windows::core::Result<ToastNotification> {
    let document: XmlDocument = unsafe {
        windows::Win32::System::WinRT::RoActivateInstance(&HSTRING::from("Windows.Data.Xml.Dom.XmlDocument"))
    }?.cast()?;
    document.LoadXml(&HSTRING::from(feedback_reply_toast_xml(number, device_name)))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    let tag: String = format!("fb-{number}").chars().take(16).collect();
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetGroup(&HSTRING::from("feedback-reply"))?;
    Ok(toast)
}

pub fn show_low_battery(device_key: &str, device_name: &str, level: u8, threshold: u8) -> Result<(), String> {
    if crate::mock::enabled() {
        return Ok(());
    }
    let _apartment = crate::winrt::Apartment::open()?;
    let result = (|| -> windows::core::Result<()> {
        let toast = notification(device_key, device_name, level, threshold)?;
        create_notifier()?.Show(&toast)
    })();
    result.map_err(|error| format!("显示系统通知失败：0x{:08X}", error.code().0 as u32))
}

pub fn show_full_battery(device_key: &str, device_name: &str) -> Result<(), String> {
    if crate::mock::enabled() {
        return Ok(());
    }
    let _apartment = crate::winrt::Apartment::open()?;
    let result = (|| -> windows::core::Result<()> {
        let toast = full_notification(device_key, device_name)?;
        create_notifier()?.Show(&toast)
    })();
    result.map_err(|error| format!("显示系统通知失败：0x{:08X}", error.code().0 as u32))
}

/// 检测到有新版本时发送系统 Toast 通知（静音不打扰，点击按钮可立即更新或稍后提醒）。
pub fn show_update_available(version: Option<&str>) -> Result<(), String> {
    if crate::mock::enabled() {
        return Ok(());
    }
    let _apartment = crate::winrt::Apartment::open()?;
    let result = (|| -> windows::core::Result<()> {
        let toast = update_notification(false, version)?;
        create_notifier()?.Show(&toast)
    })();
    result.map_err(|error| format!("显示系统通知失败：0x{:08X}", error.code().0 as u32))
}

/// 检测到微软商店重要强制更新且当前无法静默安装时发送系统 Toast 通知。
pub fn show_mandatory_update_available() -> Result<(), String> {
    if crate::mock::enabled() {
        return Ok(());
    }
    let _apartment = crate::winrt::Apartment::open()?;
    let result = (|| -> windows::core::Result<()> {
        let toast = update_notification(true, None)?;
        create_notifier()?.Show(&toast)
    })();
    result.map_err(|error| format!("显示系统通知失败：0x{:08X}", error.code().0 as u32))
}

/// 检测到用户提交的反馈收到开发者新回复时发送系统 Toast 通知，点击可直达对应反馈详情页。
pub fn show_feedback_reply(number: u64, device_name: &str) -> Result<(), String> {
    if crate::mock::enabled() {
        return Ok(());
    }
    let _apartment = crate::winrt::Apartment::open()?;
    let result = (|| -> windows::core::Result<()> {
        let toast = feedback_reply_notification(number, device_name)?;
        create_notifier()?.Show(&toast)
    })();
    result.map_err(|error| format!("显示系统通知失败：0x{:08X}", error.code().0 as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_document_escapes_device_names_and_retains_notification_identity() {
        std::thread::spawn(|| {
            let _apartment = crate::winrt::Apartment::open().unwrap();
            let toast = notification("0123456789abcdefghijkl", "A<&\"'测试", 9, 20).unwrap();
            assert_eq!(toast.Tag().unwrap().to_string_lossy(), "0123456789abcdef");
            assert_eq!(toast.Group().unwrap().to_string_lossy(), "battery-low");
            let xml = toast.Content().unwrap().GetXml().unwrap().to_string_lossy();
            assert!(xml.contains("&lt;"));
            assert!(xml.contains("&amp;"));
            assert!(xml.contains("9"));
            assert!(xml.contains("20"));
        }).join().unwrap();
    }

    #[test]
    fn document_failure_releases_the_apartment_before_the_next_notification() {
        std::thread::spawn(|| {
            {
                let _apartment = crate::winrt::Apartment::open().unwrap();
                assert!(notification("key", "invalid\u{0}name", 9, 20).is_err());
            }
            let _apartment = crate::winrt::Apartment::open().unwrap();
            assert!(notification("key", "valid", 9, 20).is_ok());
            let full = full_notification("0123456789abcdefghijkl", "A<&\"'测试").unwrap();
            assert_eq!(full.Tag().unwrap().to_string_lossy(), "0123456789abcdef");
            assert_eq!(full.Group().unwrap().to_string_lossy(), "battery-full");
            let full_xml = full.Content().unwrap().GetXml().unwrap().to_string_lossy();
            assert!(full_xml.contains("&lt;"));
            assert!(full_xml.contains("100%"));
            let update = update_notification(false, Some("1.5.15")).unwrap();
            assert_eq!(update.Tag().unwrap().to_string_lossy(), "store-update");
            assert_eq!(update.Group().unwrap().to_string_lossy(), "app-update");
            let update_xml = update.Content().unwrap().GetXml().unwrap().to_string_lossy();
            assert!(update_xml.contains("X-Battery"));
            assert!(update_xml.contains("1.5.15"));
            assert!(update_xml.contains(UPDATE_ACTION_URI));
            assert!(update_xml.contains(DISMISS_ACTION_URI));
            let mandatory = update_notification(true, None).unwrap();
            let mandatory_xml = mandatory.Content().unwrap().GetXml().unwrap().to_string_lossy();
            assert!(mandatory_xml.contains("X-Battery"));
            assert!(mandatory_xml.contains(UPDATE_ACTION_URI));
            assert!(!mandatory_xml.contains(DISMISS_ACTION_URI));
            let fb = feedback_reply_notification(18, "DAREU <&> AE6").unwrap();
            assert_eq!(fb.Tag().unwrap().to_string_lossy(), "fb-18");
            assert_eq!(fb.Group().unwrap().to_string_lossy(), "feedback-reply");
            let fb_xml = fb.Content().unwrap().GetXml().unwrap().to_string_lossy();
            assert!(fb_xml.contains("&lt;&amp;&gt;"));
            assert!(fb_xml.contains("#18"));
            assert!(fb_xml.contains("xbattery-action://feedback/18"));
        }).join().unwrap();
    }
}
