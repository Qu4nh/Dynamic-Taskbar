use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{BOOL, PWSTR};

use crate::ai_quota::AiProvider;
use crate::discord::{self, DiscordScanCache, DiscordState, DiscordWindowObservation};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowsActivities {
    pub todo_open: bool,
    pub todo_hwnd: Option<isize>,
    pub email_open: bool,
    pub email_unread: Option<u32>,
    pub email_hwnd: Option<isize>,
    pub discord_open: bool,
    pub discord_running: bool,
    pub discord_unread: Option<u32>,
    pub discord_has_unread: bool,
    pub discord_in_call: bool,
    pub discord_hwnd: Option<isize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsActivity {
    Todo,
    Email,
    Discord,
}

impl WindowsActivity {
    pub const ALL: [Self; 3] = [Self::Todo, Self::Email, Self::Discord];

    pub fn title(self) -> &'static str {
        match self {
            Self::Todo => "To Do",
            Self::Email => "Email",
            Self::Discord => "Discord",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Todo => "\u{E762}",
            Self::Email => "\u{E715}",
            Self::Discord => "\u{E8F2}",
        }
    }

    pub fn icon_sources(self) -> &'static [&'static str] {
        match self {
            Self::Todo => &["shell:AppsFolder\\Microsoft.Todos_8wekyb3d8bbwe!App"],
            Self::Email => &[
                "shell:AppsFolder\\Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows",
                "shell:AppsFolder\\Microsoft.Office.OUTLOOK.EXE.15",
            ],
            Self::Discord => &[
                "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord.lnk",
                "%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord PTB.lnk",
            ],
        }
    }

    pub fn target(self) -> &'static str {
        match self {
            Self::Todo => "shell:AppsFolder\\Microsoft.Todos_8wekyb3d8bbwe!App",
            Self::Email => "shell:AppsFolder\\Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows",
            Self::Discord => "discord://",
        }
    }

    pub fn fallback_target(self) -> &'static str {
        match self {
            Self::Todo => "ms-to-do:",
            Self::Email => "mailto:",
            Self::Discord => "https://discord.com/app",
        }
    }

    pub fn open_hwnd(self, state: WindowsActivities) -> Option<isize> {
        match self {
            Self::Todo => state.todo_hwnd,
            Self::Email => state.email_hwnd,
            Self::Discord => state.discord_hwnd,
        }
    }

    pub fn active(self, state: WindowsActivities) -> bool {
        match self {
            Self::Todo => state.todo_open,
            Self::Email => state.email_unread.is_some_and(|n| n > 0),
            Self::Discord => state.discord_in_call || state.discord_unread.is_some_and(|n| n > 0),
        }
    }

    pub fn status(self, state: WindowsActivities) -> String {
        match self {
            Self::Todo => {
                if state.todo_open {
                    "Open now".into()
                } else {
                    "Tasks & lists".into()
                }
            }
            Self::Email => match state.email_unread {
                Some(n) if n > 0 => format!("{n} unread"),
                _ if state.email_open => "Inbox open".into(),
                _ => "Open inbox".into(),
            },
            Self::Discord => {
                if state.discord_in_call {
                    "In call".into()
                } else if let Some(n) = state.discord_unread.filter(|&n| n > 0) {
                    format!("{n} pings")
                } else if state.discord_has_unread {
                    "Unread".into()
                } else if state.discord_open {
                    "Open now".into()
                } else if state.discord_running {
                    "Online".into()
                } else {
                    "Open app".into()
                }
            }
        }
    }
}

