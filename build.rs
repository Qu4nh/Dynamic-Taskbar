use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

include!("src/app_icon_art.rs");

fn main() {
    println!("cargo:rerun-if-changed=src/app_icon_art.rs");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    let version = env::var("CARGO_PKG_VERSION").expect("Cargo package version is required");
    let windows_version = format!("{version}.0");
    let resource_version = windows_version.replace('.', ",");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("Cargo output directory is required"));
    let ico_path = out_dir.join("dynamic-taskbar.ico");
    let ico_bytes = encode_ico_bytes(&[16, 24, 32, 48, 64, 128]);
    let needs_write = fs::read(&ico_path).map_or(true, |cur| cur != ico_bytes);
    if needs_write {
        let _ = fs::write(&ico_path, ico_bytes);
    }

    let Some(rc_exe) = find_rc_exe() else {
        return;
    };
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("app.res");
    let escaped_ico = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_text = format!(
        r#"1 ICON "{escaped_ico}"

1 VERSIONINFO
FILEVERSION {resource_version}
PRODUCTVERSION {resource_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "Dynamic Taskbar"
            VALUE "FileVersion", "{windows_version}"
            VALUE "InternalName", "dynamic-taskbar"
            VALUE "OriginalFilename", "dynamic-taskbar.exe"
            VALUE "ProductName", "Dynamic Taskbar"
            VALUE "ProductVersion", "{windows_version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );
    if fs::write(&rc_path, rc_text).is_err() {
        return;
    }

    let ok = Command::new(rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status()
        .is_ok_and(|s| s.success());
    if ok && res_path.is_file() {
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let Ok(entries) = fs::read_dir(kits_bin) else {
        return None;
    };
    let mut versions: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions.into_iter().next()
}
