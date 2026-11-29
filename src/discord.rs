use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::mem::{ManuallyDrop, size_of};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, HWND, RECT, VARIANT_FALSE, VARIANT_TRUE, WIN32_ERROR,
};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eCapture, eRender,
};
use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_QWORD, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern,
    IUIAutomationTogglePattern, ToggleState_Off, ToggleState_On, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_InvokePatternId,
    UIA_HyperlinkControlTypeId, UIA_IsTogglePatternAvailablePropertyId, UIA_TogglePatternId,
    UIA_ValuePatternId, IUIAutomationValuePattern,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
    VK_CONTROL, VK_D, VK_M, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, SW_MINIMIZE,
    SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{Interface, PCWSTR, PWSTR, w};
use crate::discord_voice::{Speaker, VoiceRpc};

const FILETIME_UNIX_DIFF_SECS: u64 = 11_644_473_600;
const INSTALL_CACHE_TTL: Duration = Duration::from_secs(60);
const LOG_TAIL_BYTES: usize = 65_536;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiscordCallKind {
    VoiceChannel,
    DmCall,
    GroupCall,
    Stage,
    WebCall,
    #[default]
    Unknown,
}

impl DiscordCallKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::VoiceChannel => "Voice Channel",
            Self::DmCall => "DM Call",
            Self::GroupCall => "Group Call",
            Self::Stage => "Stage",
            Self::WebCall => "Discord Web",
            Self::Unknown => "Discord Call",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscordCallState {
    pub active: bool,
    pub kind: DiscordCallKind,
    pub channel_label: Option<String>,
    pub speakers: Vec<Speaker>,
    pub streaming: bool,
    pub camera_on: bool,
    pub mic_muted: bool,
    pub deafened: bool,
    pub can_control_audio: bool,
    pub mic_peak_pct: u8,
    pub output_peak_pct: u8,
    pub started_unix_secs: Option<u64>,
}

impl DiscordCallState {
    pub fn voice_name(&self) -> &str {
        self.channel_label.as_deref().unwrap_or_else(|| self.kind.label())
    }

    pub fn elapsed_secs(&self, now_unix: u64) -> u64 {
        self.started_unix_secs
            .map_or(0, |start| now_unix.saturating_sub(start))
    }

    pub fn duration_label(&self, now_unix: u64) -> String {
        format_call_duration(self.elapsed_secs(now_unix))
    }

    pub fn subtitle(&self) -> String {
        let mut base = self.voice_name().to_owned();
        if self.camera_on {
            base.push_str(" · Cam");
        }
        if self.streaming {
            base.push_str(" · Live");
        }
        base
    }

    pub fn mic_peak(&self) -> f32 {
        f32::from(self.mic_peak_pct) / 100.0
    }