fn process_exe_path(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    let result = unsafe {
        let result = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        result
    };
    result.is_ok().then(|| String::from_utf16_lossy(&name[..len as usize]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveDownload {
    pub file_name: String,
    pub bytes: u64,
    pub bytes_per_sec: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveCall {
    pub app_name: String,
    pub title: String,
    pub hwnd: isize,
    pub exe_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveRecording {
    pub app_name: String,
    pub hwnd: isize,
    pub exe_path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowsProcessKind {
    FileTransfer,
    Installer,
    WindowsUpdate,
    WindowsSecurity,
    DiskCleanup,
    OptimizeDrives,
    RemoteDesktop,
}

impl WindowsProcessKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::FileTransfer => "File Operation",
            Self::Installer => "Installer",
            Self::WindowsUpdate => "Windows Update",
            Self::WindowsSecurity => "Windows Security",
            Self::DiskCleanup => "Disk Cleanup",
            Self::OptimizeDrives => "Optimize Drives",
            Self::RemoteDesktop => "Remote Desktop",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::FileTransfer => "Files",
            Self::Installer => "Setup",
            Self::WindowsUpdate => "Update",
            Self::WindowsSecurity => "Scan",
            Self::DiskCleanup => "Clean",
            Self::OptimizeDrives => "Drives",
            Self::RemoteDesktop => "RDP",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::FileTransfer => "\u{E8C8}",
            Self::Installer => "\u{E896}",
            Self::WindowsUpdate => "\u{E895}",
            Self::WindowsSecurity => "\u{E83D}",
            Self::DiskCleanup => "\u{E74D}",
            Self::OptimizeDrives => "\u{EDA2}",
            Self::RemoteDesktop => "\u{E8AF}",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveWindowsProcess {
    pub kind: WindowsProcessKind,
    pub label: String,
    pub detail: String,
    pub progress_pct: Option<u8>,
    pub hwnd: isize,
    pub exe_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConnectedApps {
    pub download: Option<ActiveDownload>,
    pub call: Option<ActiveCall>,
    pub recording: Option<ActiveRecording>,
    pub win_process: Option<ActiveWindowsProcess>,
    pub discord: DiscordState,
    pub privacy: crate::hardware_hud::PrivacyState,
    pub ai_windows: Vec<(AiProvider, isize, Option<String>)>,
}

impl ConnectedApps {
    pub fn ai_window(&self, provider: AiProvider) -> Option<(isize, Option<&str>)> {
        self.ai_windows
            .iter()
            .find(|(p, _, _)| *p == provider)
            .map(|(_, hwnd, exe)| (*hwnd, exe.as_deref()))
    }

    pub fn set_ai_window(&mut self, provider: AiProvider, hwnd: isize, exe: Option<String>) {
        if self.ai_window(provider).is_none() {
            self.ai_windows.push((provider, hwnd, exe));
        }
    }
}

pub fn ai_provider_icon_sources(provider: AiProvider, apps: &ConnectedApps) -> Vec<String> {
    let mut sources = Vec::new();
    if let Some((_, Some(exe))) = apps.ai_window(provider) {
        sources.push(exe.to_string());
    }
    match provider {
        AiProvider::Codex => {
            sources.push("shell:AppsFolder\\OpenAI.Codex_2p2nqsd0c76g0!App".into());
        }
        AiProvider::Antigravity => {
            sources.push("%LOCALAPPDATA%\\Programs\\Antigravity\\Antigravity.exe".into());
            sources.push("shell:AppsFolder\\electron.app.Antigravity".into());
        }
        AiProvider::Claude => {
            sources.push("shell:AppsFolder\\Claude_pzs8sxrjxfjjc!Claude".into());
            sources.push("%LOCALAPPDATA%\\Programs\\Claude\\Claude.exe".into());
        }
        AiProvider::ChatGpt => {
            sources.push("%LOCALAPPDATA%\\Programs\\ChatGPT\\ChatGPT.exe".into());
            sources.push("shell:AppsFolder\\OpenAI.ChatGPT-Desktop_2p2nqsd0c76g0!App".into());
        }
        AiProvider::Gemini => {
            sources.push("%LOCALAPPDATA%\\Programs\\Gemini\\Gemini.exe".into());
        }
        AiProvider::Grok => {
            sources.push("%LOCALAPPDATA%\\Programs\\Grok\\Grok.exe".into());
        }
        AiProvider::DeepSeek => {
            sources.push("%LOCALAPPDATA%\\Programs\\DeepSeek\\DeepSeek.exe".into());
        }
        AiProvider::Cursor => {
            sources.push("%LOCALAPPDATA%\\Programs\\cursor\\Cursor.exe".into());
        }
        AiProvider::Copilot => {
            sources.push("%LOCALAPPDATA%\\Programs\\GitHub Copilot\\GitHub Copilot.exe".into());
        }
    }
    sources
}

pub fn normalize_partial_download_name(file_name: &str) -> Option<&str> {
    for ext in [".crdownload", ".part", ".opdownload", ".fdmdownload"] {
        if let Some(stem) = file_name.strip_suffix(ext) {
            if !stem.is_empty() {
                return Some(stem);
            }
        }
    }
    None
}

pub fn parse_unread_count_from_title(title: &str) -> Option<u32> {
    let mut rest = title;
    while let Some(open) = rest.find('(') {
        let after = &rest[open + 1..];
        if let Some(close) = after.find(')') {
            let inner = after[..close].trim();
            if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = inner.parse::<u32>() {
                    return Some(n);
                }
            }
        }
        rest = &rest[open + 1..];
    }

    let lower = title.to_ascii_lowercase();
    if let Some(pos) = lower.find(" unread") {
        let prefix = lower[..pos].trim_end();
        let digits: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            let fwd: String = digits.chars().rev().collect();
            return fwd.parse::<u32>().ok();
        }
    }
    None
}

pub fn parse_percent_from_title(title: &str) -> Option<u8> {
    for (idx, _) in title.match_indices('%') {
        let prefix = title[..idx].trim_end();
        let digits: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() && digits.len() <= 3 {
            let fwd: String = digits.chars().rev().collect();
            if let Ok(val) = fwd.parse::<u16>() {
                if val <= 100 {
                    return Some(val as u8);
                }
            }
        }
    }
    None
}

fn detect_windows_process(
    exe_lower: &str,
    class_lower: &str,
    title: &str,
    title_lower: &str,
    hwnd: isize,
    exe_path: Option<String>,
) -> Option<ActiveWindowsProcess> {
    let pct = parse_percent_from_title(title);
    if exe_lower == "explorer.exe"
        && (class_lower == "operationstatuswindow" || title_lower.contains("% complete"))
    {
        let label = if title_lower.contains("copy") {
            "Copying files"
        } else if title_lower.contains("mov") {
            "Moving files"
        } else if title_lower.contains("delet") || title_lower.contains("recycl") {
            "Deleting files"
        } else if title_lower.contains("extract") {
            "Extracting files"
        } else {
            WindowsProcessKind::FileTransfer.label()
        };
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::FileTransfer,
            label: label.to_string(),
            detail: title.to_string(),
            progress_pct: pct,
            hwnd,
            exe_path,
        });
    }
    if matches!(exe_lower, "msiexec.exe" | "appinstaller.exe" | "winget.exe") {
        let label = if exe_lower == "appinstaller.exe" {
            "App Installer"
        } else {
            "Windows Installer"
        };
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::Installer,
            label: label.to_string(),
            detail: title.to_string(),
            progress_pct: pct,
            hwnd,
            exe_path,
        });
    }
    if exe_lower == "cleanmgr.exe" {
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::DiskCleanup,
            label: WindowsProcessKind::DiskCleanup.label().to_string(),
            detail: title.to_string(),
            progress_pct: pct,
            hwnd,
            exe_path,
        });
    }
    if exe_lower == "dfrgui.exe" {
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::OptimizeDrives,
            label: WindowsProcessKind::OptimizeDrives.label().to_string(),
            detail: title.to_string(),
            progress_pct: pct,
            hwnd,
            exe_path,
        });
    }
    if exe_lower == "mstsc.exe" {
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::RemoteDesktop,
            label: WindowsProcessKind::RemoteDesktop.label().to_string(),
            detail: title.to_string(),
            progress_pct: None,
            hwnd,
            exe_path,
        });
    }
    if (exe_lower == "sechealthui.exe"
        && (title_lower.contains("scanning") || (title_lower.contains("scan") && pct.is_some())))
        || exe_lower == "mpcmdrun.exe"
    {
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::WindowsSecurity,
            label: WindowsProcessKind::WindowsSecurity.label().to_string(),
            detail: title.to_string(),
            progress_pct: pct,
            hwnd,
            exe_path,
        });
    }
    if exe_lower == "musnotificationux.exe"
        || (exe_lower == "systemsettings.exe"
            && title_lower.contains("windows update")
            && (title_lower.contains("downloading")
                || title_lower.contains("installing")
                || pct.is_some()))
    {
        return Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::WindowsUpdate,
            label: WindowsProcessKind::WindowsUpdate.label().to_string(),
            detail: title.to_string(),
            progress_pct: pct,
            hwnd,
            exe_path,
        });
    }
    None
}

