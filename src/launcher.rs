use serde::{Deserialize, Serialize};
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherItem {
    pub id: String,
    pub name: String,
    pub target: String,
    pub icon_kind: String, // folder, terminal, browser, settings, calc, note, app, link
}

pub fn is_builtin_launcher(item: &LauncherItem) -> bool {
    matches!(item.id.as_str(),
        "preset_explorer" | "preset_terminal" | "preset_settings" | "preset_notepad"
        | "preset_calc" | "preset_desktop" | "preset_downloads")
}

pub fn make_launcher_item(name: String, target: String, icon_kind: String) -> LauncherItem {
    let clean_name = if name.trim().is_empty() {
        infer_name(&target)
    } else {
        name.trim().to_string()
    };
    let clean_kind = if icon_kind.trim().is_empty() {
        infer_icon_kind(&target)
    } else {
        icon_kind.trim().to_string()
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    LauncherItem {
        id: format!("app_{nanos:x}"),
        name: clean_name,
        target: target.trim().to_string(),
        icon_kind: clean_kind,
    }
}

pub fn infer_name(target: &str) -> String {
    let trimmed = target.trim().trim_matches('"');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap_or("Link")
            .to_string();
    }
    std::path::Path::new(trimmed)
        .file_stem()
        .or_else(|| std::path::Path::new(trimmed).file_name())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Shortcut")
        .to_string()
}

pub fn infer_icon_kind(target: &str) -> String {
    let low = target.trim().to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") {
        "link".to_string()
    } else if low.starts_with("ms-settings:") {
        "settings".to_string()
    } else if low.contains("wt.exe") || low.contains("powershell") || low.contains("cmd.exe") {
        "terminal".to_string()
    } else if std::path::Path::new(target.trim()).is_dir() {
        "folder".to_string()
    } else {
        "app".to_string()
    }
}

pub fn launch_target(target: &str) -> bool {
    let trimmed = target.trim().trim_matches('"');
    if trimmed.is_empty() {
        return false;
    }

    if shell_open(trimmed) {
        return true;
    }

    // Fallback when Windows Terminal (wt.exe) is not installed
    if trimmed.eq_ignore_ascii_case("wt.exe") {
        return shell_open("powershell.exe");
    }
    if trimmed.eq_ignore_ascii_case("shell:AppsFolder\\Microsoft.Todos_8wekyb3d8bbwe!App") {
        return shell_open("ms-to-do:");
    }
    if trimmed.eq_ignore_ascii_case("shell:AppsFolder\\Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows") {
        return shell_open("shell:AppsFolder\\Microsoft.Office.OUTLOOK.EXE.15") || shell_open("mailto:");
    }

    false
}

fn shell_open(target: &str) -> bool {
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let res = ShellExecuteW(
            Some(HWND::default()),
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        (res.0 as usize) > 32
    }
}