    pub fn output_peak(&self) -> f32 {
        f32::from(self.output_peak_pct) / 100.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscordState {
    pub installed: bool,
    pub running: bool,
    pub window_open: bool,
    pub hwnd: Option<isize>,
    pub exe_path: Option<String>,
    pub icon_path: Option<String>,
    pub is_web: bool,
    pub unread_mentions: Option<u32>,
    pub has_unread: bool,
    pub channel: Option<String>,
    pub server: Option<String>,
    pub call: Option<DiscordCallState>,
}

impl DiscordState {
    pub fn icon_sources(&self) -> Vec<String> {
        let mut out = Vec::new();
        for cand in [
            self.icon_path.as_deref(),
            self.exe_path.as_deref(),
            Some("%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord.lnk"),
            Some("%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord PTB.lnk"),
            Some("%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord Canary.lnk"),
        ]
        .into_iter()
        .flatten()
        {
            let trimmed = cand.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                out.push(trimmed.to_string());
            }
        }
        out
    }

    pub fn launch_targets(&self) -> Vec<String> {
        let mut out = Vec::new();
        for lnk in start_menu_shortcuts() {
            if lnk.is_file() {
                let s = lnk.to_string_lossy().into_owned();
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        out.push("discord://".to_string());
        if let Some(ref exe) = self.exe_path {
            if !out.contains(exe) {
                out.push(exe.clone());
            }
        }
        out.push("https://discord.com/app".to_string());
        out
    }

    pub fn channel_summary(&self) -> Option<String> {
        match (self.channel.as_deref(), self.server.as_deref()) {
            (Some(ch), Some(srv)) if !ch.is_empty() && !srv.is_empty() => {
                Some(format!("{ch} · {srv}"))
            }
            (Some(ch), _) if !ch.is_empty() => Some(ch.to_string()),
            (_, Some(srv)) if !srv.is_empty() => Some(srv.to_string()),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscordAudioCommand {
    ToggleMute,
    ToggleDeafen,
}

#[derive(Clone, Debug, Default)]
pub struct DiscordWindowObservation {
    pub desktop_hwnd: Option<isize>,
    pub desktop_exe: Option<String>,
    pub desktop_title: Option<String>,
    pub web_hwnd: Option<isize>,
    pub web_exe: Option<String>,
    pub web_title: Option<String>,
    pub web_pids: Vec<u32>,
    pub other_browser_call: bool,
}

impl DiscordWindowObservation {
    pub fn record_desktop(&mut self, hwnd: isize, exe_path: Option<String>, title: &str) {
        let replace = self.desktop_hwnd.is_none()
            || (!title.trim().is_empty()
                && self
                    .desktop_title
                    .as_deref()
                    .is_none_or(|prev| prev.eq_ignore_ascii_case("Discord")));
        if replace {
            self.desktop_hwnd = Some(hwnd);
            self.desktop_exe = exe_path;
            self.desktop_title = Some(title.to_string());
        }
    }

    pub fn record_web(&mut self, hwnd: isize, pid: u32, exe_path: Option<String>, title: &str) {
        if !self.web_pids.contains(&pid) && pid != 0 {
            self.web_pids.push(pid);
        }
        if self.web_hwnd.is_none() {
            self.web_hwnd = Some(hwnd);
            self.web_exe = exe_path;
            self.web_title = Some(title.to_string());
        }
    }
}

#[derive(Default)]
pub struct DiscordScanCache {
    install_checked_at: Option<Instant>,
    cached_exe: Option<String>,
    cached_icon: Option<String>,
    last_audio_probe: Option<Instant>,
    cached_wasapi: DiscordWasapiSnapshot,
    call_started_unix: Option<u64>,
    uia: Option<IUIAutomation>,
    last_uia_poll: Option<Instant>,
    last_uia_state: DiscordUiaState,
    last_hwnd: Option<isize>,
    last_is_web: bool,
    fallback_muted: bool,
    fallback_deafened: bool,
    pub pre_deafen_mic_muted: bool,
    pub last_web_pids: Vec<u32>,
    pub last_web_exes: Vec<String>,
    voice_rpc: VoiceRpc,
    last_voice_label: Option<String>,
    last_voice_channel: Option<String>,
    last_rtc_log_meta: Option<(PathBuf, SystemTime, u64)>,
    cached_rtc_log: DiscordRtcLogState,
    last_privacy_probe: Option<Instant>,
    last_privacy_web_exes: Vec<String>,
    cached_privacy: DiscordPrivacySnapshot,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedDiscordTitle {
    pub unread_mentions: Option<u32>,
    pub has_unread: bool,
    pub channel: Option<String>,
    pub server: Option<String>,
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn format_call_duration(secs: u64) -> String {
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}

pub fn is_discord_exe(exe_lower: &str) -> bool {
    let base = exe_lower.rsplit('\\').next().unwrap_or(exe_lower);
    matches!(
        base,
        "discord.exe" | "discordptb.exe" | "discordcanary.exe" | "vesktop.exe"
    )
}

pub fn is_browser_exe(exe_lower: &str) -> bool {
    let base = exe_lower.rsplit('\\').next().unwrap_or(exe_lower);
    matches!(
        base,
        "msedge.exe"
            | "chrome.exe"
            | "brave.exe"
            | "firefox.exe"
            | "opera.exe"
            | "vivaldi.exe"
    )
}

fn strip_browser_suffix(title: &str) -> &str {
    let trimmed = title.trim();
    for suffix in [
        " - Google Chrome",
        " - Microsoft\u{200b} Edge",
        " - Microsoft Edge",
        " - Brave",
        " - Mozilla Firefox",
        " — Mozilla Firefox",
        " - Opera",
        " - Vivaldi",
    ] {
        if let Some(stem) = trimmed.strip_suffix(suffix) {
            return stem.trim();
        }
    }
    trimmed
}

fn split_leading_unread(mut s: &str) -> (Option<u32>, bool, &str) {
    s = s.trim();
    let mut has_unread = false;
    let mut mentions = None;
    if let Some(rest) = s.strip_prefix('(') {
        if let Some(close) = rest.find(')') {
            let inner = rest[..close].trim();
            if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = inner.parse::<u32>() {
                    mentions = (n > 0).then_some(n);
                    has_unread = n > 0;
                    s = rest[close + 1..].trim_start();
                }
            }
        }
    }
    for marker in ['•', '●', '*'] {
        if let Some(rest) = s.strip_prefix(marker) {
            has_unread = true;
            s = rest.trim_start();
            break;
        }
    }
    (mentions, has_unread, s.trim())
}

pub fn is_discord_browser_title(title: &str) -> bool {
    let stem = strip_browser_suffix(title);
    let (_, _, clean) = split_leading_unread(stem);
    if clean.eq_ignore_ascii_case("Discord") {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    lower.starts_with("discord |")
        || lower.starts_with("discord -")
        || lower.starts_with("discord –")
        || lower.starts_with("discord —")
        || lower.ends_with("- discord")
        || lower.ends_with("| discord")
        || lower.ends_with("– discord")
        || lower.ends_with("— discord")
}

pub fn parse_discord_title(title: &str) -> ParsedDiscordTitle {
    let stem = strip_browser_suffix(title);
    let (unread_mentions, has_unread, clean) = split_leading_unread(stem);
    let mut channel = None;
    let mut server = None;

    if let Some(rest) = clean
        .strip_prefix("Discord |")
        .or_else(|| clean.strip_prefix("Discord -"))
        .or_else(|| clean.strip_prefix("Discord –"))
        .or_else(|| clean.strip_prefix("Discord —"))
    {
        let mut parts = rest
            .split('|')
            .map(str::trim)
            .filter(|p| !p.is_empty());
        channel = parts.next().map(ToOwned::to_owned);
        server = parts.next().map(ToOwned::to_owned);
    } else if let Some(rest) = clean
        .strip_suffix("- Discord")
        .or_else(|| clean.strip_suffix("| Discord"))
        .or_else(|| clean.strip_suffix("– Discord"))
        .or_else(|| clean.strip_suffix("— Discord"))
    {
        let parts: Vec<&str> = rest
            .trim()
            .split('|')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        match parts.as_slice() {
            [ch] => channel = Some((*ch).to_string()),
            [ch, srv, ..] => {
                channel = Some((*ch).to_string());
                server = Some((*srv).to_string());
            }
            [] => {}
        }
    }

    ParsedDiscordTitle {
        unread_mentions,
        has_unread,
        channel,
        server,
    }
}

fn start_menu_shortcuts() -> Vec<PathBuf> {
    let mut links = Vec::new();
    if let Some(roaming) = dirs::config_dir() {
        let dir = roaming.join("Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc");
        for name in ["Discord.lnk", "Discord PTB.lnk", "Discord Canary.lnk"] {
            links.push(dir.join(name));
        }
    }
    links
}

fn parse_app_version_dir(name: &str) -> Option<(u32, u32, u32)> {
    let ver = name.strip_prefix("app-")?;
    let mut nums = ver.split('.');
    let major = nums.next()?.parse::<u32>().ok()?;
    let minor = nums.next()?.parse::<u32>().ok()?;
    let patch = nums.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

fn newest_versioned_discord_exe(base: &Path, exe_name: &str) -> Option<PathBuf> {
    let mut best: Option<((u32, u32, u32), PathBuf)> = None;
    if let Ok(entries) = fs::read_dir(base) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if let Some(ver) = parse_app_version_dir(&name_str) {
                let candidate = entry.path().join(exe_name);
                if candidate.is_file() && best.as_ref().is_none_or(|(b_ver, _)| ver > *b_ver) {
                    best = Some((ver, candidate));
                }
            }
        }
    }
    if let Some((_, path)) = best {
        return Some(path);
    }
    let direct = base.join(exe_name);
    direct.is_file().then_some(direct)
}

fn pick_best_icon(exe_path: Option<&Path>, root_dir: Option<&Path>) -> Option<String> {
    if let Some(root) = root_dir {
        let ico = root.join("app.ico");
        if ico.is_file() {
            return Some(ico.to_string_lossy().into_owned());
        }
    }
    if let Some(exe) = exe_path {
        if let Some(ico) = exe.parent().and_then(|p| p.parent()).map(|r| r.join("app.ico")) {
            if ico.is_file() {
                return Some(ico.to_string_lossy().into_owned());
            }
        }
        return Some(exe.to_string_lossy().into_owned());
    }
    start_menu_shortcuts()
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().into_owned())
}

pub fn find_installed_discord() -> (Option<String>, Option<String>) {
    let mut roots: Vec<(PathBuf, &str)> = Vec::new();
    if let Ok(progdata) = std::env::var("PROGRAMDATA") {
        if let Ok(user) = std::env::var("USERNAME") {
            let user_root = PathBuf::from(progdata).join(user);
            roots.push((user_root.join("Discord"), "Discord.exe"));
            roots.push((user_root.join("DiscordPTB"), "DiscordPTB.exe"));
            roots.push((user_root.join("DiscordCanary"), "DiscordCanary.exe"));
        }
    }
    if let Some(local) = dirs::data_local_dir() {
        roots.push((local.join("Discord"), "Discord.exe"));
        roots.push((local.join("DiscordPTB"), "DiscordPTB.exe"));
        roots.push((local.join("DiscordCanary"), "DiscordCanary.exe"));
        roots.push((local.join("Programs\\vesktop"), "Vesktop.exe"));
    }

    for (root, exe_name) in &roots {
        if let Some(exe) = newest_versioned_discord_exe(root, exe_name) {
            let icon = pick_best_icon(Some(&exe), Some(root));
            return (Some(exe.to_string_lossy().into_owned()), icon);
        }
    }
    let icon = pick_best_icon(None, None);
    (None, icon)
}

pub fn is_discord_ipc_pipe_present() -> bool {
    let pattern: Vec<u16> = "\\\\.\\pipe\\discord-ipc-*"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut data = WIN32_FIND_DATAW::default();
    unsafe {
        let Ok(handle) = FindFirstFileW(PCWSTR(pattern.as_ptr()), &mut data) else {
            return false;
        };
        let _ = FindClose(handle);
        true
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscordPrivacySnapshot {
    pub desktop_mic_active: bool,
    pub desktop_mic_start_unix: Option<u64>,
    pub desktop_camera_on: bool,
    pub web_mic_active: bool,
    pub web_mic_start_unix: Option<u64>,
}

fn filetime_to_unix_secs(ft: u64) -> Option<u64> {
    if ft == 0 {
        return None;
    }
    let secs = ft / 10_000_000;
    secs.checked_sub(FILETIME_UNIX_DIFF_SECS)
}

fn query_reg_u64(hkey: HKEY, name: PCWSTR) -> Option<u64> {
    let mut data: u64 = 0;
    let mut len = size_of::<u64>() as u32;
    let mut reg_type = REG_VALUE_TYPE::default();
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            Some(&mut reg_type),
            Some((&mut data as *mut u64).cast::<u8>()),
            Some(&mut len),
        )
    };
    if res == ERROR_SUCCESS && reg_type == REG_QWORD && len == 8 {
        Some(data)
    } else {
        None
    }
}

fn scan_consent_store_subkeys(
    store_subkey: PCWSTR,
    web_browser_exes: &[String],
) -> (Option<u64>, Option<u64>) {
    let mut root = HKEY::default();
    let open_res: WIN32_ERROR =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, store_subkey, None, KEY_READ, &mut root) };
    if open_res != ERROR_SUCCESS {
        return (None, None);
    }

    let mut desktop_start: Option<u64> = None;
    let mut web_start: Option<u64> = None;
    let mut index = 0u32;
    let mut name_buf = [0u16; 512];

    loop {
        let mut name_len = name_buf.len() as u32;
        let enum_res = unsafe {
            RegEnumKeyExW(
                root,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        index += 1;
        if enum_res != ERROR_SUCCESS {
            break;
        }
        let sub_slice = &name_buf[..name_len as usize];
        let sub_name = String::from_utf16_lossy(sub_slice);
        let lower = sub_name.to_ascii_lowercase();
        let is_discord = lower.contains("discord") || lower.contains("vesktop");
        let is_matching_browser = !is_discord
            && !web_browser_exes.is_empty()
            && web_browser_exes.iter().any(|exe| {
                let exe_base = exe.rsplit('\\').next().unwrap_or(exe).to_ascii_lowercase();
                !exe_base.is_empty() && lower.contains(&exe_base)
            });
        if !is_discord && !is_matching_browser {
            continue;
        }

        let mut wide_sub: Vec<u16> = sub_slice.to_vec();
        wide_sub.push(0);
        let mut child = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                root,
                PCWSTR(wide_sub.as_ptr()),
                None,
                KEY_READ,
                &mut child,
            )
        } != ERROR_SUCCESS
        {
            continue;
        }
        let start_ft = query_reg_u64(child, w!("LastUsedTimeStart")).unwrap_or(0);
        let stop_ft = query_reg_u64(child, w!("LastUsedTimeStop")).unwrap_or(0);
        unsafe {
            let _ = RegCloseKey(child);
        }

        if start_ft > 0 && stop_ft == 0 {
            let unix = filetime_to_unix_secs(start_ft);
            if is_discord {
                desktop_start = match (desktop_start, unix) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            } else if is_matching_browser {
                web_start = match (web_start, unix) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
        }
    }

    unsafe {
        let _ = RegCloseKey(root);
    }
    (desktop_start, web_start)
}

pub fn probe_discord_privacy_devices(web_browser_exes: &[String]) -> DiscordPrivacySnapshot {
    let (desktop_mic_start, web_mic_start) = scan_consent_store_subkeys(
        w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged"),
        web_browser_exes,
    );
    let (desktop_cam_start, _) = scan_consent_store_subkeys(
        w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam\NonPackaged"),
        &[],
    );
    DiscordPrivacySnapshot {
        desktop_mic_active: desktop_mic_start.is_some(),
        desktop_mic_start_unix: desktop_mic_start,
        desktop_camera_on: desktop_cam_start.is_some(),
        web_mic_active: web_mic_start.is_some(),
        web_mic_start_unix: web_mic_start,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscordRtcLogState {
    pub connected: bool,
    pub kind: DiscordCallKind,
    pub streaming: bool,
    pub started_unix: Option<u64>,
    pub channel_id: Option<String>,
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(y) => 29,
        2 => 28,
        _ => 30,
    }
}

fn civil_to_unix_secs(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> i64 {
    // Howard Hinnant's civil-from-days algorithm adapted cleanly to epoch seconds.
    let y_adj = y - if m <= 2 { 1 } else { 0 };
    let era = y_adj.div_euclid(400);
    let yoe = y_adj.rem_euclid(400);
    let m_adj = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hh * 3_600 + mm * 60 + ss
}

fn current_local_utc_offset_secs() -> i64 {
    let st = unsafe { GetLocalTime() };
    let local_unix = civil_to_unix_secs(
        i64::from(st.wYear),
        i64::from(st.wMonth),
        i64::from(st.wDay),
        i64::from(st.wHour),
        i64::from(st.wMinute),
        i64::from(st.wSecond),
    );
    let utc_now = now_unix_secs() as i64;
    let diff = local_unix - utc_now;
    // Snap to nearest minute so sub-second boundary jitter disappears.
    ((diff + if diff >= 0 { 30 } else { -30 }) / 60) * 60
}

fn parse_log_line_timestamp(line: &str, local_utc_offset_secs: i64) -> Option<u64> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('[')?;
    let end = rest.find(']')?;
    let stamp = &rest[..end];
    if stamp.len() < 19 {
        return None;
    }
    let bytes = stamp.as_bytes();
    if bytes.get(4) != Some(&b'-')
        || bytes.get(7) != Some(&b'-')
        || bytes.get(10) != Some(&b' ')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    let y: i64 = stamp[0..4].parse().ok()?;
    let m: i64 = stamp[5..7].parse().ok()?;
    let d: i64 = stamp[8..10].parse().ok()?;
    let hh: i64 = stamp[11..13].parse().ok()?;
    let mm: i64 = stamp[14..16].parse().ok()?;
    let ss: i64 = stamp[17..19].parse().ok()?;
    if !(1..=12).contains(&m)
        || !(1..=i64::from(days_in_month(y, m as u32))).contains(&d)
        || !(0..=23).contains(&hh)
        || !(0..=59).contains(&mm)
        || !(0..=59).contains(&ss)
    {
        return None;
    }
    let local_secs = civil_to_unix_secs(y, m, d, hh, mm, ss);
    u64::try_from(local_secs - local_utc_offset_secs).ok()
}

fn parse_channel_kind_from_rtc_line(line: &str) -> Option<DiscordCallKind> {
    let pos = line.find("channel:")?;
    let after = &line[pos + "channel:".len()..];
    let open = after.find('(')?;
    let close_rel = after[open + 1..].find(')')?;
    let kind_num = after[open + 1..open + 1 + close_rel].trim().parse::<u32>().ok()?;
    Some(match kind_num {
        1 => DiscordCallKind::DmCall,
        2 => DiscordCallKind::VoiceChannel,
        3 => DiscordCallKind::GroupCall,
        13 => DiscordCallKind::Stage,
        _ => DiscordCallKind::Unknown,
    })
}

pub fn parse_discord_rtc_log_tail(text: &str, local_utc_offset_secs: i64) -> DiscordRtcLogState {
    let mut state = DiscordRtcLogState::default();
    let mut pending_kind = DiscordCallKind::Unknown;
    let mut pending_channel = None;

    for line in text.lines() {
        if line.contains("[NATIVE INFO] host ") {
            state = DiscordRtcLogState::default();
            pending_kind = DiscordCallKind::Unknown;
            pending_channel = None;
            continue;
        }

        if line.contains("[RTCConnection(") && line.contains(", default)]") {
            if line.contains("Connecting to RTC server") {
                if let Some(kind) = parse_channel_kind_from_rtc_line(line) {
                    pending_kind = kind;
                }
                pending_channel = line.split_once("channel:").and_then(|(_, channel)| channel.split_once('('))
                    .map(|(id, _)| id.trim()).filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
                    .map(str::to_owned);
            } else if line.contains("RTC connection state:") {
                if line.trim_end().ends_with("=> RTC_CONNECTED") {
                    state.connected = true;
                    state.kind = pending_kind;
                    state.channel_id = pending_channel.clone();
                    state.started_unix = parse_log_line_timestamp(line, local_utc_offset_secs);
                } else if line.trim_end().ends_with("=> DISCONNECTED") {
                    state.connected = false;
                    state.streaming = false;
                    state.kind = DiscordCallKind::Unknown;
                    state.started_unix = None;
                    state.channel_id = None;
                }
            } else if line.contains("Destroy RTCConnection") || line.contains("[VOICE_DISCONNECT]") {
                state.connected = false;
                state.streaming = false;
                state.kind = DiscordCallKind::Unknown;
                state.started_unix = None;
                state.channel_id = None;
                pending_kind = DiscordCallKind::Unknown;
                pending_channel = None;
            }
        } else if line.contains("[RTCConnection(") && line.contains(", stream)]") {
            if line.contains("RTC connection state:") && line.trim_end().ends_with("=> RTC_CONNECTED")
            {
                state.streaming = true;
            } else if line.contains("Destroy RTCConnection")
                || (line.contains("RTC connection state:")
                    && line.trim_end().ends_with("=> DISCONNECTED"))
            {
                state.streaming = false;
            }
        }
    }

    state
}

fn read_tail_string(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES as u64);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn read_discord_rtc_log_in(roaming: &Path, cache: &mut DiscordScanCache) -> DiscordRtcLogState {
    let mut best_meta: Option<(PathBuf, SystemTime, u64)> = None;
    for dir_name in ["discord", "discordptb", "discordcanary"] {
        let log_path = roaming.join(dir_name).join("logs").join("renderer_js.log");
        let Ok(meta) = fs::metadata(&log_path) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let len = meta.len();
        if best_meta
            .as_ref()
            .is_none_or(|(_, t, _)| modified > *t)
        {
            best_meta = Some((log_path, modified, len));
        }
    }
    let Some(best) = best_meta else {
        cache.last_rtc_log_meta = None;
        cache.cached_rtc_log = DiscordRtcLogState::default();
        return DiscordRtcLogState::default();
    };
    if cache.last_rtc_log_meta.as_ref() == Some(&best) {
        return cache.cached_rtc_log.clone();
    }
    let offset = current_local_utc_offset_secs();
    let parsed = read_tail_string(&best.0)
        .map(|tail| parse_discord_rtc_log_tail(&tail, offset))
        .unwrap_or_default();
    cache.last_rtc_log_meta = Some(best);
    cache.cached_rtc_log = parsed.clone();
    parsed
}

fn read_discord_rtc_log_cached(cache: &mut DiscordScanCache) -> DiscordRtcLogState {
    let Some(roaming) = dirs::config_dir() else {
        return DiscordRtcLogState::default();
    };
    read_discord_rtc_log_in(&roaming, cache)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscordWasapiSnapshot {
    pub desktop_capture_active: bool,
    pub desktop_render_active: bool,
    pub web_capture_active: bool,
    pub can_control_audio: bool,
    pub mic_muted: bool,
    pub deafened: bool,
    pub mic_peak_pct: u8,
    pub output_peak_pct: u8,
    pub detected_exe: Option<String>,
}

fn quantize_peak(peak: f32) -> u8 {
    let clamped = if peak.is_finite() {
        peak.clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((clamped * 20.0).round() * 5.0).clamp(0.0, 100.0) as u8
}

pub(crate) fn process_exe_path(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let process: HANDLE =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        let r = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        r.is_ok()
    };
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MatchedAudioTarget {
    Desktop,
    Web,
}

fn classify_audio_pid(
    pid: u32,
    web_pids: &[u32],
    web_exes: &[String],
    is_capture: bool,
) -> Option<(MatchedAudioTarget, Option<String>)> {
    let exe = process_exe_path(pid);
    if let Some(ref path) = exe {
        let lower = path.to_ascii_lowercase();
        if is_discord_exe(&lower) {
            return Some((MatchedAudioTarget::Desktop, exe));
        }
        if is_capture && !web_exes.is_empty() {
            let base = lower.rsplit('\\').next().unwrap_or(&lower);
            if web_exes.iter().any(|w| {
                let w_base = w.rsplit('\\').next().unwrap_or(w).to_ascii_lowercase();
                !w_base.is_empty() && base == w_base
            }) {
                return Some((MatchedAudioTarget::Web, exe));
            }
        }
    }
    if is_capture && web_pids.contains(&pid) {
        return Some((MatchedAudioTarget::Web, exe));
    }
    None
}

unsafe fn for_each_matching_session<F>(
    flow: windows::Win32::Media::Audio::EDataFlow,
    web_pids: &[u32],
    web_exes: &[String],
    is_capture: bool,
    mut f: F,
) where
    F: FnMut(MatchedAudioTarget, Option<String>, &IAudioSessionControl2, bool),
{
    let Ok(enumerator) = (unsafe {
        CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
    }) else {
        return;
    };
    let Ok(devices) = (unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }) else {
        return;
    };
    let Ok(dev_count) = (unsafe { devices.GetCount() }) else {
        return;
    };

    for d_idx in 0..dev_count {
        let Ok(device) = (unsafe { devices.Item(d_idx) }) else {
            continue;
        };
        let Ok(manager) = (unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) })
        else {
            continue;
        };
        let Ok(sessions) = (unsafe { manager.GetSessionEnumerator() }) else {
            continue;
        };
        let Ok(count) = (unsafe { sessions.GetCount() }) else {
            continue;
        };
        for s_idx in 0..count {
            let Ok(ctrl) = (unsafe { sessions.GetSession(s_idx) }) else {
                continue;
            };
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(pid) = (unsafe { ctrl2.GetProcessId() }) else {
                continue;
            };
            let Some((target, exe)) = classify_audio_pid(pid, web_pids, web_exes, is_capture) else {
                continue;
            };
            let active = unsafe { ctrl.GetState() }.is_ok_and(|st| st == AudioSessionStateActive);
            f(target, exe, &ctrl2, active);
        }
    }
}

pub fn probe_discord_wasapi(web_pids: &[u32], web_exes: &[String]) -> DiscordWasapiSnapshot {
    let mut snap = DiscordWasapiSnapshot::default();
    let mut desktop_mic_muted = false;
    let mut desktop_mic_seen = false;
    let mut web_mic_muted = false;
    let mut web_mic_seen = false;

    unsafe {
        for_each_matching_session(eCapture, web_pids, web_exes, true, |target, exe, ctrl2, active| {
            if !active {
                return;
            }
            let muted = ctrl2
                .cast::<ISimpleAudioVolume>()
                .ok()
                .and_then(|v| v.GetMute().ok())
                .is_some_and(|b| b.as_bool());
            let peak = ctrl2
                .cast::<IAudioMeterInformation>()
                .ok()
                .and_then(|m| m.GetPeakValue().ok())
                .map_or(0, quantize_peak);
            match target {
                MatchedAudioTarget::Desktop => {
                    snap.desktop_capture_active = true;
                    snap.can_control_audio = true;
                    if snap.detected_exe.is_none() {
                        snap.detected_exe = exe;
                    }
                    desktop_mic_muted = if desktop_mic_seen {
                        desktop_mic_muted && muted
                    } else {
                        desktop_mic_seen = true;
                        muted
                    };
                    snap.mic_peak_pct = snap.mic_peak_pct.max(peak);
                }
                MatchedAudioTarget::Web => {
                    snap.web_capture_active = true;
                    snap.can_control_audio = true;
                    web_mic_muted = if web_mic_seen {
                        web_mic_muted && muted
                    } else {
                        web_mic_seen = true;
                        muted
                    };
                    snap.mic_peak_pct = snap.mic_peak_pct.max(peak);
                }
            }
        });

        let mut render_muted = false;
        let mut render_seen = false;
        for_each_matching_session(eRender, &[], &[], false, |target, exe, ctrl2, active| {
            if target != MatchedAudioTarget::Desktop || !active {
                return;
            }
            snap.desktop_render_active = true;
            if snap.detected_exe.is_none() {
                snap.detected_exe = exe;
            }
            let muted = ctrl2
                .cast::<ISimpleAudioVolume>()
                .ok()
                .and_then(|v| v.GetMute().ok())
                .is_some_and(|b| b.as_bool());
            let peak = ctrl2
                .cast::<IAudioMeterInformation>()
                .ok()
                .and_then(|m| m.GetPeakValue().ok())
                .map_or(0, quantize_peak);
            render_muted = if render_seen {
                render_muted && muted
            } else {
                render_seen = true;
                muted
            };
            snap.output_peak_pct = snap.output_peak_pct.max(peak);
        });

        snap.mic_muted = if desktop_mic_seen {
            desktop_mic_muted
        } else {
            web_mic_muted
        };
        snap.deafened = render_seen && render_muted && (!desktop_mic_seen || desktop_mic_muted);
    }

    snap
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscordVoiceControl {
    Mute,
    Deafen,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DiscordUiaState {
    pub available: bool,
    pub mic_muted: Option<bool>,
    pub deafened: Option<bool>,
}

#[derive(Clone, Debug)]
struct UiaControlCandidate {
    index: usize,
    name: String,
    rect: RECT,
    is_toggle: bool,
}

fn variant_bool(v: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 {
                    boolVal: if v { VARIANT_TRUE } else { VARIANT_FALSE },
                },
            }),
        },
    }
}

fn variant_i32(v: i32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: v },
            }),
        },
    }
}

