// Embeds the application icon and a VERSIONINFO resource into the executable.
//
// No build-time crate dependencies: a small `.rc` is written to `OUT_DIR`, compiled with the
// Windows SDK's `rc.exe` and handed to the linker. If `rc.exe` cannot be found the build still
// succeeds, without an icon (a `cargo:warning` says so). `CLEARDESK_RC` overrides the path.
//
// Used by `crates/app` and `crates/cli`.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "capture_build.rs"]
mod capture_build;

fn main() {
    println!("cargo:rerun-if-changed=../../VERSION");
    println!("cargo:rustc-env=CLEARDESK_VERSION={}", include_str!("../../VERSION").trim());
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    // Shared icon; the path is the same relative to either crate directory.
    let ico = manifest_dir
        .join("..")
        .join("app")
        .join("assets")
        .join("geyu.ico");
    let ico = ico.canonicalize().unwrap_or(ico);

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../app/build.rs");
    println!("cargo:rerun-if-changed={}", ico.display());
    println!("cargo:rerun-if-env-changed=CLEARDESK_RC");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_PKG_NAME").as_deref() == Ok("pecofence") {
        capture_build::link(&manifest_dir, &out_dir);
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        // Keep every windres input in the ASCII target directory: the repository may have
        // Chinese characters in its absolute path, which GNU binutils cannot reliably open.
        let local_ico = out_dir.join("cleardesk.ico");
        std::fs::copy(&ico, &local_ico).expect("copy icon for windres");
        let rc_path = out_dir.join("cleardesk.rc");
        std::fs::write(&rc_path, rc_source(&local_ico)).expect("write GNU resources");
        let object = out_dir.join("cleardesk-res.o");
        let windres = env::var_os("CLEARDESK_WINDRES").unwrap_or_else(|| "windres.exe".into());
        let status = Command::new(windres)
            .args(["--codepage=65001", "-O", "coff", "-i"])
            .arg(&rc_path)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run windres (GNU Windows toolchain)");
        assert!(status.success(), "windres failed");
        println!("cargo:rustc-link-arg-bins={}", object.display());
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    link_options(&out_dir);
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe not found (Windows SDK); building without an embedded icon");
        return;
    };

    let rc_path = out_dir.join("pecofence.rc");
    std::fs::write(&rc_path, rc_source(&ico)).expect("write .rc");
    let res_path = out_dir.join("pecofence.res");
    // /nologo, /fo output; no /i needed because the script includes no headers.
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
        }
        Ok(s) => println!(
            "cargo:warning={} failed ({s}); building without an embedded icon",
            rc.display()
        ),
        Err(e) => println!(
            "cargo:warning=could not run {}: {e}; building without an embedded icon",
            rc.display()
        ),
    }
}

/// The app runs on the segment heap, which packaged (Store) apps get by default. The manifest
/// holds nothing else, so DPI awareness, common controls and OS compatibility are unchanged.
fn link_options(out_dir: &Path) {
    let package = env::var("CARGO_PKG_NAME").unwrap_or_default();
    let delayed: &[&str] = match package.as_str() {
        // Delay-load feature DLLs that are only touched on demand (screen recording, UIA
        // capture picking, file dialogs, Performance/Battery widgets, HTTP) so idle startup
        // stays small and avoids pulling in Media Foundation / PDH / HID / Bluetooth stacks.
        "pecofence" => &[
            "dbghelp.dll",
            "mfplat.dll",
            "mfreadwrite.dll",
            "oleacc.dll",
            "comdlg32.dll",
            "winhttp.dll",
            "pdh.dll",
            "hid.dll",
            "setupapi.dll",
        ],
        _ => &[],
    };
    for dll in delayed {
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}");
    }
    if !delayed.is_empty() {
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    if package == "pecofence" {
        let manifest = out_dir.join("pecofence.manifest");
        std::fs::write(&manifest, SEGMENT_HEAP_MANIFEST).expect("write manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}

const SEGMENT_HEAP_MANIFEST: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />
    </application>
  </compatibility>
  <asmv3:application>
    <asmv3:windowsSettings xmlns="http://schemas.microsoft.com/SMI/2020/WindowsSettings">
      <heapType>SegmentHeap</heapType>
    </asmv3:windowsSettings>
  </asmv3:application>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
</assembly>
"#;

/// The resource script: icon 1 plus a VERSIONINFO block derived from the Cargo manifest.
fn rc_source(ico: &Path) -> String {
    let ver = |k: &str| env::var(format!("CARGO_PKG_VERSION_{k}")).unwrap_or_else(|_| "0".into());
    let (major, minor, patch) = (ver("MAJOR"), ver("MINOR"), ver("PATCH"));
    let version = include_str!("../../VERSION").trim();
    let name = env::var("CARGO_PKG_NAME")
        .unwrap_or_default()
        .replace("pecofence", "cleardesk");
    let description = format!("格屿桌面 - Windows 桌面整理工具 ({name})");
    // rc string literals: backslashes must be doubled.
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\"\"");
    let ico = esc(ico.display().to_string().trim_start_matches(r"\\?\"));
    format!(
        r#"#pragma code_page(65001)
1 ICON "{ico}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004L
FILETYPE 0x1L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "ClearDesk contributors; based on Dayuan Jiang's PecoFence"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{name}"
      VALUE "LegalCopyright", "Copyright (c) Dayuan Jiang. Licensed under the Apache License 2.0."
      VALUE "OriginalFilename", "{name}.exe"
      VALUE "ProductName", "格屿桌面"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        description = esc(&description),
        name = esc(&name),
        version = esc(&version),
    )
}

/// `CLEARDESK_RC`, else the newest `rc.exe` under the Windows 10/11 SDK, else `rc.exe` on PATH.
fn find_rc() -> Option<PathBuf> {
    if let Some(p) = env::var("CLEARDESK_RC").ok().filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    let kits = env::var("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"C:\Program Files (x86)"))
        .join(r"Windows Kits\10\bin");
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(&kits) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with("10.") {
                continue;
            }
            let key: Vec<u32> = name.split('.').map(|p| p.parse().unwrap_or(0)).collect();
            let candidate = entry.path().join("x64").join("rc.exe");
            if candidate.is_file() && best.as_ref().is_none_or(|(k, _)| key > *k) {
                best = Some((key, candidate));
            }
        }
    }
    if let Some((_, path)) = best {
        return Some(path);
    }
    // Fall back to PATH (e.g. inside a Developer Command Prompt).
    Command::new("rc.exe")
        .arg("/?")
        .output()
        .is_ok()
        .then(|| PathBuf::from("rc.exe"))
}