pub fn classify_window_activity(
    exe_path_or_name: &str,
    class_name: &str,
    title: &str,
    hwnd: isize,
    apps: &mut ConnectedApps,
    win_act: &mut WindowsActivities,
) {
    let exe_name = exe_path_or_name.rsplit('\\').next().unwrap_or(exe_path_or_name);
    let exe_lower = exe_name.to_ascii_lowercase();
    let class_lower = class_name.to_ascii_lowercase();
    let title_lower = title.to_ascii_lowercase();
    let exe_path = exe_path_or_name.contains('\\').then(|| exe_path_or_name.to_string());

    if apps.call.is_none() {
        if exe_lower == "zoom.exe" && title_lower.contains("zoom meeting") {
            apps.call = Some(ActiveCall {
                app_name: "Zoom".to_string(),
                title: title.to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        } else if (exe_lower == "ms-teams.exe" || exe_lower == "teams.exe")
            && (title_lower.contains("meeting") || title_lower.contains("call"))
        {
            apps.call = Some(ActiveCall {
                app_name: "Teams".to_string(),
                title: title.to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        } else if exe_lower == "phoneexperiencehost.exe"
            && (title_lower.contains("call") || title_lower.contains("calling") || title_lower.contains("in call"))
        {
            apps.call = Some(ActiveCall {
                app_name: "Phone Link".to_string(),
                title: title.to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        } else if matches!(
            exe_lower.as_str(),
            "msedge.exe" | "chrome.exe" | "brave.exe" | "firefox.exe"
        ) && (title.contains("Meet - ")
            || title_lower.contains("google meet")
            || title_lower.contains("zoom meeting")
            || title_lower.contains("huddle"))
        {
            let app_name = if title_lower.contains("meet") {
                "Google Meet"
            } else if title_lower.contains("zoom") {
                "Zoom"
            } else {
                "Call"
            };
            apps.call = Some(ActiveCall {
                app_name: app_name.to_string(),
                title: title.to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        }
    }

    if apps.recording.is_none() {
        if (matches!(exe_lower.as_str(), "obs64.exe" | "obs32.exe")
            && (title_lower.contains("recording") || title_lower.contains("rec ")))
            || (exe_lower == "gamebar.exe"
                && (title_lower.contains("capture") || title_lower.contains("recording")))
        {
            let app_name = if exe_lower == "gamebar.exe" {
                "Game Bar"
            } else {
                "OBS Studio"
            };
            apps.recording = Some(ActiveRecording {
                app_name: app_name.to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        } else if exe_lower == "snippingtool.exe" && title_lower.contains("recording") {
            apps.recording = Some(ActiveRecording {
                app_name: "Snipping Tool".to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        } else if matches!(exe_lower.as_str(), "soundrec.exe" | "windowssoundrecorder.exe")
            && title_lower.contains("recording")
        {
            apps.recording = Some(ActiveRecording {
                app_name: "Sound Recorder".to_string(),
                hwnd,
                exe_path: exe_path.clone(),
            });
        }
    }

    if let Some(cand) = detect_windows_process(&exe_lower, &class_lower, title, &title_lower, hwnd, exe_path.clone()) {
        if apps.win_process.as_ref().is_none_or(|cur| cand.kind < cur.kind) {
            apps.win_process = Some(cand);
        }
    }

    for (matched, provider) in [
        (exe_lower == "antigravity.exe" || title_lower.contains("antigravity"), AiProvider::Antigravity),
        (exe_lower == "codex.exe" || title_lower.contains("codex"), AiProvider::Codex),
        (exe_lower == "claude.exe" || title_lower.contains("claude"), AiProvider::Claude),
        (exe_lower == "chatgpt.exe" || title_lower.contains("chatgpt"), AiProvider::ChatGpt),
        (
            exe_lower == "gemini.exe"
                || title_lower.contains("google gemini")
                || title_lower.starts_with("gemini"),
            AiProvider::Gemini,
        ),
        (
            exe_lower == "grok.exe"
                || title_lower == "grok"
                || title_lower.starts_with("grok ")
                || title_lower.contains("grok -")
                || title_lower.contains("· grok")
                || title_lower.contains("/ grok"),
            AiProvider::Grok,
        ),
        (exe_lower == "deepseek.exe" || title_lower.contains("deepseek"), AiProvider::DeepSeek),
        (
            exe_lower == "cursor.exe"
                || title_lower.ends_with("- cursor")
                || title_lower.ends_with("— cursor"),
            AiProvider::Cursor,
        ),
        (
            exe_lower == "githubcopilot.exe" || title_lower.contains("github copilot"),
            AiProvider::Copilot,
        ),
    ] {
        if matched {
            apps.set_ai_window(provider, hwnd, exe_path.clone());
        }
    }

    if !win_act.todo_open && (exe_lower == "todo.exe" || title_lower.contains("microsoft to do")) {
        win_act.todo_open = true;
        win_act.todo_hwnd = Some(hwnd);
    }
    if matches!(
        exe_lower.as_str(),
        "olk.exe" | "outlook.exe" | "hxoutlook.exe" | "thunderbird.exe"
    ) {
        win_act.email_open = true;
        if win_act.email_hwnd.is_none() {
            win_act.email_hwnd = Some(hwnd);
        }
        if win_act.email_unread.is_none() {
            win_act.email_unread = parse_unread_count_from_title(title);
        }
    }
    if discord::is_discord_exe(&exe_lower) {
        let parsed = discord::parse_discord_title(title);
        win_act.discord_open = true;
        win_act.discord_running = true;
        if win_act.discord_hwnd.is_none() {
            win_act.discord_hwnd = Some(hwnd);
        }
        if win_act.discord_unread.is_none() {
            win_act.discord_unread = parsed.unread_mentions;
        }
        win_act.discord_has_unread |= parsed.has_unread;

        apps.discord.installed = true;
        apps.discord.running = true;
        apps.discord.window_open = true;
        apps.discord.is_web = false;
        if apps.discord.hwnd.is_none() {
            apps.discord.hwnd = Some(hwnd);
        }
        if apps.discord.exe_path.is_none() {
            apps.discord.exe_path = exe_path;
        }
        if apps.discord.unread_mentions.is_none() {
            apps.discord.unread_mentions = parsed.unread_mentions;
        }
        apps.discord.has_unread |= parsed.has_unread;
        if apps.discord.channel.is_none() {
            apps.discord.channel = parsed.channel;
        }
        if apps.discord.server.is_none() {
            apps.discord.server = parsed.server;
        }
    } else if discord::is_browser_exe(&exe_lower) && discord::is_discord_browser_title(title) {
        let parsed = discord::parse_discord_title(title);
        if !win_act.discord_open {
            win_act.discord_open = true;
            win_act.discord_running = true;
            win_act.discord_hwnd = Some(hwnd);
        }
        if win_act.discord_unread.is_none() {
            win_act.discord_unread = parsed.unread_mentions;
        }
        win_act.discord_has_unread |= parsed.has_unread;

        if !apps.discord.window_open {
            apps.discord.running = true;
            apps.discord.window_open = true;
            apps.discord.is_web = true;
            apps.discord.hwnd = Some(hwnd);
            apps.discord.unread_mentions = parsed.unread_mentions;
            apps.discord.has_unread = parsed.has_unread;
            apps.discord.channel = parsed.channel;
            apps.discord.server = parsed.server;
        }
    }
}

struct EnumState<'a> {
    self_pid: u32,
    executable_paths: &'a mut HashMap<u32, Option<String>>,
    apps: ConnectedApps,
    win_act: WindowsActivities,
    discord_obs: DiscordWindowObservation,
}

pub struct ConnectedAppsCache {
    pid_exe_cache: HashMap<u32, Option<String>>,
    pid_cache_cleared_at: Instant,
    downloads_dir: Option<PathBuf>,
    last_downloads_mtime: Option<SystemTime>,
    last_downloads_scan: Option<Instant>,
    last_privacy_scan: Option<Instant>,
    cached_privacy: crate::hardware_hud::PrivacyState,
}

impl Default for ConnectedAppsCache {
    fn default() -> Self {
        Self {
            pid_exe_cache: HashMap::new(),
            pid_cache_cleared_at: Instant::now(),
            downloads_dir: dirs::download_dir(),
            last_downloads_mtime: None,
            last_downloads_scan: None,
            last_privacy_scan: None,
            cached_privacy: crate::hardware_hud::PrivacyState::default(),
        }
    }
}

unsafe extern "system" fn enum_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut EnumState<'_>) };
    if unsafe { !IsWindowVisible(hwnd).as_bool() } {
        return BOOL(1);
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == state.self_pid {
        return BOOL(1);
    }

    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if len <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..len as usize]);
    let mut class_buf = [0u16; 128];
    let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) }.max(0) as usize;
    let class_name = String::from_utf16_lossy(&class_buf[..class_len]);
    if let Some(exe_path) = state.executable_paths.entry(pid).or_insert_with(|| process_exe_path(pid)).as_deref() {
        let exe_lower = exe_path
            .rsplit('\\')
            .next()
            .unwrap_or(exe_path)
            .to_ascii_lowercase();
        let title_lower = title.to_ascii_lowercase();
        let hwnd_raw = hwnd.0 as isize;
        if discord::is_discord_exe(&exe_lower) {
            state
                .discord_obs
                .record_desktop(hwnd_raw, Some(exe_path.to_owned()), &title);
        } else if discord::is_browser_exe(&exe_lower) {
            if discord::is_discord_browser_title(&title) {
                state
                    .discord_obs
                    .record_web(hwnd_raw, pid, Some(exe_path.to_owned()), &title);
            } else if title.contains("Meet - ")
                || title_lower.contains("google meet")
                || title_lower.contains("zoom meeting")
                || title_lower.contains("huddle")
            {
                state.discord_obs.other_browser_call = true;
            }
        }
        classify_window_activity(
            exe_path,
            &class_name,
            &title,
            hwnd_raw,
            &mut state.apps,
            &mut state.win_act,
        );
    }
    BOOL(1)
}

pub fn scan_connected_apps(
    prev_download: Option<&(String, u64, Instant)>,
    discord_cache: &mut DiscordScanCache,
    cache: &mut ConnectedAppsCache,
) -> (
    WindowsActivities,
    ConnectedApps,
    Option<(String, u64, Instant)>,
    Option<std::path::PathBuf>,
) {
    if cache.pid_cache_cleared_at.elapsed() >= Duration::from_secs(30)
        || cache.pid_exe_cache.len() > 256
    {
        cache.pid_exe_cache.clear();
        cache.pid_cache_cleared_at = Instant::now();
    }
    let mut state = EnumState {
        self_pid: unsafe { GetCurrentProcessId() },
        executable_paths: &mut cache.pid_exe_cache,
        apps: ConnectedApps::default(),
        win_act: WindowsActivities::default(),
        discord_obs: DiscordWindowObservation::default(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_window_proc), LPARAM((&mut state as *mut EnumState<'_>) as isize));
    }
    let mut apps = state.apps;
    let mut win_act = state.win_act;

    let discord_state = discord::probe_discord(&state.discord_obs, discord_cache);
    win_act.discord_running = discord_state.running;
    win_act.discord_open = discord_state.window_open;
    win_act.discord_unread = discord_state.unread_mentions;
    win_act.discord_has_unread = discord_state.has_unread;
    win_act.discord_in_call = discord_state.call.as_ref().is_some_and(|c| c.active);
    win_act.discord_hwnd = discord_state.hwnd;

    if let Some(ref dcall) = discord_state.call {
        if apps.call.is_none() {
            apps.call = Some(ActiveCall {
                app_name: "Discord".to_string(),
                title: dcall.subtitle(),
                hwnd: discord_state.hwnd.unwrap_or(0),
                exe_path: discord_state
                    .icon_path
                    .clone()
                    .or_else(|| discord_state.exe_path.clone()),
            });
        }
    }
    apps.discord = discord_state;
    if cache
        .last_privacy_scan
        .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
    {
        cache.cached_privacy = crate::hardware_hud::scan_privacy_state();
        cache.last_privacy_scan = Some(Instant::now());
    }
    apps.privacy = cache.cached_privacy.clone();

    let mut next_download = None;
    let mut completed_path = None;

    if let Some(downloads_dir) = cache.downloads_dir.as_ref() {
        let dir_mtime = fs::metadata(downloads_dir).ok().and_then(|m| m.modified().ok());
        let skip_read = prev_download.is_none()
            && dir_mtime.is_some()
            && dir_mtime == cache.last_downloads_mtime
            && cache
                .last_downloads_scan
                .is_some_and(|t| t.elapsed() < Duration::from_secs(15));
        if !skip_read {
            cache.last_downloads_mtime = dir_mtime;
            cache.last_downloads_scan = Some(Instant::now());
            let now_sys = SystemTime::now();
            let mut active_partial: Option<(String, u64, SystemTime)> = None;
            if let Ok(entries) = fs::read_dir(downloads_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    let Some(clean_name) = normalize_partial_download_name(&name_str) else {
                        continue;
                    };
                    let Ok(meta) = entry.metadata() else { continue };
                    if !meta.is_file() {
                        continue;
                    }
                    let Ok(modified) = meta.modified() else { continue };
                    let fresh = now_sys
                        .duration_since(modified)
                        .map_or(false, |d| d.as_secs() <= 30);
                    if !fresh {
                        continue;
                    }
                    if active_partial.as_ref().is_none_or(|(_, _, prev_t)| modified > *prev_t) {
                        active_partial = Some((clean_name.to_string(), meta.len(), modified));
                    }
                }
            }

            let now = Instant::now();
            if let Some((clean_name, bytes, _)) = active_partial {
                let speed = if let Some((prev_name, prev_bytes, prev_t)) = prev_download {
                    if prev_name == &clean_name && bytes >= *prev_bytes {
                        let dt = now.saturating_duration_since(*prev_t).as_secs_f64();
                        if dt >= 0.2 {
                            ((bytes - *prev_bytes) as f64 / dt).round() as u64
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                } else {
                    0
                };
                apps.download = Some(ActiveDownload {
                    file_name: clean_name.clone(),
                    bytes,
                    bytes_per_sec: speed,
                });
                next_download = Some((clean_name, bytes, now));
            } else if let Some((prev_name, _, prev_t)) = prev_download {
                let full = downloads_dir.join(prev_name);
                if prev_t.elapsed().as_secs() <= 10 && full.is_file() {
                    completed_path = Some(full);
                }
            }
        }
    }

    (win_act, apps, next_download, completed_path)
}

pub fn focus_window(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        SetForegroundWindow(hwnd).as_bool()
    }
}

pub fn local_clock_strings() -> (String, String) {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 13] = [
        "", "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let day_name = WEEKDAYS.get(st.wDayOfWeek as usize).copied().unwrap_or("Day");
    let month_name = MONTHS.get(st.wMonth as usize).copied().unwrap_or("");
    (
        format!("{:02}:{:02}", st.wHour, st.wMinute),
        format!("{day_name}, {} {month_name}", st.wDay),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_browser_partial_download_names() {
        assert_eq!(normalize_partial_download_name("setup.exe.crdownload"), Some("setup.exe"));
        assert_eq!(normalize_partial_download_name("archive.zip.part"), Some("archive.zip"));
        assert_eq!(normalize_partial_download_name("notes.pdf.opdownload"), Some("notes.pdf"));
        assert_eq!(normalize_partial_download_name("video.mp4.fdmdownload"), Some("video.mp4"));
        assert_eq!(normalize_partial_download_name("done.pdf"), None);
    }

    #[test]
    fn classifies_calls_recordings_ai_todo_and_email_windows() {
        let mut apps = ConnectedApps::default();
        let mut win_act = WindowsActivities::default();
        classify_window_activity(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            "Chrome_WidgetWin_1",
            "Meet - Weekly Sync",
            101,
            &mut apps,
            &mut win_act,
        );
        classify_window_activity(
            r"C:\Program Files\obs-studio\bin\64bit\obs64.exe",
            "Qt5QWindowIcon",
            "OBS Studio — Recording",
            202,
            &mut apps,
            &mut win_act,
        );
        classify_window_activity(
            r"C:\Users\haqua\AppData\Local\Programs\Antigravity\Antigravity.exe",
            "Chrome_WidgetWin_1",
            "Dynamic Taskbar - Antigravity",
            303,
            &mut apps,
            &mut win_act,
        );
        classify_window_activity(r"C:\Program Files\Codex\Codex.exe", "", "Codex CLI", 404, &mut apps, &mut win_act);
        classify_window_activity(r"C:\Program Files\Claude\Claude.exe", "", "Claude", 505, &mut apps, &mut win_act);
        classify_window_activity("msedge.exe", "Chrome_WidgetWin_1", "Grok - Google Chrome", 506, &mut apps, &mut win_act);
        classify_window_activity("msedge.exe", "Chrome_WidgetWin_1", "DeepSeek Chat", 507, &mut apps, &mut win_act);
        classify_window_activity("msedge.exe", "Chrome_WidgetWin_1", "ngrok dashboard", 508, &mut apps, &mut win_act);
        classify_window_activity("ApplicationFrameHost.exe", "ApplicationFrameWindow", "Microsoft To Do", 606, &mut apps, &mut win_act);
        classify_window_activity(
            r"C:\Program Files\WindowsApps\olk.exe",
            "Olk Host",
            "Inbox (4) - Outlook",
            707,
            &mut apps,
            &mut win_act,
        );

        assert_eq!(apps.call.as_ref().map(|c| c.app_name.as_str()), Some("Google Meet"));
        assert!(apps.call.as_ref().and_then(|c| c.exe_path.as_deref()).unwrap().ends_with("msedge.exe"));
        assert_eq!(apps.recording.as_ref().map(|r| r.app_name.as_str()), Some("OBS Studio"));
        assert_eq!(apps.ai_window(AiProvider::Antigravity).map(|(h, _)| h), Some(303));
        assert_eq!(apps.ai_window(AiProvider::Codex).map(|(h, _)| h), Some(404));
        assert_eq!(apps.ai_window(AiProvider::Claude).map(|(h, _)| h), Some(505));
        assert_eq!(apps.ai_window(AiProvider::Grok).map(|(h, _)| h), Some(506));
        assert_eq!(apps.ai_window(AiProvider::DeepSeek).map(|(h, _)| h), Some(507));
        assert!(win_act.todo_open);
        assert_eq!(win_act.todo_hwnd, Some(606));
        assert!(win_act.email_open);
        assert_eq!(win_act.email_unread, Some(4));
        assert_eq!(win_act.email_hwnd, Some(707));
        assert_eq!(parse_unread_count_from_title("Mail - 12 unread messages"), Some(12));
    }

    #[test]
    fn tracks_windows_default_processes_and_parses_progress_percent() {
        assert_eq!(parse_percent_from_title("42% complete"), Some(42));
        assert_eq!(parse_percent_from_title("Copying 9 items (100%)"), Some(100));
        assert_eq!(parse_percent_from_title("Preparing to copy..."), None);

        let mut apps = ConnectedApps::default();
        let mut win_act = WindowsActivities::default();

        classify_window_activity(r"C:\Windows\System32\mstsc.exe", "TscShellContainerClass", "prod-server - Remote Desktop Connection", 10, &mut apps, &mut win_act);
        assert_eq!(apps.win_process.as_ref().map(|p| p.kind), Some(WindowsProcessKind::RemoteDesktop));

        classify_window_activity(r"C:\Windows\System32\cleanmgr.exe", "#32770", "Disk Cleanup : Cleaning up drive (C:)", 11, &mut apps, &mut win_act);
        assert_eq!(apps.win_process.as_ref().map(|p| p.kind), Some(WindowsProcessKind::DiskCleanup));

        classify_window_activity(r"C:\Windows\System32\msiexec.exe", "MsiDialogCloseClass", "Node.js Setup", 12, &mut apps, &mut win_act);
        assert_eq!(apps.win_process.as_ref().map(|p| p.kind), Some(WindowsProcessKind::Installer));

        classify_window_activity(r"C:\Windows\explorer.exe", "OperationStatusWindow", "Copying 3 items — 42% complete", 13, &mut apps, &mut win_act);
        let proc = apps.win_process.as_ref().expect("file operation tracked");
        assert_eq!(proc.kind, WindowsProcessKind::FileTransfer);
        assert_eq!(proc.label, "Copying files");
        assert_eq!(proc.progress_pct, Some(42));
        assert_eq!(proc.hwnd, 13);

        // Lower-priority windows must not override higher-priority FileTransfer
        classify_window_activity(r"C:\Windows\System32\dfrgui.exe", "#32770", "Optimize Drives", 14, &mut apps, &mut win_act);
        assert_eq!(apps.win_process.as_ref().map(|p| p.kind), Some(WindowsProcessKind::FileTransfer));

        let mut phone_snip = ConnectedApps::default();
        classify_window_activity("PhoneExperienceHost.exe", "", "Phone Link - Call with Alex", 15, &mut phone_snip, &mut win_act);
        classify_window_activity("SnippingTool.exe", "", "Snipping Tool - Recording", 16, &mut phone_snip, &mut win_act);
        assert_eq!(phone_snip.call.as_ref().map(|c| c.app_name.as_str()), Some("Phone Link"));
        assert_eq!(phone_snip.recording.as_ref().map(|r| r.app_name.as_str()), Some("Snipping Tool"));
    }

    #[test]
    fn classifies_discord_desktop_and_web_windows_with_unread_badges() {
        let mut apps = ConnectedApps::default();
        let mut win_act = WindowsActivities::default();

        classify_window_activity(
            r"C:\ProgramData\user\Discord\app-1.0.9270\Discord.exe",
            "Chrome_WidgetWin_1",
            "(5) Discord | #voice-chat | Dynamic Team",
            701,
            &mut apps,
            &mut win_act,
        );
        assert!(win_act.discord_open);
        assert!(win_act.discord_running);
        assert_eq!(win_act.discord_unread, Some(5));
        assert!(win_act.discord_has_unread);
        assert_eq!(win_act.discord_hwnd, Some(701));
        assert!(!apps.discord.is_web);
        assert_eq!(apps.discord.channel_summary().as_deref(), Some("#voice-chat · Dynamic Team"));
        assert!(apps.call.is_none(), "text channel #voice-chat should not trigger fake call");

        let mut web_apps = ConnectedApps::default();
        let mut web_act = WindowsActivities::default();
        classify_window_activity(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            "Chrome_WidgetWin_1",
            "• Discord | @Alice - Google Chrome",
            702,
            &mut web_apps,
            &mut web_act,
        );
        assert!(web_act.discord_open);
        assert!(web_act.discord_has_unread);
        assert_eq!(web_act.discord_unread, None);
        assert!(web_apps.discord.is_web);
        assert_eq!(web_apps.discord.channel.as_deref(), Some("@Alice"));
    }
}
