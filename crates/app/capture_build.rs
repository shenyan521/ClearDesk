// Used by build.rs of the main executable only.
use std::{env, path::{Path, PathBuf}, process::Command};

pub fn link(manifest: &Path, out: &Path) {
    let source = manifest.join("native-capture");
    let third_party = manifest.join("../../third_party");
    println!("cargo:rerun-if-changed=capture_build.rs");
    println!("cargo:rerun-if-changed={}", source.display());
    println!("cargo:rerun-if-changed={}", third_party.display());
    println!("cargo:rerun-if-changed={}", third_party.join("snowair/Native/Src/App.cpp").display());
    println!("cargo:rerun-if-changed={}", third_party.join("ling/src/D2D.cpp").display());
    println!("cargo:rerun-if-env-changed=CLEARDESK_CMAKE");
    assert!(env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64"),
        "ClearDesk native capture requires x64 MSVC");
    let cmake = locate_cmake();
    // The C++ runtime and build configuration are identical for Rust debug and release.
    let build = out.ancestors().nth(4).unwrap().join("snowair-native");
    std::fs::create_dir_all(&build).expect("create native capture build directory");
    // Keep tool discovery and generated files relative to the build tree. CMake's MSVC
    // linker discovery can fail when it inherits a non-ASCII source working directory.
    run(Command::new(&cmake).current_dir(&build).arg("-S").arg(&source).arg("-B").arg(&build)
        .args(["-G", "Visual Studio 17 2022", "-A", "x64"]), "configure native capture");
    run(Command::new(&cmake).current_dir(&build).arg("--build").arg(&build)
        .args(["--config", "Release", "--target", "cleardesk_capture", "--parallel", "6"]),
        "build native capture");
    let lib = build.join("lib/Release");
    println!("cargo:rustc-link-search=native={}", lib.display());
    for name in ["cleardesk_capture", "libwebp", "libsharpyuv", "ZXing"] {
        println!("cargo:rustc-link-lib=static={name}");
    }
    for name in ["dwmapi", "shcore", "uxtheme", "windowsapp", "comctl32", "comdlg32", "windowscodecs",
        "imm32", "version", "mf", "mfreadwrite", "mfplat", "mfuuid", "ntdll", "uiautomationcore",
        "oleacc", "oleaut32", "winmm", "winhttp", "shlwapi", "d2d1", "d3d11", "dxgi", "dwrite",
        "CoreMessaging", "dcomp", "runtimeobject", "propsys", "crypt32", "msimg32", "advapi32", "uuid"] {
        println!("cargo:rustc-link-lib={name}");
    }
    println!("cargo:rustc-link-arg-bins={}", build.join("capture.res").display());
}

fn run(command: &mut Command, operation: &str) {
    let status = command.status().unwrap_or_else(|e| panic!("{operation}: {e}"));
    assert!(status.success(), "{operation} failed: {status}");
}

fn locate_cmake() -> PathBuf {
    if let Some(path) = env::var_os("CLEARDESK_CMAKE") { return path.into(); }
    if Command::new("cmake.exe").arg("--version").output().is_ok_and(|r| r.status.success()) {
        return "cmake.exe".into();
    }
    let program_files = env::var_os("ProgramFiles(x86)").unwrap_or_else(|| "C:/Program Files (x86)".into());
    let vswhere = PathBuf::from(program_files).join("Microsoft Visual Studio/Installer/vswhere.exe");
    if let Ok(output) = Command::new(vswhere).args(["-products", "*", "-version", "[17.0,18.0)", "-utf8", "-find",
        "Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe"]).output() {
        if let Some(path) = String::from_utf8_lossy(&output.stdout).lines().next() {
            return path.trim().into();
        }
    }
    panic!("CMake 3.24+ required; add cmake.exe to PATH or set CLEARDESK_CMAKE");
}