pub fn classify_discord_voice_button(name: &str) -> Option<DiscordVoiceControl> {
    let lower = name.trim().to_lowercase();
    if lower.is_empty() {
        return None;
    }
    for noise in [
        "channel",
        "server",
        "notification",
        "kênh",
        "máy chủ",
        "thông báo",
        "options",
        "tùy chọn",
        "settings",
        "cài đặt",
        "input",
        "output",
        "đầu vào",
        "đầu ra",
        "soundboard",
        "bảng âm thanh",
        "activity",
        "hoạt động",
        "stream",
        "video",
        "camera",
    ] {
        if lower.contains(noise) {
            return None;
        }
    }

    let starts_with_word = |prefixes: &[&str]| {
        prefixes.iter().any(|p| {
            lower == *p
                || lower
                    .strip_prefix(p)
                    .is_some_and(|rest| rest.starts_with(char::is_whitespace) || rest.starts_with('(') || rest.starts_with('-'))
        })
    };

    if starts_with_word(&[
        "mute",
        "unmute",
        "tắt tiếng",
        "bật tiếng",
        "tắt mic",
        "bật mic",
        "tắt micro",
        "bật micro",
        "im lặng",
        "bỏ im lặng",
        "stumm",
        "muet",
        "silenciar",
        "ミュート",
        "음소거",
        "静音",
        "靜音",
        "выключить микрофон",
        "включить микрофон",
    ]) {
        return Some(DiscordVoiceControl::Mute);
    }

    if starts_with_word(&[
        "deafen",
        "undeafen",
        "tắt âm",
        "bật âm",
        "tắt loa",
        "bật loa",
        "tắt tai nghe",
        "bật tai nghe",
        "taub",
        "sourd",
        "ensordecer",
        "スピーカーミュート",
        "헤드셋 음소거",
        "拒听",
        "拒聽",
        "отключить звук",
        "включить звук",
    ]) {
        return Some(DiscordVoiceControl::Deafen);
    }

    None
}

