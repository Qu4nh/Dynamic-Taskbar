use std::collections::HashMap;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::{GUID, PCWSTR, PWSTR, w};
use windows::Win32::Devices::Bluetooth::{
    BLUETOOTH_DEVICE_INFO, BLUETOOTH_DEVICE_SEARCH_PARAMS, BluetoothFindDeviceClose,
    BluetoothFindFirstDevice, BluetoothFindNextDevice,
};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_PropertyW, CM_Get_Device_ID_ListW,
    CM_Get_Device_ID_List_SizeW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROP_TYPE_BYTE};
use windows::Win32::Foundation::{CloseHandle, DEVPROPKEY, ERROR_SUCCESS, FILETIME, HANDLE, STILL_ACTIVE};
use windows::Win32::Media::Audio::{
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_QWORD, REG_SZ, REG_VALUE_TYPE,
    RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK};

const DEVPKEY_BLUETOOTH_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104EA319_6EE2_4701_BD47_8DDBF425BBE5),
    pid: 2,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LockKeyState {
    pub caps_lock: bool,
    pub num_lock: bool,
}

pub fn read_lock_keys() -> LockKeyState {
    unsafe {
        LockKeyState {
            caps_lock: (GetKeyState(i32::from(VK_CAPITAL.0)) & 1) != 0,
            num_lock: (GetKeyState(i32::from(VK_NUMLOCK.0)) & 1) != 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub adapter: String,
}

pub fn extract_endpoint_guid(id: &str) -> Option<&str> {
    let start = id.rfind('{')?;
    let end = id.rfind('}')?;
    if end > start + 2 {
        Some(&id[start..=end])
    } else {
        None
    }
}

fn read_reg_sz(hkey: HKEY, value_name: PCWSTR) -> Option<String> {
    let mut reg_type = REG_VALUE_TYPE::default();
    let mut byte_len = 0u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut reg_type),
            None,
            Some(&mut byte_len),
        )
    };
    if status != ERROR_SUCCESS || reg_type != REG_SZ || byte_len < 2 || byte_len > 2048 {
        return None;
    }
    let word_len = (byte_len as usize).div_ceil(2);
    let mut buf = vec![0u16; word_len];
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut reg_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn read_reg_u64(hkey: HKEY, value_name: PCWSTR) -> Option<u64> {
    let mut data = 0u64;
    let mut len = size_of::<u64>() as u32;
    let mut reg_type = REG_VALUE_TYPE::default();
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut reg_type),
            Some(&mut data as *mut u64 as *mut u8),
            Some(&mut len),
        )
    };
    if status == ERROR_SUCCESS && reg_type == REG_QWORD && len == size_of::<u64>() as u32 {
        Some(data)
    } else {
        None
    }
}

fn default_audio_endpoint_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let pwstr = device.GetId().ok()?;
        let id = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        id
    }
}

fn read_audio_output_details(id: String) -> AudioOutputDevice {
    let mut name = String::new();
    let mut adapter = String::new();
    if let Some(guid) = extract_endpoint_guid(&id) {
        let subkey_str = format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render\{guid}\Properties"
        );
        let wide: Vec<u16> = subkey_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut hkey = HKEY::default();
        if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(wide.as_ptr()), None, KEY_READ, &mut hkey) }
            == ERROR_SUCCESS
        {
            name = read_reg_sz(hkey, w!("{a45c254e-df1c-4efd-8020-67d146a850e0},2"))
                .unwrap_or_default();
            adapter = read_reg_sz(hkey, w!("{b3f8fa53-0004-438e-9003-51a46e139bfc},6"))
                .unwrap_or_default();
            unsafe {
                let _ = RegCloseKey(hkey);
            }
        }
    }

    if name.is_empty() {
        name = if !adapter.is_empty() {
            adapter.clone()
        } else {
            "Audio Output".to_string()
        };
    }

    AudioOutputDevice { id, name, adapter }
}

#[derive(Default)]
pub struct AudioOutputWatcher {
    enumerator: Option<IMMDeviceEnumerator>,
    initialized: bool,
    last_id: Option<String>,
}

