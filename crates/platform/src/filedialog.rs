//! Common file dialogs (`IFileOpenDialog` / `IFileSaveDialog`) for config import / export and
//! picking a folder to show on the desktop.

use crate::bindings::*;
use crate::wide::to_wide;
use std::path::PathBuf;
use windows_core::{Interface, PCWSTR, Result};

// ShObjIdl_core.h; not in the generated bindings.
const FOS_PICKFOLDERS: FILEOPENDIALOGOPTIONS = 0x20;

fn result_path(dialog: &IFileDialog) -> Result<PathBuf> {
    // SAFETY: COM calls on a live dialog after a successful Show.
    unsafe {
        let item = dialog.GetResult()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(p.0.cast());
        Ok(PathBuf::from(s))
    }
}

/// "Save as" for a JSON file. `None` when the user cancelled.
pub fn save_json(
    owner: Option<HWND>,
    title: &str,
    suggested_name: &str,
) -> Result<Option<PathBuf>> {
    save_with_extension(owner, title, suggested_name, pecofence_core::i18n::text("JSON 文件 (*.json)"), "json")
}

pub fn save_cbx(owner: Option<HWND>) -> Result<Option<PathBuf>> {
    save_with_extension(owner, "导出剪贴板备份", "ClearDesk-clipboard.cbx", "剪贴板备份 (*.cbx)", "cbx")
}

fn save_with_extension(owner: Option<HWND>, title: &str, suggested_name: &str, filter: &str, extension: &str) -> Result<Option<PathBuf>> {
    let title_w = to_wide(title);
    let name_w = to_wide(suggested_name);
    let filter_name = to_wide(filter);
    let filter_spec = to_wide(&format!("*.{extension}"));
    let ext = to_wide(extension);
    // SAFETY: COM object created here; all strings outlive the calls.
    unsafe {
        let dialog: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL as u32)?;
        let base: IFileDialog = dialog.cast()?;
        base.SetOptions(FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_OVERWRITEPROMPT)
            .ok()?;
        let spec = COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter_spec.as_ptr()),
        };
        base.SetFileTypes(1, &spec).ok()?;
        base.SetDefaultExtension(PCWSTR(ext.as_ptr())).ok()?;
        base.SetTitle(PCWSTR(title_w.as_ptr())).ok()?;
        base.SetFileName(PCWSTR(name_w.as_ptr())).ok()?;
        let hr = base.Show(owner);
        if hr.is_err() {
            // ERROR_CANCELLED and friends: not an error for the caller.
            return Ok(None);
        }
        result_path(&base).map(Some)
    }
}

/// "Open" for a JSON file. `None` when the user cancelled.
pub fn open_json(owner: Option<HWND>, title: &str) -> Result<Option<PathBuf>> {
    open_filtered(owner, title, pecofence_core::i18n::text("JSON 文件 (*.json)"), "*.json")
}

pub fn open_cbx(owner: Option<HWND>) -> Result<Option<PathBuf>> {
    open_filtered(owner, "导入剪贴板备份", "剪贴板备份 (*.cbx)", "*.cbx")
}

fn open_filtered(owner: Option<HWND>, title: &str, filter: &str, pattern: &str) -> Result<Option<PathBuf>> {
    let title_w = to_wide(title);
    let filter_name = to_wide(filter);
    let filter_spec = to_wide(pattern);
    // SAFETY: COM object created here; all strings outlive the calls.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL as u32)?;
        let base: IFileDialog = dialog.cast()?;
        base.SetOptions(FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST)
            .ok()?;
        let spec = COMDLG_FILTERSPEC {
            pszName: PCWSTR(filter_name.as_ptr()),
            pszSpec: PCWSTR(filter_spec.as_ptr()),
        };
        base.SetFileTypes(1, &spec).ok()?;
        base.SetTitle(PCWSTR(title_w.as_ptr())).ok()?;
        let hr = base.Show(owner);
        if hr.is_err() {
            return Ok(None);
        }
        result_path(&base).map(Some)
    }
}

/// Modern Explorer picker with multi-selection. Cancellation leaves the caller's list intact.
pub fn open_files(owner: Option<HWND>, title: &str) -> Result<Option<Vec<PathBuf>>> {
    const FOS_ALLOWMULTISELECT: FILEOPENDIALOGOPTIONS = 0x200;
    let title_w = to_wide(title);
    let name_w = to_wide("所有文件");
    let pattern_w = to_wide("*.*");
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL as u32)?;
        let base: IFileDialog = dialog.cast()?;
        base.SetOptions(
            FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST | FOS_ALLOWMULTISELECT,
        )
        .ok()?;
        base.SetTitle(PCWSTR(title_w.as_ptr())).ok()?;
        base.SetFileTypes(
            1,
            &COMDLG_FILTERSPEC {
                pszName: PCWSTR(name_w.as_ptr()),
                pszSpec: PCWSTR(pattern_w.as_ptr()),
            },
        )
        .ok()?;
        let hr = base.Show(owner);
        if hr.0 == 0x800704C7u32 as i32 {
            return Ok(None);
        }
        hr.ok()?;
        let items = dialog.GetResults()?;
        let mut paths = Vec::new();
        for i in 0..items.GetCount()? {
            let p = items.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let value = p.to_string();
            CoTaskMemFree(p.0.cast());
            paths.push(PathBuf::from(value?));
        }
        Ok(Some(paths))
    }
}

/// "Select folder" picker. `None` when the user cancelled.
pub fn pick_folder(owner: Option<HWND>, title: &str) -> Result<Option<PathBuf>> {
    let title_w = to_wide(title);
    // SAFETY: COM object created here; all strings outlive the calls.
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL as u32)?;
        let base: IFileDialog = dialog.cast()?;
        base.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .ok()?;
        base.SetTitle(PCWSTR(title_w.as_ptr())).ok()?;
        let hr = base.Show(owner);
        if hr.is_err() {
            return Ok(None);
        }
        result_path(&base).map(Some)
    }
}
