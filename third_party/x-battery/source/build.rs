//! Link the Windows import libraries and application icon, and set the app version.

use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let vendor = root.join("vendor/mingw-import-libs");
    assert!(vendor.is_dir(), "Missing vendor/mingw-import-libs");
    println!("cargo:rustc-link-search=native={}", vendor.display());

    // Compile the current manifest and icon instead of linking upstream's stale app.o.
    let res = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("app.res");
    let status = std::process::Command::new("rc.exe").current_dir(root.join("assets"))
        .arg("/nologo").arg("/fo").arg(&res).arg("app.rc").status().expect("Windows SDK rc.exe");
    assert!(status.success(), "resource compilation failed");
    println!("cargo:rustc-link-arg={}", res.display());

    let version = std::env::var("ROG_BUILD_VERSION")
        .ok().filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_owned());
    println!("cargo:rustc-env=ROG_APP_VERSION={}", version.trim());
    println!("cargo:rerun-if-env-changed=ROG_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=R_BATTERY_FEEDBACK_URL");
    for path in ["build.rs", "Cargo.toml", "vendor/mingw-import-libs", "assets/app.o", "assets/app.rc", "assets/app.manifest", "assets/tray.ico"] {
        println!("cargo:rerun-if-changed={path}");
    }
}