impl AudioOutputWatcher {
    pub fn poll_changed(&mut self) -> Option<AudioOutputDevice> {
        let enumerator = if let Some(ref existing) = self.enumerator {
            existing
        } else {
            let created: IMMDeviceEnumerator =
                unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
            self.enumerator.insert(created)
        };
        let Some(id) = default_audio_endpoint_id(enumerator) else {
            self.enumerator = None;
            return None;
        };
        self.record_endpoint_id(id)
    }

    fn record_endpoint_id(&mut self, id: String) -> Option<AudioOutputDevice> {
        if !self.initialized {
            self.initialized = true;
            self.last_id = Some(id);
            return None;
        }
        if self.last_id.as_deref() == Some(id.as_str()) {
            return None;
        }
        self.last_id = Some(id.clone());
        Some(read_audio_output_details(id))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothDeviceStatus {
    pub address: u64,
    pub name: String,
    pub connected: bool,
    pub battery_pct: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BluetoothEvent {
    Connected {
        name: String,
        battery_pct: Option<u8>,
    },
    Disconnected {
        name: String,
    },
}

pub fn format_bt_mac(addr: u64) -> String {
    format!("{addr:012X}")
}

fn query_bt_battery_map(connected_macs: &[String]) -> HashMap<String, u8> {
    let mut out = HashMap::new();
    if connected_macs.is_empty() {
        return out;
    }

    unsafe {
        let mut list_len = 0u32;
        if CM_Get_Device_ID_List_SizeW(
            &mut list_len,
            PCWSTR::null(),
            CM_GETIDLIST_FILTER_PRESENT,
        ) != CR_SUCCESS
            || list_len <= 1
        {
            return out;
        }

        let mut buf = vec![0u16; list_len as usize];
        if CM_Get_Device_ID_ListW(PCWSTR::null(), &mut buf, CM_GETIDLIST_FILTER_PRESENT)
            != CR_SUCCESS
        {
            return out;
        }

        let mut start = 0usize;
        while start < buf.len() {
            let rel_end = buf[start..].iter().position(|&c| c == 0).unwrap_or(0);
            if rel_end == 0 {
                break;
            }
            let slice = &buf[start..start + rel_end];
            start += rel_end + 1;

            let id = String::from_utf16_lossy(slice);
            let upper = id.to_ascii_uppercase();
            if !(upper.starts_with(r"BTHENUM\")
                || upper.starts_with(r"BTHLEDEVICE\")
                || upper.starts_with(r"BTHLE\"))
            {
                continue;
            }
            let Some(mac) = connected_macs.iter().find(|m| upper.contains(m.as_str())) else {
                continue;
            };
            if out.contains_key(mac) {
                continue;
            }

            let mut wide_id: Vec<u16> = slice.to_vec();
            wide_id.push(0);
            let mut devinst = 0u32;
            if CM_Locate_DevNodeW(
                &mut devinst,
                PCWSTR(wide_id.as_ptr()),
                CM_LOCATE_DEVNODE_NORMAL,
            ) != CR_SUCCESS
            {
                continue;
            }

            let mut prop_type = DEVPROPTYPE::default();
            let mut val_buf = [0u8; 8];
            let mut val_size = val_buf.len() as u32;
            if CM_Get_DevNode_PropertyW(
                devinst,
                &DEVPKEY_BLUETOOTH_BATTERY,
                &mut prop_type,
                Some(val_buf.as_mut_ptr()),
                &mut val_size,
                0,
            ) == CR_SUCCESS
                && prop_type == DEVPROP_TYPE_BYTE
                && val_size >= 1
                && val_buf[0] <= 100
            {
                out.insert(mac.clone(), val_buf[0]);
            }
        }
    }

    out
}

fn scan_bluetooth_devices_basic() -> Vec<BluetoothDeviceStatus> {
    let mut devices = Vec::new();
    let params = BLUETOOTH_DEVICE_SEARCH_PARAMS {
        dwSize: size_of::<BLUETOOTH_DEVICE_SEARCH_PARAMS>() as u32,
        fReturnAuthenticated: true.into(),
        fReturnRemembered: true.into(),
        fReturnUnknown: false.into(),
        fReturnConnected: true.into(),
        fIssueInquiry: false.into(),
        cTimeoutMultiplier: 0,
        hRadio: HANDLE::default(),
    };
    let mut info = BLUETOOTH_DEVICE_INFO {
        dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
        ..Default::default()
    };

    unsafe {
        let Ok(hfind) = BluetoothFindFirstDevice(&params, &mut info) else {
            return devices;
        };
        loop {
            let name_len = info
                .szName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szName.len());
            let name = String::from_utf16_lossy(&info.szName[..name_len])
                .trim()
                .to_string();
            let addr = info.Address.Anonymous.ullLong;
            let connected = info.fConnected.as_bool();
            if addr != 0 {
                devices.push(BluetoothDeviceStatus {
                    address: addr,
                    name: if name.is_empty() {
                        "Bluetooth Device".to_string()
                    } else {
                        name
                    },
                    connected,
                    battery_pct: None,
                });
            }
            info = BLUETOOTH_DEVICE_INFO {
                dwSize: size_of::<BLUETOOTH_DEVICE_INFO>() as u32,
                ..Default::default()
            };
            if BluetoothFindNextDevice(hfind, &mut info).is_err() {
                break;
            }
        }
        let _ = BluetoothFindDeviceClose(hfind);
    }

    devices
}

#[derive(Default)]
pub struct BluetoothWatcher {
    initialized: bool,
    prev: HashMap<u64, BluetoothDeviceStatus>,
    last_poll: Option<Instant>,
}

impl BluetoothWatcher {
    pub fn poll(&mut self) -> Vec<BluetoothEvent> {
        let now = Instant::now();
        if self
            .last_poll
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(5000))
        {
            return Vec::new();
        }
        self.last_poll = Some(now);
        let mut current = scan_bluetooth_devices_basic();
        if self.initialized {
            let newly_connected_macs: Vec<String> = current
                .iter()
                .filter(|d| d.connected && self.prev.get(&d.address).is_none_or(|p| !p.connected))
                .map(|d| format_bt_mac(d.address))
                .collect();
            if !newly_connected_macs.is_empty() {
                let batteries = query_bt_battery_map(&newly_connected_macs);
                for dev in &mut current {
                    if dev.connected
                        && self.prev.get(&dev.address).is_none_or(|p| !p.connected)
                    {
                        let mac = format_bt_mac(dev.address);
                        dev.battery_pct = batteries.get(&mac).copied();
                    }
                }
            }
        }
        self.diff_devices(current)
    }

    pub(crate) fn diff_devices(&mut self, current: Vec<BluetoothDeviceStatus>) -> Vec<BluetoothEvent> {
        if !self.initialized {
            self.initialized = true;
            self.prev = current.into_iter().map(|d| (d.address, d)).collect();
            return Vec::new();
        }

        let mut events = Vec::new();
        for dev in &current {
            if dev.connected && self.prev.get(&dev.address).is_none_or(|p| !p.connected) {
                events.push(BluetoothEvent::Connected {
                    name: dev.name.clone(),
                    battery_pct: dev.battery_pct,
                });
            }
        }

        for (addr, prev_dev) in &self.prev {
            if prev_dev.connected
                && !current
                    .iter()
                    .any(|d| d.address == *addr && d.connected)
            {
                events.push(BluetoothEvent::Disconnected {
                    name: prev_dev.name.clone(),
                });
            }
        }

        self.prev = current.into_iter().map(|d| (d.address, d)).collect();
        events
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivacyState {
    pub camera_app: Option<String>,
    pub mic_app: Option<String>,
}

pub fn format_consent_app_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "App".to_string();
    }

    let segment = if trimmed.contains('#') {
        trimmed.rsplit('#').next().unwrap_or(trimmed)
    } else if let Some(pkg) = trimmed.split('_').next().filter(|_| trimmed.contains('_')) {
        pkg.rsplit('.').next().unwrap_or(pkg)
    } else {
        trimmed
    };

    let stem = segment
        .strip_suffix(".exe")
        .or_else(|| segment.strip_suffix(".EXE"))
        .unwrap_or(segment);
    let lower = stem.to_ascii_lowercase();

    match lower.as_str() {
        "obs64" | "obs32" | "obs" => "OBS".to_string(),
        "chrome" => "Chrome".to_string(),
        "msedge" => "Edge".to_string(),
        "firefox" => "Firefox".to_string(),
        "brave" => "Brave".to_string(),
        "discord" | "discordptb" | "discordcanary" => "Discord".to_string(),
        "vesktop" => "Vesktop".to_string(),
        "zoom" => "Zoom".to_string(),
        "ms-teams" | "msteams" | "teams" => "Teams".to_string(),
        "windowscamera" => "Camera".to_string(),
        "soundrec" | "soundrecorder" => "Sound Recorder".to_string(),
        "code" => "VS Code".to_string(),
        "windowsterminal" => "Terminal".to_string(),
        _ => {
            let mut chars = stem.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => "App".to_string(),
            }
        }
    }
}

fn process_ids_by_exe() -> HashMap<String, Vec<u32>> {
    let mut processes = HashMap::<String, Vec<u32>>::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return processes;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut result = Process32FirstW(snapshot, &mut entry);
        while result.is_ok() {
            let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase();
            processes.entry(name).or_default().push(entry.th32ProcessID);
            result = Process32NextW(snapshot, &mut entry);
        }
        let _ = CloseHandle(snapshot);
    }
    processes
}

fn consent_process_matches(entry: &str, usage_start: u64, pid: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut path = [0u16; 1024];
        let mut path_len = path.len() as u32;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let mut exit_code = 0;
        let matched = QueryFullProcessImageNameW(
            process, PROCESS_NAME_WIN32, PWSTR(path.as_mut_ptr()), &mut path_len,
        ).is_ok()
            && GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user).is_ok()
            && GetExitCodeProcess(process, &mut exit_code).is_ok()
            && exit_code == STILL_ACTIVE.0 as u32
            && ((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime)) <= usage_start
            && String::from_utf16_lossy(&path[..path_len as usize]).replace('\\', "#").to_lowercase() == entry;
        let _ = CloseHandle(process);
        matched
    }
}

fn scan_consent_active_in_key(
    store_subkey: PCWSTR,
    desktop_processes: Option<&mut Option<HashMap<String, Vec<u32>>>>,
) -> Option<(String, u64)> {
    let mut root = HKEY::default();
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, store_subkey, None, KEY_READ, &mut root) }
        != ERROR_SUCCESS
    {
        return None;
    }

    let mut best: Option<(String, u64)> = None;
    let mut desktop_processes = desktop_processes;
    let mut index = 0u32;
    let mut name_buf = [0u16; 512];

    loop {
        let mut name_len = name_buf.len() as u32;
        let res = unsafe {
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
        if res != ERROR_SUCCESS {
            break;
        }
        let sub_slice = &name_buf[..name_len as usize];
        let sub_name = String::from_utf16_lossy(sub_slice);
        let lower = sub_name.to_ascii_lowercase();
        if lower == "nonpackaged"
            || lower.contains("dynamic-taskbar")
            || lower.contains("dynamic_taskbar")
        {
            continue;
        }

        let mut wide_sub: Vec<u16> = sub_slice.to_vec();
        wide_sub.push(0);
        let mut child = HKEY::default();
        if unsafe {
            RegOpenKeyExW(root, PCWSTR(wide_sub.as_ptr()), None, KEY_READ, &mut child)
        } != ERROR_SUCCESS
        {
            continue;
        }
        let start_ft = read_reg_u64(child, w!("LastUsedTimeStart")).unwrap_or(0);
        let stop_ft = read_reg_u64(child, w!("LastUsedTimeStop"));
        unsafe {
            let _ = RegCloseKey(child);
        }

        if start_ft == 0 || stop_ft != Some(0) || best.as_ref().is_some_and(|(_, t)| start_ft <= *t) {
            continue;
        }
        // Windows can leave an open desktop consent record after the owning process exits.
        if let Some(processes) = desktop_processes.as_deref_mut() {
            let name = lower.rsplit('#').next().unwrap_or(&lower);
            let ids = processes.get_or_insert_with(process_ids_by_exe).get(name);
            if !ids.is_some_and(|ids| ids.iter().any(|&pid| consent_process_matches(&lower, start_ft, pid))) {
                continue;
            }
        }
        best = Some((format_consent_app_name(&sub_name), start_ft));
    }

    unsafe {
        let _ = RegCloseKey(root);
    }
    best
}