fn infer_muted_from_button_name(name: &str) -> Option<bool> {
    let lower = name.trim().to_lowercase();
    for unmute in [
        "unmute",
        "undeafen",
        "bật tiếng",
        "bật mic",
        "bật micro",
        "bật âm",
        "bật loa",
        "bật tai nghe",
        "bỏ im lặng",
    ] {
        if lower.starts_with(unmute) {
            return Some(true);
        }
    }
    for mute in [
        "mute",
        "deafen",
        "tắt tiếng",
        "tắt mic",
        "tắt micro",
        "tắt âm",
        "tắt loa",
        "tắt tai nghe",
    ] {
        if lower.starts_with(mute) {
            return Some(false);
        }
    }
    None
}

fn pick_voice_controls_from_candidates(
    win_rect: RECT,
    candidates: &[UiaControlCandidate],
) -> (Option<usize>, Option<usize>) {
    let win_w = win_rect.right - win_rect.left;
    let win_h = win_rect.bottom - win_rect.top;
    if win_w <= 0 || win_h <= 0 {
        return (None, None);
    }
    let min_top = win_rect.top + (win_h * 50) / 100;
    let max_left = win_rect.left + (win_w * 60) / 100;

    let valid: Vec<&UiaControlCandidate> = candidates
        .iter()
        .filter(|c| {
            let bw = c.rect.right - c.rect.left;
            let bh = c.rect.bottom - c.rect.top;
            bw > 0
                && bh > 0
                && bw <= 160
                && bh <= 120
                && c.rect.top >= min_top
                && c.rect.left <= max_left
        })
        .collect();

    let best_named = |target: DiscordVoiceControl| -> Option<usize> {
        valid
            .iter()
            .filter(|c| classify_discord_voice_button(&c.name) == Some(target))
            .max_by_key(|c| (c.is_toggle as u8, c.rect.top))
            .map(|c| c.index)
    };

    let mut mute_idx = best_named(DiscordVoiceControl::Mute);
    let mut deaf_idx = best_named(DiscordVoiceControl::Deafen);

    if mute_idx.is_none() || deaf_idx.is_none() {
        let toggle_valid: Vec<&UiaControlCandidate> =
            valid.iter().copied().filter(|c| c.is_toggle).collect();
        if let Some(max_top) = toggle_valid.iter().map(|c| c.rect.top).max() {
            let mut bottom_row: Vec<&UiaControlCandidate> = toggle_valid
                .into_iter()
                .filter(|c| c.rect.top >= max_top - 18 && c.rect.top <= max_top + 18)
                .collect();
            bottom_row.sort_by_key(|c| c.rect.left);
            if bottom_row.len() >= 2 && (bottom_row[1].rect.left - bottom_row[0].rect.left) <= 180 {
                if mute_idx.is_none() && Some(bottom_row[0].index) != deaf_idx {
                    mute_idx = Some(bottom_row[0].index);
                }
                if deaf_idx.is_none() && Some(bottom_row[1].index) != mute_idx {
                    deaf_idx = Some(bottom_row[1].index);
                }
            }
        }
    }

    (mute_idx, deaf_idx)
}