fn scan_consent_category(
    packaged_key: PCWSTR,
    nonpackaged_key: PCWSTR,
    processes: &mut Option<HashMap<String, Vec<u32>>>,
) -> Option<String> {
    let a = scan_consent_active_in_key(nonpackaged_key, Some(processes));
    let b = scan_consent_active_in_key(packaged_key, None);
    match (a, b) {
        (Some((na, ta)), Some((nb, tb))) => Some(if ta >= tb { na } else { nb }),
        (Some((n, _)), None) | (None, Some((n, _))) => Some(n),
        (None, None) => None,
    }
}

pub fn scan_privacy_state() -> PrivacyState {
    let mut processes = None;
    let camera_app = scan_consent_category(
        w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam"),
        w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\webcam\NonPackaged"),
        &mut processes,
    );
    let mic_app = scan_consent_category(
        w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone"),
        w!(r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged"),
        &mut processes,
    );
    PrivacyState {
        camera_app,
        mic_app,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_audio_endpoint_guid_from_mmdevice_id() {
        let id = "{0.0.0.00000000}.{2a9f4b10-1234-4567-89ab-cdef01234567}";
        assert_eq!(
            extract_endpoint_guid(id),
            Some("{2a9f4b10-1234-4567-89ab-cdef01234567}")
        );
        assert_eq!(extract_endpoint_guid("no-braces"), None);
    }

    #[test]
    fn consent_process_rejects_stale_usage_and_executables_with_the_same_name() {
        let path = std::env::current_exe().unwrap();
        let key = path.to_string_lossy().replace('\\', "#").to_lowercase();
        let name = path.file_name().unwrap().to_string_lossy().to_lowercase();
        let pid = std::process::id();
        assert!(process_ids_by_exe().get(&name).unwrap().contains(&pid));
        assert!(consent_process_matches(&key, u64::MAX, pid));
        assert!(!consent_process_matches(&key, 1, pid));
        let different_path = format!("c:#other#{name}");
        assert!(!consent_process_matches(&different_path, u64::MAX, pid));
    }

    #[test]
    fn formats_consent_store_subkeys_cleanly() {
        assert_eq!(
            format_consent_app_name("C:#Program Files#OBS#bin#64bit#obs64.exe"),
            "OBS"
        );
        assert_eq!(
            format_consent_app_name("C:#Program Files#Google#Chrome#Application#chrome.exe"),
            "Chrome"
        );
        assert_eq!(
            format_consent_app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe"),
            "Camera"
        );
        assert_eq!(
            format_consent_app_name("C:#Users#me#AppData#Local#Discord#app-1.0#Discord.exe"),
            "Discord"
        );
    }

    #[test]
    fn bluetooth_watcher_suppresses_baseline_and_emits_connect_disconnect_diffs() {
        let mut watcher = BluetoothWatcher::default();
        let dev = |address, name: &str, connected, battery_pct| BluetoothDeviceStatus {
            address,
            name: name.into(),
            connected,
            battery_pct,
        };

        // First baseline poll emits nothing even for already-connected devices
        let first = watcher.diff_devices(vec![dev(0x112233445566, "Sony WH-1000XM5", true, Some(80))]);
        assert!(first.is_empty());

        // Second device connects with battery reading
        let second = watcher.diff_devices(vec![
            dev(0x112233445566, "Sony WH-1000XM5", true, Some(80)),
            dev(0xAABBCCDDEEFF, "AirPods Pro", true, Some(92)),
        ]);
        assert_eq!(
            second,
            vec![BluetoothEvent::Connected {
                name: "AirPods Pro".into(),
                battery_pct: Some(92),
            }]
        );

        // First device disconnects
        let third = watcher.diff_devices(vec![
            dev(0x112233445566, "Sony WH-1000XM5", false, None),
            dev(0xAABBCCDDEEFF, "AirPods Pro", true, Some(90)),
        ]);
        assert_eq!(
            third,
            vec![BluetoothEvent::Disconnected {
                name: "Sony WH-1000XM5".into(),
            }]
        );
        assert_eq!(format_bt_mac(0x001122334455), "001122334455");
    }

    #[test]
    fn audio_output_watcher_skips_baseline_and_unchanged_ids() {
        let mut watcher = AudioOutputWatcher::default();
        assert!(watcher.record_endpoint_id("ep-1".into()).is_none());
        assert!(watcher.record_endpoint_id("ep-1".into()).is_none());
        let changed = watcher.record_endpoint_id("ep-2".into());
        assert_eq!(changed.as_ref().map(|d| d.id.as_str()), Some("ep-2"));
        assert!(watcher.record_endpoint_id("ep-2".into()).is_none());
    }
}