fn find_discord_voice_elements(
    uia: &IUIAutomation,
    hwnd_raw: isize,
) -> Option<(Option<IUIAutomationElement>, Option<IUIAutomationElement>)> {
    if hwnd_raw == 0 {
        return None;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return None;
        }
    }
    let mut win_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut win_rect) }.is_err() {
        return None;
    }
    if win_rect.right - win_rect.left < 200 || win_rect.bottom - win_rect.top < 200 {
        return None;
    }

    let root = unsafe { uia.ElementFromHandle(hwnd) }.ok()?;

    let collect_pass = |cond: &windows::Win32::UI::Accessibility::IUIAutomationCondition,
                        is_toggle: bool|
     -> (Vec<IUIAutomationElement>, Option<usize>, Option<usize>) {
        let Ok(array) = (unsafe { root.FindAll(TreeScope_Descendants, cond) }) else {
            return (Vec::new(), None, None);
        };
        let len = unsafe { array.Length() }.unwrap_or(0).max(0);
        let mut elements = Vec::with_capacity(len as usize);
        let mut candidates = Vec::new();
        for i in 0..len {
            let Ok(el) = (unsafe { array.GetElement(i) }) else {
                continue;
            };
            let rect = unsafe { el.CurrentBoundingRectangle() }.unwrap_or_default();
            let name = unsafe { el.CurrentName() }
                .map(|b| b.to_string())
                .unwrap_or_default();
            let idx = elements.len();
            elements.push(el);
            candidates.push(UiaControlCandidate {
                index: idx,
                name,
                rect,
                is_toggle,
            });
        }
        let (m, d) = pick_voice_controls_from_candidates(win_rect, &candidates);
        (elements, m, d)
    };

    let toggle_cond = unsafe {
        uia.CreatePropertyCondition(UIA_IsTogglePatternAvailablePropertyId, &variant_bool(true))
    }
    .ok()?;
    let (els, mute_idx, deaf_idx) = collect_pass(&toggle_cond, true);
    if mute_idx.is_some() || deaf_idx.is_some() {
        return Some((
            mute_idx.and_then(|i| els.get(i).cloned()),
            deaf_idx.and_then(|i| els.get(i).cloned()),
        ));
    }

    let btn_cond = unsafe {
        uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &variant_i32(UIA_ButtonControlTypeId.0),
        )
    }
    .ok()?;
    let (els, mute_idx, deaf_idx) = collect_pass(&btn_cond, false);
    Some((
        mute_idx.and_then(|i| els.get(i).cloned()),
        deaf_idx.and_then(|i| els.get(i).cloned()),
    ))
}

fn read_element_toggle_state(el: &IUIAutomationElement) -> Option<bool> {
    if let Ok(tp) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) }
    {
        if let Ok(state) = unsafe { tp.CurrentToggleState() } {
            if state == ToggleState_On {
                return Some(true);
            }
            if state == ToggleState_Off {
                return Some(false);
            }
        }
    }
    let name = unsafe { el.CurrentName() }.ok()?.to_string();
    infer_muted_from_button_name(&name)
}

fn trigger_uia_element(el: &IUIAutomationElement) -> bool {
    if let Ok(tp) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) }
    {
        if unsafe { tp.Toggle() }.is_ok() {
            return true;
        }
    }
    if let Ok(ip) =
        unsafe { el.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
    {
        if unsafe { ip.Invoke() }.is_ok() {
            return true;
        }
    }
    false
}

fn probe_discord_uia(uia: &IUIAutomation, hwnd_raw: isize) -> DiscordUiaState {
    let Some((mute_el, deaf_el)) = find_discord_voice_elements(uia, hwnd_raw) else {
        return DiscordUiaState::default();
    };
    let mic_muted = mute_el.as_ref().and_then(read_element_toggle_state);
    let deafened = deaf_el.as_ref().and_then(read_element_toggle_state);
    DiscordUiaState {
        available: mute_el.is_some() || deaf_el.is_some(),
        mic_muted: mic_muted.or(deafened.filter(|&d| d)),
        deafened,
    }
}

fn matches_voice_link(address: &str, channel_id: &str) -> bool {
    let Some(path) = address.strip_prefix("https://discord.com/")
        .or_else(|| address.strip_prefix("discord://-/"))
        .or_else(|| address.strip_prefix('/')) else { return false };
    let mut parts = path.split(['?', '#']).next().unwrap_or("").trim_end_matches('/').split('/');
    parts.next() == Some("channels") && parts.next().is_some()
        && parts.next() == Some(channel_id) && parts.next().is_none()
}

fn voice_channel_from_uia(uia: &IUIAutomation, hwnd_raw: isize, channel_id: &str) -> Option<String> {
    unsafe {
        let root = uia.ElementFromHandle(HWND(hwnd_raw as *mut _)).ok()?;
        let condition = uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &variant_i32(UIA_HyperlinkControlTypeId.0)).ok()?;
        let links = root.FindAll(TreeScope_Descendants, &condition).ok()?;
        for index in 0..links.Length().ok()?.min(512) {
            let Ok(element) = links.GetElement(index) else { continue };
            let Some(address) = element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .ok().and_then(|value| value.CurrentValue().ok()) else { continue };
            if matches_voice_link(&address.to_string(), channel_id) {
                let name = element.CurrentName().ok()?.to_string();
                if !name.trim().is_empty() {
                    return Some(name.trim().chars().take(96).collect());
                }
            }
        }
        None
    }
}

fn send_ctrl_shift_key(vk: VIRTUAL_KEY) -> bool {
    let key_input = |wvk: VIRTUAL_KEY, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: wvk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        key_input(VK_CONTROL, Default::default()),
        key_input(VK_SHIFT, Default::default()),
        key_input(vk, Default::default()),
        key_input(vk, KEYEVENTF_KEYUP),
        key_input(VK_SHIFT, KEYEVENTF_KEYUP),
        key_input(VK_CONTROL, KEYEVENTF_KEYUP),
    ];
    let sent = unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    sent == inputs.len() as u32
}

fn send_discord_hotkey_to_window(hwnd_raw: isize, cmd: DiscordAudioCommand) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = HWND(hwnd_raw as *mut _);
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return false;
    }
    let prev_fg = unsafe { GetForegroundWindow() };
    let was_iconic = unsafe { IsIconic(hwnd).as_bool() };
    if was_iconic {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }
    let focused = unsafe { SetForegroundWindow(hwnd).as_bool() };
    if !focused && prev_fg != hwnd {
        if was_iconic {
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
        return false;
    }
    std::thread::sleep(Duration::from_millis(45));
    let vk = match cmd {
        DiscordAudioCommand::ToggleMute => VK_M,
        DiscordAudioCommand::ToggleDeafen => VK_D,
    };
    let sent = send_ctrl_shift_key(vk);
    std::thread::sleep(Duration::from_millis(45));
    if was_iconic {
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
    if !prev_fg.0.is_null() && prev_fg != hwnd && unsafe { IsWindow(Some(prev_fg)).as_bool() } {
        unsafe {
            let _ = SetForegroundWindow(prev_fg);
        }
    }
    sent
}

fn unmute_discord_wasapi_sessions(web_pids: &[u32], web_exes: &[String]) {
    unsafe {
        for_each_matching_session(eCapture, web_pids, web_exes, true, |_, _, ctrl2, active| {
            if !active {
                return;
            }
            if let Ok(vol) = ctrl2.cast::<ISimpleAudioVolume>() {
                if vol.GetMute().ok().is_some_and(|b| b.as_bool()) {
                    let _ = vol.SetMute(false, std::ptr::null());
                }
            }
        });
        for_each_matching_session(eRender, &[], &[], false, |target, _, ctrl2, active| {
            if target != MatchedAudioTarget::Desktop || !active {
                return;
            }
            if let Ok(vol) = ctrl2.cast::<ISimpleAudioVolume>() {
                if vol.GetMute().ok().is_some_and(|b| b.as_bool()) {
                    let _ = vol.SetMute(false, std::ptr::null());
                }
            }
        });
    }
}

fn toggle_wasapi_audio_fallback(
    cmd: DiscordAudioCommand,
    web_pids: &[u32],
    web_exes: &[String],
    pre_deafen_mic_muted: &mut bool,
) -> bool {
    let mut capture_sessions: Vec<(ISimpleAudioVolume, bool)> = Vec::new();
    let mut render_sessions: Vec<(ISimpleAudioVolume, bool)> = Vec::new();

    unsafe {
        for_each_matching_session(eCapture, web_pids, web_exes, true, |_, _, ctrl2, active| {
            if !active {
                return;
            }
            if let Ok(vol) = ctrl2.cast::<ISimpleAudioVolume>() {
                let muted = vol.GetMute().ok().is_some_and(|b| b.as_bool());
                capture_sessions.push((vol, muted));
            }
        });
        for_each_matching_session(eRender, &[], &[], false, |target, _, ctrl2, active| {
            if target != MatchedAudioTarget::Desktop || !active {
                return;
            }
            if let Ok(vol) = ctrl2.cast::<ISimpleAudioVolume>() {
                let muted = vol.GetMute().ok().is_some_and(|b| b.as_bool());
                render_sessions.push((vol, muted));
            }
        });
    }

    let cur_mic_muted = !capture_sessions.is_empty() && capture_sessions.iter().all(|(_, m)| *m);
    let cur_render_muted = !render_sessions.is_empty() && render_sessions.iter().all(|(_, m)| *m);
    let cur_deafened = cur_render_muted && (capture_sessions.is_empty() || cur_mic_muted);
    let mut changed = false;

    match cmd {
        DiscordAudioCommand::ToggleMute => {
            if cur_deafened {
                for (vol, _) in capture_sessions.iter().chain(render_sessions.iter()) {
                    if unsafe { vol.SetMute(false, std::ptr::null()) }.is_ok() {
                        changed = true;
                    }
                }
                *pre_deafen_mic_muted = false;
            } else {
                let target_mute = !cur_mic_muted;
                for (vol, _) in &capture_sessions {
                    if unsafe { vol.SetMute(target_mute, std::ptr::null()) }.is_ok() {
                        changed = true;
                    }
                }
            }
        }
        DiscordAudioCommand::ToggleDeafen => {
            if cur_deafened {
                let restore_mic = *pre_deafen_mic_muted;
                for (vol, _) in &render_sessions {
                    if unsafe { vol.SetMute(false, std::ptr::null()) }.is_ok() {
                        changed = true;
                    }
                }
                for (vol, _) in &capture_sessions {
                    if unsafe { vol.SetMute(restore_mic, std::ptr::null()) }.is_ok() {
                        changed = true;
                    }
                }
            } else {
                if !capture_sessions.is_empty() {
                    *pre_deafen_mic_muted = cur_mic_muted;
                }
                for (vol, _) in &render_sessions {
                    if unsafe { vol.SetMute(true, std::ptr::null()) }.is_ok() {
                        changed = true;
                    }
                }
                for (vol, _) in &capture_sessions {
                    if unsafe { vol.SetMute(true, std::ptr::null()) }.is_ok() {
                        changed = true;
                    }
                }
            }
        }
    }

    changed
}

pub fn apply_audio_command(cmd: DiscordAudioCommand, cache: &mut DiscordScanCache) -> bool {
    let cur_wasapi = probe_discord_wasapi(&cache.last_web_pids, &cache.last_web_exes);
    if cache.uia.is_none() {
        cache.uia = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
    }

    // Path 1: UI Automation direct toggle (syncs Discord's own UI cleanly without stealing focus).
    if let (Some(uia), Some(hwnd)) = (cache.uia.as_ref(), cache.last_hwnd) {
        let found = find_discord_voice_elements(uia, hwnd).or_else(|| {
            let raw = HWND(hwnd as *mut _);
            if unsafe {
                IsWindow(Some(raw)).as_bool()
                    && IsWindowVisible(raw).as_bool()
                    && !IsIconic(raw).as_bool()
            } {
                // Chromium sometimes lazily populates its accessibility tree after first query.
                std::thread::sleep(Duration::from_millis(120));
                find_discord_voice_elements(uia, hwnd)
            } else {
                None
            }
        });

        if let Some((mute_el, deaf_el)) = found {
            let target_el = match cmd {
                DiscordAudioCommand::ToggleMute => mute_el.as_ref(),
                DiscordAudioCommand::ToggleDeafen => deaf_el.as_ref(),
            };
            if let Some(el) = target_el {
                let uia_already_muted = read_element_toggle_state(el) == Some(true);
                let only_wasapi_leftover = match cmd {
                    DiscordAudioCommand::ToggleMute => cur_wasapi.mic_muted && !uia_already_muted,
                    DiscordAudioCommand::ToggleDeafen => cur_wasapi.deafened && !uia_already_muted,
                };
                if only_wasapi_leftover {
                    unmute_discord_wasapi_sessions(&cache.last_web_pids, &cache.last_web_exes);
                    return true;
                }
                if trigger_uia_element(el) {
                    unmute_discord_wasapi_sessions(&cache.last_web_pids, &cache.last_web_exes);
                    std::thread::sleep(Duration::from_millis(40));
                    let updated = probe_discord_uia(uia, hwnd);
                    if let Some(m) = updated.mic_muted {
                        cache.fallback_muted = m;
                    }
                    if let Some(d) = updated.deafened {
                        cache.fallback_deafened = d;
                    }
                    cache.last_uia_state = updated;
                    cache.last_uia_poll = Some(Instant::now());
                    return true;
                }
            }
        }
    }

    // Path 2: Native Discord global/focused shortcut fallback when window exists (e.g. minimized).
    if !cache.last_is_web {
        if let Some(hwnd) = cache.last_hwnd {
            unmute_discord_wasapi_sessions(&cache.last_web_pids, &cache.last_web_exes);
            if send_discord_hotkey_to_window(hwnd, cmd) {
                match cmd {
                    DiscordAudioCommand::ToggleMute => {
                        if cache.fallback_deafened {
                            cache.fallback_deafened = false;
                            cache.fallback_muted = false;
                        } else {
                            cache.fallback_muted = !cache.fallback_muted;
                        }
                    }
                    DiscordAudioCommand::ToggleDeafen => {
                        if cache.fallback_deafened {
                            cache.fallback_deafened = false;
                            cache.fallback_muted = cache.pre_deafen_mic_muted;
                        } else {
                            cache.pre_deafen_mic_muted = cache.fallback_muted;
                            cache.fallback_deafened = true;
                            cache.fallback_muted = true;
                        }
                    }
                }
                cache.last_uia_poll = None;
                return true;
            }
        }
    }

    // Path 3: Pure WASAPI session mute fallback when Discord is minimized to tray with no window.
    toggle_wasapi_audio_fallback(
        cmd,
        &cache.last_web_pids,
        &cache.last_web_exes,
        &mut cache.pre_deafen_mic_muted,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn fuse_discord_signals(
    obs: &DiscordWindowObservation,
    installed_exe: Option<String>,
    installed_icon: Option<String>,
    ipc_pipe_present: bool,
    wasapi: &DiscordWasapiSnapshot,
    privacy: &DiscordPrivacySnapshot,
    rtc: &DiscordRtcLogState,
    uia: &DiscordUiaState,
    hotkey_fallback: (bool, bool),
    cached_call_start: &mut Option<u64>,
    now_unix: u64,
) -> DiscordState {
    let exe_path = obs
        .desktop_exe
        .clone()
        .or_else(|| wasapi.detected_exe.clone())
        .or(installed_exe);
    let icon_path = installed_icon.or_else(|| exe_path.clone());
    let installed = exe_path.is_some()
        || icon_path.is_some()
        || start_menu_shortcuts().into_iter().any(|p| p.is_file());

    let desktop_running = obs.desktop_hwnd.is_some()
        || ipc_pipe_present
        || wasapi.desktop_capture_active
        || wasapi.desktop_render_active
        || privacy.desktop_mic_active
        || privacy.desktop_camera_on;

    let desktop_call = wasapi.desktop_capture_active
        || privacy.desktop_mic_active
        || (desktop_running && rtc.connected);
    let web_call = !desktop_call
        && !obs.other_browser_call
        && obs.web_hwnd.is_some()
        && (wasapi.web_capture_active || privacy.web_mic_active);

    let in_call = desktop_call || web_call;
    let is_web = web_call || (!desktop_running && obs.web_hwnd.is_some());

    let active_title = if is_web && !desktop_running {
        obs.web_title.as_deref()
    } else {
        obs.desktop_title.as_deref().or(obs.web_title.as_deref())
    };
    let parsed_title = active_title.map(parse_discord_title).unwrap_or_default();

    let hwnd = if is_web && obs.desktop_hwnd.is_none() {
        obs.web_hwnd
    } else {
        obs.desktop_hwnd.or(obs.web_hwnd)
    };
    let window_open = obs.desktop_hwnd.is_some() || obs.web_hwnd.is_some();

    let call = if in_call {
        let inferred_start = if web_call {
            privacy.web_mic_start_unix
        } else {
            privacy.desktop_mic_start_unix.or(rtc.started_unix)
        }
        .filter(|&s| s > 0 && s <= now_unix);
        let started_unix = match *cached_call_start {
            Some(prev) => Some(prev),
            None => {
                let start = inferred_start.unwrap_or(now_unix);
                *cached_call_start = Some(start);
                Some(start)
            }
        };

        let kind = if web_call {
            DiscordCallKind::WebCall
        } else if rtc.connected && rtc.kind != DiscordCallKind::Unknown {
            rtc.kind
        } else if let Some(ref ch) = parsed_title.channel {
            if ch.starts_with('@') {
                DiscordCallKind::DmCall
            } else {
                DiscordCallKind::VoiceChannel
            }
        } else {
            DiscordCallKind::VoiceChannel
        };

        let deafened = if web_call {
            false
        } else {
            uia.deafened.unwrap_or(hotkey_fallback.1) || wasapi.deafened
        };
        let mic_muted = uia.mic_muted.unwrap_or(hotkey_fallback.0) || wasapi.mic_muted || deafened;

        Some(DiscordCallState {
            active: true,
            kind,
            channel_label: None,
            speakers: Vec::new(),
            streaming: !web_call && rtc.streaming,
            camera_on: !web_call && privacy.desktop_camera_on,
            mic_muted,
            deafened,
            can_control_audio: wasapi.can_control_audio || uia.available || hwnd.is_some(),
            mic_peak_pct: wasapi.mic_peak_pct,
            output_peak_pct: if web_call { 0 } else { wasapi.output_peak_pct },
            started_unix_secs: started_unix,
        })
    } else {
        *cached_call_start = None;
        None
    };

    DiscordState {
        installed,
        running: desktop_running || obs.web_hwnd.is_some(),
        window_open,
        hwnd,
        exe_path,
        icon_path,
        is_web,
        unread_mentions: parsed_title.unread_mentions,
        has_unread: parsed_title.has_unread,
        channel: parsed_title.channel,
        server: parsed_title.server,
        call,
    }
}

pub fn probe_discord(obs: &DiscordWindowObservation, cache: &mut DiscordScanCache) -> DiscordState {
    let stale = cache
        .install_checked_at
        .is_none_or(|t| t.elapsed() >= INSTALL_CACHE_TTL);
    if stale {
        let (exe, icon) = find_installed_discord();
        cache.cached_exe = exe;
        cache.cached_icon = icon;
        cache.install_checked_at = Some(Instant::now());
    }

    let ipc_pipe = is_discord_ipc_pipe_present();
    let web_exes: Vec<String> = if obs.other_browser_call {
        Vec::new()
    } else {
        obs.web_exe.iter().cloned().collect()
    };
    cache.last_web_pids = if obs.other_browser_call {
        Vec::new()
    } else {
        obs.web_pids.clone()
    };
    cache.last_web_exes = web_exes.clone();
    let active_call_signal = cache.cached_wasapi.desktop_capture_active
        || cache.cached_wasapi.desktop_render_active
        || cache.cached_wasapi.web_capture_active
        || cache.cached_rtc_log.connected;
    let discord_open = ipc_pipe || obs.desktop_hwnd.is_some() || obs.web_hwnd.is_some();
    let wasapi_interval = if active_call_signal {
        Duration::ZERO
    } else if discord_open {
        Duration::from_millis(2500)
    } else {
        Duration::from_secs(5)
    };
    let mut wasapi_probed = false;
    if cache
        .last_audio_probe
        .is_none_or(|last| last.elapsed() >= wasapi_interval)
    {
        cache.cached_wasapi = probe_discord_wasapi(&cache.last_web_pids, &web_exes);
        cache.last_audio_probe = Some(Instant::now());
        wasapi_probed = true;
    }
    let mut wasapi = cache.cached_wasapi.clone();
    if cache
        .last_privacy_probe
        .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
        || web_exes != cache.last_privacy_web_exes
    {
        cache.cached_privacy = probe_discord_privacy_devices(&web_exes);
        cache.last_privacy_web_exes = web_exes.clone();
        cache.last_privacy_probe = Some(Instant::now());
    }
    let privacy = cache.cached_privacy.clone();
    let mut rtc = if ipc_pipe
        || obs.desktop_hwnd.is_some()
        || wasapi.desktop_capture_active
        || wasapi.desktop_render_active
    {
        read_discord_rtc_log_cached(cache)
    } else {
        cache.last_rtc_log_meta = None;
        cache.cached_rtc_log = DiscordRtcLogState::default();
        DiscordRtcLogState::default()
    };

    let rpc_voice = if ipc_pipe {
        let official_exe = cache.cached_exe.as_deref().filter(|exe| {
            Path::new(exe).file_name().and_then(|name| name.to_str())
                .is_some_and(|name| matches!(name.to_ascii_lowercase().as_str(),
                    "discord.exe" | "discordptb.exe" | "discordcanary.exe"))
        });
        cache.voice_rpc.poll(official_exe)
    } else {
        cache.voice_rpc = VoiceRpc::default();
        None
    };
    if let Some(ref voice) = rpc_voice {
        if rtc.channel_id.as_deref() != voice.as_ref().map(|voice| voice.channel_id.as_str()) {
            rtc.started_unix = None;
            rtc.streaming = false;
        }
        rtc.connected = voice.is_some();
        rtc.channel_id = voice.as_ref().map(|voice| voice.channel_id.clone());
    }
    if !wasapi_probed && rtc.connected {
        cache.cached_wasapi = probe_discord_wasapi(&cache.last_web_pids, &web_exes);
        cache.last_audio_probe = Some(Instant::now());
        wasapi = cache.cached_wasapi.clone();
    }
    if cache.last_voice_channel != rtc.channel_id {
        cache.last_voice_channel = rtc.channel_id.clone();
        cache.last_voice_label = None;
        cache.call_started_unix = None;
        cache.last_uia_poll = None;
    }

    let desktop_running = obs.desktop_hwnd.is_some()
        || ipc_pipe
        || wasapi.desktop_capture_active
        || wasapi.desktop_render_active
        || privacy.desktop_mic_active
        || privacy.desktop_camera_on;
    let preliminary_desktop_call = wasapi.desktop_capture_active
        || privacy.desktop_mic_active
        || (desktop_running && rtc.connected);
    let preliminary_web_call = !preliminary_desktop_call
        && !obs.other_browser_call
        && obs.web_hwnd.is_some()
        && (wasapi.web_capture_active || privacy.web_mic_active);
    let in_call = preliminary_desktop_call || preliminary_web_call;

    let is_web = preliminary_web_call || (!desktop_running && obs.web_hwnd.is_some());
    let active_hwnd = if is_web && obs.desktop_hwnd.is_none() {
        obs.web_hwnd
    } else {
        obs.desktop_hwnd.or(obs.web_hwnd)
    };
    cache.last_hwnd = active_hwnd;
    cache.last_is_web = is_web;

    if in_call {
        if let Some(hwnd) = active_hwnd {
            let can_query_uia = unsafe {
                let h = HWND(hwnd as *mut _);
                IsWindow(Some(h)).as_bool()
                    && IsWindowVisible(h).as_bool()
                    && !IsIconic(h).as_bool()
            };
            if can_query_uia {
                let uia_due = cache
                    .last_uia_poll
                    .is_none_or(|t| t.elapsed() >= Duration::from_millis(700));
                if uia_due {
                    if cache.uia.is_none() {
                        cache.uia = unsafe {
                            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()
                        };
                    }
                    if let Some(ref uia) = cache.uia {
                        let polled = probe_discord_uia(uia, hwnd);
                        if let Some(m) = polled.mic_muted {
                            cache.fallback_muted = m;
                        }
                        if let Some(d) = polled.deafened {
                            cache.fallback_deafened = d;
                        }
                        cache.last_uia_state = polled;
                        if cache.last_voice_label.is_none() {
                            if let Some(id) = rtc.channel_id.as_deref().filter(|_| !is_web) {
                                if let Some(label) = voice_channel_from_uia(uia, hwnd, id) {
                                    cache.last_voice_label = Some(label);
                                }
                            }
                        }
                    }
                    cache.last_uia_poll = Some(Instant::now());
                }
            } else {
                cache.last_uia_state = DiscordUiaState::default();
            }
        } else {
            cache.last_uia_state = DiscordUiaState::default();
        }
    } else {
        cache.last_uia_state = DiscordUiaState::default();
        cache.last_uia_poll = None;
        cache.last_voice_label = None;
        cache.fallback_muted = false;
        cache.fallback_deafened = false;
    }

    let mut state = fuse_discord_signals(
        obs,
        cache.cached_exe.clone(),
        cache.cached_icon.clone(),
        ipc_pipe,
        &wasapi,
        &privacy,
        &rtc,
        &cache.last_uia_state,
        (cache.fallback_muted, cache.fallback_deafened),
        &mut cache.call_started_unix,
        now_unix_secs(),
    );
    if let Some(call) = state.call.as_mut() {
        if let Some(voice) = rpc_voice.flatten() {
            call.channel_label = voice.label.or_else(|| cache.last_voice_label.clone());
            call.speakers = voice.speakers;
        } else {
            call.channel_label = cache.last_voice_label.clone();
        }
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_and_browser_discord_titles_and_ignores_unrelated_pages() {
        assert!(is_discord_browser_title("Discord"));
        assert!(is_discord_browser_title("(3) Discord | #general | DockPlus - Google Chrome"));
        assert!(is_discord_browser_title("• Discord | @Alice - Microsoft Edge"));
        assert!(is_discord_browser_title("(12) #voice-lounge | Team - Discord - Brave"));
        assert!(!is_discord_browser_title("Discordance in Music Theory - Wikipedia - Google Chrome"));
        assert!(!is_discord_browser_title("Why there is discord in the team - Google Chrome"));

        let parsed = parse_discord_title("(4) Discord | #general | My Server - Google Chrome");
        assert_eq!(parsed.unread_mentions, Some(4));
        assert!(parsed.has_unread);
        assert_eq!(parsed.channel.as_deref(), Some("#general"));
        assert_eq!(parsed.server.as_deref(), Some("My Server"));

        let dm = parse_discord_title("• Discord | @Friend");
        assert_eq!(dm.unread_mentions, None);
        assert!(dm.has_unread);
        assert_eq!(dm.channel.as_deref(), Some("@Friend"));
        assert_eq!(dm.server, None);
    }

    #[test]
    fn parses_discord_rtc_log_tail_for_voice_dm_stage_stream_and_disconnect() {
        let voice_log = r#"
[2026-11-27 20:40:01.100] [info]  [RTCConnection(111, default)] Connecting to RTC server wss://c.discord.media:2053/, rtc-connection-id: abc, channel: 222(2)
[2026-11-27 20:40:02.250] [info]  [RTCConnection(111, default)] RTC connection state: RTC_CONNECTING => RTC_CONNECTED
[2026-11-27 20:40:10.000] [info]  [RTCConnection(111, stream)] RTC connection state: RTC_CONNECTING => RTC_CONNECTED
"#;
        let state = parse_discord_rtc_log_tail(voice_log, 0);
        assert!(state.connected);
        assert_eq!(state.kind, DiscordCallKind::VoiceChannel);
        assert!(state.streaming);
        assert!(state.started_unix.is_some());

        let disconnected_log = format!(
            "{voice_log}\n[2026-11-27 20:45:00.000] [info]  [RTCConnection(111, default)] Destroy RTCConnection"
        );
        let ended = parse_discord_rtc_log_tail(&disconnected_log, 0);
        assert!(!ended.connected);
        assert!(!ended.streaming);
        assert_eq!(ended.started_unix, None);

        let crash_restarted_log = format!(
            "{voice_log}\n[2026-11-27 20:46:00.000] [info]  [default] [NATIVE INFO] host 1.0.9270"
        );
        let restarted = parse_discord_rtc_log_tail(&crash_restarted_log, 0);
        assert!(!restarted.connected);
        assert!(!restarted.streaming);

        let dm_stage = r#"
[2026-11-27 20:40:01.000] [info]  [RTCConnection(0, default)] Connecting to RTC server wss://c.discord.media:2053/, channel: 999(1)
[2026-11-27 20:40:02.000] [info]  [RTCConnection(0, default)] RTC connection state: RTC_CONNECTING => RTC_CONNECTED
"#;
        assert_eq!(parse_discord_rtc_log_tail(dm_stage, 0).kind, DiscordCallKind::DmCall);

        let stage_log = dm_stage.replace("999(1)", "999(13)");
        assert_eq!(parse_discord_rtc_log_tail(&stage_log, 0).kind, DiscordCallKind::Stage);
    }

    #[test]
    fn fuses_wasapi_privacy_and_rtc_into_accurate_call_state() {
        let obs = DiscordWindowObservation {
            desktop_hwnd: Some(101),
            desktop_exe: Some(r"C:\ProgramData\user\Discord\Discord.exe".into()),
            desktop_title: Some("Discord | #lounge | Team".into()),
            ..DiscordWindowObservation::default()
        };
        let wasapi = DiscordWasapiSnapshot {
            desktop_capture_active: true,
            desktop_render_active: true,
            can_control_audio: true,
            mic_muted: false,
            deafened: false,
            mic_peak_pct: 45,
            output_peak_pct: 25,
            ..DiscordWasapiSnapshot::default()
        };
        let privacy = DiscordPrivacySnapshot {
            desktop_mic_active: true,
            desktop_mic_start_unix: Some(1_000),
            desktop_camera_on: true,
            ..DiscordPrivacySnapshot::default()
        };
        let rtc = DiscordRtcLogState {
            connected: true,
            kind: DiscordCallKind::VoiceChannel,
            streaming: true,
            started_unix: Some(995),
            channel_id: Some("111".into()),
        };
        let mut cached_start = None;
        let state = fuse_discord_signals(
            &obs,
            None,
            None,
            true,
            &wasapi,
            &privacy,
            &rtc,
            &DiscordUiaState::default(),
            (false, false),
            &mut cached_start,
            1_125,
        );
        assert!(state.running);
        assert!(state.window_open);
        let call = state.call.expect("call active");
        assert_eq!(call.kind, DiscordCallKind::VoiceChannel);
        assert_eq!(call.duration_label(1_125), "02:05");
        assert_eq!(call.subtitle(), "Voice Channel · Cam · Live");
        assert!(call.can_control_audio);

        // Ending the call clears cached start timestamp
        let ended = fuse_discord_signals(
            &obs,
            None,
            None,
            true,
            &DiscordWasapiSnapshot::default(),
            &DiscordPrivacySnapshot::default(),
            &DiscordRtcLogState::default(),
            &DiscordUiaState::default(),
            (false, false),
            &mut cached_start,
            1_200,
        );
        assert!(ended.call.is_none());
        assert_eq!(cached_start, None);
        assert_eq!(format_call_duration(3665), "1:01:05");
    }

    #[test]
    fn classifies_discord_mute_and_deafen_uia_buttons_in_english_vietnamese_and_filters_noise() {
        assert_eq!(classify_discord_voice_button("Mute"), Some(DiscordVoiceControl::Mute));
        assert_eq!(classify_discord_voice_button("Unmute Microphone"), Some(DiscordVoiceControl::Mute));
        assert_eq!(classify_discord_voice_button("Tắt tiếng"), Some(DiscordVoiceControl::Mute));
        assert_eq!(classify_discord_voice_button("Bật tiếng mic"), Some(DiscordVoiceControl::Mute));

        assert_eq!(classify_discord_voice_button("Deafen"), Some(DiscordVoiceControl::Deafen));
        assert_eq!(classify_discord_voice_button("Undeafen Headphone"), Some(DiscordVoiceControl::Deafen));
        assert_eq!(classify_discord_voice_button("Tắt âm"), Some(DiscordVoiceControl::Deafen));
        assert_eq!(classify_discord_voice_button("Bật tai nghe"), Some(DiscordVoiceControl::Deafen));

        assert_eq!(classify_discord_voice_button("Mute Channel"), None);
        assert_eq!(classify_discord_voice_button("Input Options"), None);
        assert_eq!(classify_discord_voice_button("User Settings"), None);
        assert_eq!(classify_discord_voice_button("Open Soundboard"), None);
    }

    #[test]
    fn selects_bottom_left_positional_fallback_when_locale_unknown() {
        let win_rect = RECT {
            left: 100,
            top: 100,
            right: 1100,
            bottom: 900,
        };
        let candidates = vec![
            // Top-right button should be ignored
            UiaControlCandidate {
                index: 0,
                name: "Unknown Toggle Top".into(),
                rect: RECT { left: 900, top: 130, right: 932, bottom: 162 },
                is_toggle: true,
            },
            // Bottom-left voice dock row: Mute at x=210, Deafen at x=256
            UiaControlCandidate {
                index: 1,
                name: "Botão 1".into(),
                rect: RECT { left: 210, top: 840, right: 242, bottom: 872 },
                is_toggle: true,
            },
            UiaControlCandidate {
                index: 2,
                name: "Botão 2".into(),
                rect: RECT { left: 256, top: 840, right: 288, bottom: 872 },
                is_toggle: true,
            },
        ];
        assert_eq!(pick_voice_controls_from_candidates(win_rect, &candidates), (Some(1), Some(2)));
    }

    #[test]
    fn fuses_uia_mute_and_deafen_two_way_with_discord_app() {
        let obs = DiscordWindowObservation {
            desktop_hwnd: Some(101),
            desktop_exe: Some(r"C:\ProgramData\user\Discord\Discord.exe".into()),
            desktop_title: Some("Discord | #chung | Team".into()),
            ..DiscordWindowObservation::default()
        };
        let wasapi = DiscordWasapiSnapshot {
            desktop_capture_active: true,
            desktop_render_active: true,
            can_control_audio: true,
            mic_muted: false,
            deafened: false,
            ..DiscordWasapiSnapshot::default()
        };
        let uia_muted = DiscordUiaState {
            available: true,
            mic_muted: Some(true),
            deafened: Some(false),
        };
        let mut cached_start = None;
        let state = fuse_discord_signals(
            &obs,
            None,
            None,
            true,
            &wasapi,
            &DiscordPrivacySnapshot::default(),
            &DiscordRtcLogState::default(),
            &uia_muted,
            (false, false),
            &mut cached_start,
            2_000,
        );
        let call = state.call.unwrap();
        assert!(call.mic_muted);
        assert!(!call.deafened);

        let uia_deaf = DiscordUiaState {
            available: true,
            mic_muted: Some(false),
            deafened: Some(true),
        };
        let state_deaf = fuse_discord_signals(
            &obs,
            None,
            None,
            true,
            &wasapi,
            &DiscordPrivacySnapshot::default(),
            &DiscordRtcLogState::default(),
            &uia_deaf,
            (false, false),
            &mut cached_start,
            2_010,
        );
        let call_deaf = state_deaf.call.unwrap();
        assert!(call_deaf.deafened);
        assert!(call_deaf.mic_muted);
    }

    #[test]
    fn rtc_log_cache_skips_reparse_until_metadata_changes() {
        let dir = std::env::temp_dir().join(format!("dockplus_rtc_cache_{}", std::process::id()));
        let logs = dir.join("discord").join("logs");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&logs).unwrap();
        let log_path = logs.join("renderer_js.log");
        let body = "\
[2026-11-27 20:40:01.000] [info]  [RTCConnection(0, default)] Connecting to RTC server wss://c.discord.media:2053/, channel: 999(2)\n\
[2026-11-27 20:40:02.000] [info]  [RTCConnection(0, default)] RTC connection state: RTC_CONNECTING => RTC_CONNECTED\n";
        fs::write(&log_path, body).unwrap();

        let mut cache = DiscordScanCache::default();
        let first = read_discord_rtc_log_in(&dir, &mut cache);
        assert!(first.connected);
        assert!(cache.last_rtc_log_meta.is_some());

        // Inject sentinel into cached_rtc_log while leaving file metadata untouched:
        cache.cached_rtc_log.streaming = true;
        let hit = read_discord_rtc_log_in(&dir, &mut cache);
        assert!(hit.streaming, "unchanged file metadata must return cached state");

        // Changing file length invalidates cache and reparses from disk:
        fs::write(
            &log_path,
            format!("{body}[2026-11-27 20:45:00.000] [info]  [RTCConnection(111, default)] Destroy RTCConnection\n"),
        )
        .unwrap();
        let updated = read_discord_rtc_log_in(&dir, &mut cache);
        assert!(!updated.connected);
        assert!(!updated.streaming);

        let _ = fs::remove_dir_all(&dir);
    }
}
