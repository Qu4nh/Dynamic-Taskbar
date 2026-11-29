use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_EXCLUDED_FROM_PEEK,
    DWMWA_NCRENDERING_POLICY, DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromPoint,
    MonitorFromWindow, MONITORINFO, MONITORINFOEXW, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation, TreeScope_Descendants};
use windows::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, SHQueryUserNotificationState, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP,
    ABM_GETSTATE, ABM_GETTASKBARPOS, ABS_AUTOHIDE, APPBARDATA, QUNS_BUSY,
    QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetSystemMetrics, GetWindowLongW, GetWindowRect, IsWindowVisible, SetWindowLongW,
    SetWindowPos, GWL_EXSTYLE, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

use crate::config::AppConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TaskbarEdge {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
}

impl TaskbarEdge {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bottom => "Bottom",
            Self::Top => "Top",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PanelDirection {
    #[default]
    UpFromBottom,
    DownFromTop,
    RightFromLeft,
    LeftFromRight,
    FloatingUp,
    FloatingDown,
}

impl PanelDirection {
    pub fn is_vertical_taskbar(self) -> bool {
        matches!(self, Self::RightFromLeft | Self::LeftFromRight)
    }

    pub fn is_floating(self) -> bool {
        matches!(self, Self::FloatingUp | Self::FloatingDown)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskbarGap {
    pub taskbar_left: i32,
    pub taskbar_top: i32,
    pub taskbar_right: i32,
    pub taskbar_bottom: i32,
    pub gap_left: i32,
    pub gap_right: i32,
    pub dpi_scale: f64,
    pub detected_via_uia: bool,
    #[serde(default)]
    pub edge: TaskbarEdge,
    #[serde(default)]
    pub auto_hide: bool,
    #[serde(default)]
    pub taskbar_hidden: bool,
    #[serde(default)]
    pub widgets_present: bool,
    #[serde(default)]
    pub right_gap_left: i32,
    #[serde(default)]
    pub right_gap_right: i32,
    #[serde(default)]
    pub vertical_gap_top: i32,
    #[serde(default)]
    pub vertical_gap_bottom: i32,
    #[serde(default)]
    pub monitor_left: i32,
    #[serde(default)]
    pub monitor_top: i32,
    #[serde(default)]
    pub monitor_right: i32,
    #[serde(default)]
    pub monitor_bottom: i32,
}

impl Default for TaskbarGap {
    fn default() -> Self {
        Self {
            taskbar_left: 0,
            taskbar_top: 1392,
            taskbar_right: 2560,
            taskbar_bottom: 1440,
            gap_left: 170,
            gap_right: 920,
            dpi_scale: 1.0,
            detected_via_uia: false,
            edge: TaskbarEdge::Bottom,
            auto_hide: false,
            taskbar_hidden: false,
            widgets_present: true,
            right_gap_left: 1640,
            right_gap_right: 2240,
            vertical_gap_top: 460,
            vertical_gap_bottom: 920,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 2560,
            monitor_bottom: 1440,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DockWindowBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// Logical px offset of the collapsed pill center relative to the window left edge.
    pub pill_center_in_window_x: f64,
    /// Logical px offset of the collapsed pill center relative to the window top edge.
    #[serde(default)]
    pub pill_center_in_window_y: f64,
    /// Logical px width of the collapsed pill inside the gap/taskbar.
    pub pill_width_logical: f64,
    /// Logical px height of the collapsed pill inside the gap/taskbar.
    #[serde(default)]
    pub pill_height_logical: f64,
    /// Logical px inset from outer edge so collapsed pill sits centered inside taskbar strip.
    pub bottom_inset_logical: f64,
    /// Logical px thickness of the taskbar (height for Bottom/Top, width for Left/Right) or floating strip.
    pub taskbar_height_logical: f64,
    /// Direction the expanded panel and compact alert open toward.
    #[serde(default)]
    pub direction: PanelDirection,
}

pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn detect_display_mode(hwnd_raw: isize) -> (u32, u32, u32) {
    unsafe {
        let hmon = if hwnd_raw != 0 {
            MonitorFromWindow(HWND(hwnd_raw as *mut _), MONITOR_DEFAULTTOPRIMARY)
        } else {
            MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY)
        };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        let mut devmode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = if GetMonitorInfoW(hmon, std::ptr::addr_of_mut!(info).cast::<MONITORINFO>()).as_bool() {
            EnumDisplaySettingsW(PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut devmode)
                .as_bool()
        } else {
            false
        };
        let ok = ok || EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut devmode).as_bool();
        if ok {
            let hz = if (24..=500).contains(&devmode.dmDisplayFrequency) {
                devmode.dmDisplayFrequency
            } else {
                60
            };
            (devmode.dmPelsWidth, devmode.dmPelsHeight, hz)
        } else {
            (0, 0, 60)
        }
    }
}

pub fn detect_display_refresh_hz(hwnd_raw: isize) -> u32 {
    detect_display_mode(hwnd_raw).2
}

pub fn read_windows_widgets_enabled() -> Option<bool> {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
    let value_name = w!("TaskbarDa");
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, None, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut data: u32 = 0;
        let mut data_len = std::mem::size_of::<u32>() as u32;
        let mut reg_type = REG_VALUE_TYPE::default();
        let res = RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut reg_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut data_len),
        );
        let _ = RegCloseKey(hkey);
        if res.is_ok() && reg_type == REG_DWORD && data_len == 4 {
            Some(data != 0)
        } else {
            None
        }
    }
}

pub fn primary_monitor_fallback_gap() -> TaskbarGap {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (left, top, right, bottom) = unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            (
                mi.rcMonitor.left,
                mi.rcMonitor.top,
                mi.rcMonitor.right,
                mi.rcMonitor.bottom,
            )
        } else {
            (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        }
    };
    let screen_w = (right - left).max(1280);
    let screen_h = (bottom - top).max(720);
    let taskbar_h = 48;
    let taskbar_top = (bottom - taskbar_h).max(top);
    let widgets_present = read_windows_widgets_enabled().unwrap_or(true);
    let gap_left = if widgets_present { left + 170 } else { left + 12 };
    let gap_right = (left + (screen_w as f64 * 0.38) as i32).max(gap_left + 260);
    let right_gap_left = left + (screen_w as f64 * 0.64) as i32;
    let right_gap_right = (right - 240).max(right_gap_left + 160);
    TaskbarGap {
        taskbar_left: left,
        taskbar_top,
        taskbar_right: right,
        taskbar_bottom: bottom,
        gap_left,
        gap_right,
        dpi_scale: 1.0,
        detected_via_uia: false,
        edge: TaskbarEdge::Bottom,
        auto_hide: false,
        taskbar_hidden: false,
        widgets_present,
        right_gap_left,
        right_gap_right,
        vertical_gap_top: top + (screen_h as f64 * 0.40) as i32,
        vertical_gap_bottom: (bottom - 160).max(top + 520),
        monitor_left: left,
        monitor_top: top,
        monitor_right: right,
        monitor_bottom: bottom,
    }
}

fn monitor_rect_for_hwnd(hwnd: HWND) -> RECT {
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN),
                bottom: GetSystemMetrics(SM_CYSCREEN),
            }
        }
    }
}

fn query_appbar_info(hwnd: HWND) -> (Option<TaskbarEdge>, bool) {
    unsafe {
        let mut state_abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            ..Default::default()
        };
        let state = SHAppBarMessage(ABM_GETSTATE, &mut state_abd);
        let auto_hide = (state & ABS_AUTOHIDE as usize) != 0;

        let mut pos_abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            ..Default::default()
        };
        let edge = if SHAppBarMessage(ABM_GETTASKBARPOS, &mut pos_abd) != 0 {
            match pos_abd.uEdge {
                ABE_LEFT => Some(TaskbarEdge::Left),
                ABE_TOP => Some(TaskbarEdge::Top),
                ABE_RIGHT => Some(TaskbarEdge::Right),
                ABE_BOTTOM => Some(TaskbarEdge::Bottom),
                _ => None,
            }
        } else {
            None
        };
        (edge, auto_hide)
    }
}

pub fn infer_taskbar_edge(tb_rect: RECT, mon: RECT, appbar_edge: Option<TaskbarEdge>) -> TaskbarEdge {
    let tb_w = (tb_rect.right - tb_rect.left).abs();
    let tb_h = (tb_rect.bottom - tb_rect.top).abs();

    if tb_w > tb_h * 2 {
        let dist_top = (tb_rect.top - mon.top).abs() + (tb_rect.bottom - mon.top).abs();
        let dist_bottom = (tb_rect.bottom - mon.bottom).abs() + (tb_rect.top - mon.bottom).abs();
        if dist_top < dist_bottom {
            return TaskbarEdge::Top;
        }
        return TaskbarEdge::Bottom;
    }

    if tb_h > tb_w * 2 {
        let dist_left = (tb_rect.left - mon.left).abs() + (tb_rect.right - mon.left).abs();
        let dist_right = (tb_rect.right - mon.right).abs() + (tb_rect.left - mon.right).abs();
        if dist_left < dist_right {
            return TaskbarEdge::Left;
        }
        return TaskbarEdge::Right;
    }

    appbar_edge.unwrap_or(TaskbarEdge::Bottom)
}

pub fn is_taskbar_rect_hidden(
    tb_rect: RECT,
    mon: RECT,
    edge: TaskbarEdge,
    window_visible: bool,
    auto_hide: bool,
) -> bool {
    if !window_visible {
        return true;
    }
    let vis_w = (tb_rect.right.min(mon.right) - tb_rect.left.max(mon.left)).max(0);
    let vis_h = (tb_rect.bottom.min(mon.bottom) - tb_rect.top.max(mon.top)).max(0);
    match edge {
        TaskbarEdge::Bottom | TaskbarEdge::Top => vis_h <= 6 || (auto_hide && vis_h < 18),
        TaskbarEdge::Left | TaskbarEdge::Right => vis_w <= 6 || (auto_hide && vis_w < 18),
    }
}

fn taskbar_dimensions_valid(tb_rect: RECT, edge: TaskbarEdge, taskbar_hidden: bool) -> bool {
    if taskbar_hidden {
        return true;
    }
    let tb_w = tb_rect.right - tb_rect.left;
    let tb_h = tb_rect.bottom - tb_rect.top;
    match edge {
        TaskbarEdge::Bottom | TaskbarEdge::Top => tb_w >= 200 && tb_h >= 12,
        TaskbarEdge::Left | TaskbarEdge::Right => tb_h >= 200 && tb_w >= 12,
    }
}

pub struct TaskbarUiaWatcher {
    uia: Option<IUIAutomation>,
    last_rect: RECT,
    last_dpi: u32,
    last_edge: TaskbarEdge,
    last_auto_hide: bool,
    last_hidden: bool,
    last_uia_at: Option<Instant>,
    cached_gap: Option<TaskbarGap>,
}

impl TaskbarUiaWatcher {
    pub fn new() -> Self {
        Self {
            uia: unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() },
            last_rect: RECT::default(),
            last_dpi: 0,
            last_edge: TaskbarEdge::Bottom,
            last_auto_hide: false,
            last_hidden: false,
            last_uia_at: None,
            cached_gap: None,
        }
    }

    pub fn poll_gap(&mut self) -> TaskbarGap {
        let fallback = primary_monitor_fallback_gap();
        let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.unwrap_or_default();
        if hwnd.0.is_null() {
            self.cached_gap = None;
            return fallback;
        }

        let mut tb_rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut tb_rect) }.is_err() {
            self.cached_gap = None;
            return fallback;
        }
        let mon = monitor_rect_for_hwnd(hwnd);
        let (appbar_edge, auto_hide) = query_appbar_info(hwnd);
        let edge = infer_taskbar_edge(tb_rect, mon, appbar_edge);
        let window_visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        let taskbar_hidden = is_taskbar_rect_hidden(tb_rect, mon, edge, window_visible, auto_hide);
        if !taskbar_dimensions_valid(tb_rect, edge, taskbar_hidden) {
            self.cached_gap = None;
            return fallback;
        }

        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let unchanged = tb_rect == self.last_rect
            && dpi == self.last_dpi
            && edge == self.last_edge
            && auto_hide == self.last_auto_hide
            && taskbar_hidden == self.last_hidden;
        let skip_periodic_uia = taskbar_hidden;
        let fresh = skip_periodic_uia
            || self
                .last_uia_at
                .is_some_and(|t| t.elapsed() < Duration::from_secs(4));
        if unchanged && fresh {
            if let Some(gap) = &self.cached_gap {
                return gap.clone();
            }
        }

        if self.uia.is_none() && !taskbar_hidden {
            self.uia = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() };
        }
        let prev_same_edge = self.cached_gap.as_ref().filter(|g| g.edge == edge);
        let gap = detect_taskbar_gap_with_uia(
            self.uia.as_ref(),
            hwnd,
            &tb_rect,
            &mon,
            dpi,
            edge,
            auto_hide,
            taskbar_hidden,
            prev_same_edge,
        );
        self.last_rect = tb_rect;
        self.last_dpi = dpi;
        self.last_edge = edge;
        self.last_auto_hide = auto_hide;
        self.last_hidden = taskbar_hidden;
        if !taskbar_hidden {
            self.last_uia_at = Some(Instant::now());
        }
        self.cached_gap = Some(gap.clone());
        gap
    }
}

/// Queries `Shell_TrayWnd` and uses UI Automation to measure the left/right taskbar gaps
/// or vertical gap. Should be called from a COM STA thread or helper.
pub fn detect_taskbar_gap_sta() -> TaskbarGap {
    let fallback = primary_monitor_fallback_gap();
    let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.unwrap_or_default();
    if hwnd.0.is_null() {
        return fallback;
    }

    let mut tb_rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut tb_rect) }.is_err() {
        return fallback;
    }
    let mon = monitor_rect_for_hwnd(hwnd);
    let (appbar_edge, auto_hide) = query_appbar_info(hwnd);
    let edge = infer_taskbar_edge(tb_rect, mon, appbar_edge);
    let window_visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let taskbar_hidden = is_taskbar_rect_hidden(tb_rect, mon, edge, window_visible, auto_hide);
    if !taskbar_dimensions_valid(tb_rect, edge, taskbar_hidden) {
        return fallback;
    }

    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let uia: Option<IUIAutomation> = if !taskbar_hidden {
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok() }
    } else {
        None
    };
    detect_taskbar_gap_with_uia(
        uia.as_ref(),
        hwnd,
        &tb_rect,
        &mon,
        dpi,
        edge,
        auto_hide,
        taskbar_hidden,
        None,
    )
}

#[derive(Debug, Clone, Copy)]
struct UiaHorizontalAnchors {
    widgets_present: bool,
    widgets_right: i32,
    start_left: i32,
    apps_right: i32,
    tray_left: i32,
}

#[allow(clippy::too_many_arguments)]
fn detect_taskbar_gap_with_uia(
    uia: Option<&IUIAutomation>,
    hwnd: HWND,
    tb_rect: &RECT,
    mon: &RECT,
    dpi: u32,
    edge: TaskbarEdge,
    auto_hide: bool,
    taskbar_hidden: bool,
    prev_same_edge: Option<&TaskbarGap>,
) -> TaskbarGap {
    let scale = if dpi > 0 { dpi as f64 / 96.0 } else { 1.0 };
    let mon_w = (mon.right - mon.left).max(tb_rect.right - tb_rect.left).max(400);
    let tb_h = (tb_rect.bottom - tb_rect.top).max(400);

    let default_widgets_present = prev_same_edge
        .map(|p| p.widgets_present)
        .unwrap_or_else(|| read_windows_widgets_enabled().unwrap_or(true));
    let mut widgets_present = default_widgets_present;

    let mut right_gap_left = prev_same_edge
        .filter(|_| taskbar_hidden)
        .map_or(mon.left + ((mon_w as f64 * 0.64) as i32), |p| p.right_gap_left);
    let mut right_gap_right = prev_same_edge
        .filter(|_| taskbar_hidden)
        .map_or((mon.right - (240.0 * scale) as i32).max(right_gap_left + 160), |p| p.right_gap_right);

    let mut vertical_gap_top = prev_same_edge
        .filter(|_| taskbar_hidden)
        .map_or(tb_rect.top + ((tb_h as f64 * 0.42) as i32), |p| p.vertical_gap_top);
    let mut vertical_gap_bottom = prev_same_edge
        .filter(|_| taskbar_hidden)
        .map_or(
            (tb_rect.bottom - (150.0 * scale) as i32).max(vertical_gap_top + (120.0 * scale) as i32),
            |p| p.vertical_gap_bottom,
        );

    let (mut gap_left, mut gap_right, mut detected_via_uia) = match edge {
        TaskbarEdge::Bottom | TaskbarEdge::Top => {
            if let Some(prev) = prev_same_edge.filter(|_| taskbar_hidden) {
                (prev.gap_left, prev.gap_right, prev.detected_via_uia)
            } else {
                let left = mon.left + (14.0 * scale) as i32;
                let right = mon.left + ((mon_w as f64 * 0.38) as i32);
                (left, right.max(left + 200), false)
            }
        }
        TaskbarEdge::Left | TaskbarEdge::Right => {
            let left = mon.left + ((mon_w as f64 * 0.64) as i32);
            let right = (mon.right - (240.0 * scale) as i32).max(left + 160);
            if let Some(prev) = prev_same_edge.filter(|_| taskbar_hidden) {
                (prev.gap_left, prev.gap_right, prev.detected_via_uia)
            } else {
                (left, right, false)
            }
        }
    };

    if !taskbar_hidden {
        if let Some(uia) = uia {
            let pad = (10.0 * scale).round() as i32;
            match edge {
                TaskbarEdge::Bottom | TaskbarEdge::Top => {
                    if let Some(anchors) = query_uia_taskbar_anchors(uia, hwnd, tb_rect, scale) {
                        widgets_present = anchors.widgets_present;
                        let candidate_left = anchors.widgets_right + pad;
                        let candidate_right = anchors.start_left - pad;
                        if candidate_right - candidate_left >= (140.0 * scale) as i32 {
                            gap_left = candidate_left;
                            gap_right = candidate_right;
                            detected_via_uia = true;
                        }
                        let right_cand_l = anchors.apps_right + pad;
                        let right_cand_r = anchors.tray_left - pad;
                        if right_cand_r - right_cand_l >= (120.0 * scale) as i32 {
                            right_gap_left = right_cand_l;
                            right_gap_right = right_cand_r;
                            detected_via_uia = true;
                        }
                    }
                }
                TaskbarEdge::Left | TaskbarEdge::Right => {
                    if let Some((v_top, v_bot)) = query_uia_vertical_gap(uia, hwnd, tb_rect, scale) {
                        vertical_gap_top = v_top;
                        vertical_gap_bottom = v_bot;
                        detected_via_uia = true;
                    }
                }
            }
        }
    }

    TaskbarGap {
        taskbar_left: tb_rect.left,
        taskbar_top: tb_rect.top,
        taskbar_right: tb_rect.right,
        taskbar_bottom: tb_rect.bottom,
        gap_left,
        gap_right,
        dpi_scale: scale,
        detected_via_uia,
        edge,
        auto_hide,
        taskbar_hidden,
        widgets_present,
        right_gap_left,
        right_gap_right,
        vertical_gap_top,
        vertical_gap_bottom,
        monitor_left: mon.left,
        monitor_top: mon.top,
        monitor_right: mon.right,
        monitor_bottom: mon.bottom,
    }
}

/// Runs `detect_taskbar_gap_sta` on an isolated COM STA thread when called from the main UI thread.
pub fn detect_taskbar_gap_once() -> TaskbarGap {
    std::thread::spawn(|| {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let gap = detect_taskbar_gap_sta();
        unsafe {
            CoUninitialize();
        }
        gap
    })
    .join()
    .unwrap_or_else(|_| primary_monitor_fallback_gap())
}

fn query_uia_taskbar_anchors(
    uia: &IUIAutomation,
    tray_hwnd: HWND,
    tb_rect: &RECT,
    scale: f64,
) -> Option<UiaHorizontalAnchors> {
    unsafe {
        let root = uia.ElementFromHandle(tray_hwnd).ok()?;
        let cond = uia.CreateTrueCondition().ok()?;
        let elements = root.FindAll(TreeScope_Descendants, &cond).ok()?;
        let count = elements.Length().ok()?;

        let mut start_left: Option<i32> = None;
        let mut widgets_right: Option<i32> = None;
        let mut left_candidates: Vec<i32> = Vec::new();
        let mut center_left_candidates: Vec<i32> = Vec::new();
        let mut apps_right_candidates: Vec<i32> = Vec::new();
        let mut tray_left_candidates: Vec<i32> = Vec::new();

        let tb_mid = tb_rect.left + (tb_rect.right - tb_rect.left) / 2;

        for i in 0..count {
            let Ok(el) = elements.GetElement(i) else {
                continue;
            };
            let aid = el
                .CurrentAutomationId()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let Ok(r) = el.CurrentBoundingRectangle() else {
                continue;
            };
            if r.right <= r.left || r.bottom <= r.top {
                continue;
            }
            // Ignore container elements spanning most of the taskbar
            let width = r.right - r.left;
            if width > ((tb_rect.right - tb_rect.left) * 2) / 3 {
                continue;
            }

            if aid == "StartButton" {
                start_left = Some(r.left);
                apps_right_candidates.push(r.right);
            } else if aid == "WidgetsButton" {
                widgets_right = Some(r.right);
            } else if aid == "SearchButton"
                || aid == "TaskViewButton"
                || aid == "TaskbarFrame"
                || aid.starts_with("Appid:")
            {
                if r.left > tb_rect.left + (220.0 * scale) as i32
                    && r.left < tb_mid + (200.0 * scale) as i32
                {
                    center_left_candidates.push(r.left);
                }
                if r.right < tb_rect.right - (140.0 * scale) as i32 {
                    apps_right_candidates.push(r.right);
                }
            } else if aid.contains("SystemTray")
                || aid.contains("NotifyIcon")
                || aid.contains("ControlCenter")
                || aid.contains("QuickSettings")
                || aid.contains("Clock")
                || aid.contains("Notification")
                || aid.contains("Chevron")
                || aid.contains("InputIndicator")
                || aid.contains("ShowDesktop")
            {
                if r.left > tb_mid {
                    tray_left_candidates.push(r.left);
                }
            } else if r.left >= tb_rect.left
                && r.right < tb_rect.left + (260.0 * scale) as i32
                && width >= (28.0 * scale) as i32
                && width <= (240.0 * scale) as i32
            {
                left_candidates.push(r.right);
            } else if r.left > tb_mid + (80.0 * scale) as i32
                && r.right <= tb_rect.right
                && width >= (16.0 * scale) as i32
                && width <= (280.0 * scale) as i32
            {
                tray_left_candidates.push(r.left);
            }
        }

        let final_start_left = start_left.or_else(|| center_left_candidates.into_iter().min())?;
        let final_apps_right = apps_right_candidates
            .into_iter()
            .max()
            .unwrap_or(final_start_left + (48.0 * scale) as i32);

        let threshold = final_start_left - (48.0 * scale) as i32;
        let reg_widgets = read_windows_widgets_enabled();
        let (widgets_present, final_widgets_right) = if let Some(wr) = widgets_right {
            (true, wr)
        } else if reg_widgets != Some(false) {
            if let Some(wr) = left_candidates.into_iter().filter(|&right| right < threshold).max() {
                (true, wr)
            } else {
                (false, tb_rect.left + (8.0 * scale) as i32)
            }
        } else {
            (false, tb_rect.left + (8.0 * scale) as i32)
        };

        let tray_min = final_apps_right + (48.0 * scale) as i32;
        let final_tray_left = tray_left_candidates
            .into_iter()
            .filter(|&left| left > tray_min)
            .min()
            .unwrap_or((tb_rect.right - (240.0 * scale) as i32).max(tray_min));

        Some(UiaHorizontalAnchors {
            widgets_present,
            widgets_right: final_widgets_right,
            start_left: final_start_left,
            apps_right: final_apps_right,
            tray_left: final_tray_left,
        })
    }
}

fn query_uia_vertical_gap(
    uia: &IUIAutomation,
    tray_hwnd: HWND,
    tb_rect: &RECT,
    scale: f64,
) -> Option<(i32, i32)> {
    unsafe {
        let root = uia.ElementFromHandle(tray_hwnd).ok()?;
        let cond = uia.CreateTrueCondition().ok()?;
        let elements = root.FindAll(TreeScope_Descendants, &cond).ok()?;
        let count = elements.Length().ok()?;

        let tb_h = (tb_rect.bottom - tb_rect.top).max(200);
        let tb_mid = tb_rect.top + tb_h / 2;
        let mut upper_bottoms: Vec<i32> = Vec::new();
        let mut lower_tops: Vec<i32> = Vec::new();

        for i in 0..count {
            let Ok(el) = elements.GetElement(i) else {
                continue;
            };
            let aid = el
                .CurrentAutomationId()
                .map(|b| b.to_string())
                .unwrap_or_default();
            let Ok(r) = el.CurrentBoundingRectangle() else {
                continue;
            };
            if r.right <= r.left || r.bottom <= r.top {
                continue;
            }
            let h = r.bottom - r.top;
            if h > (tb_h * 2) / 3 {
                continue;
            }
            if aid == "StartButton"
                || aid == "SearchButton"
                || aid == "TaskViewButton"
                || aid == "WidgetsButton"
                || aid.starts_with("Appid:")
            {
                if r.bottom < tb_rect.bottom - (140.0 * scale) as i32 {
                    upper_bottoms.push(r.bottom);
                }
            } else if aid.contains("SystemTray")
                || aid.contains("NotifyIcon")
                || aid.contains("ControlCenter")
                || aid.contains("QuickSettings")
                || aid.contains("Clock")
                || aid.contains("Notification")
                || aid.contains("Chevron")
                || aid.contains("ShowDesktop")
            {
                if r.top > tb_mid {
                    lower_tops.push(r.top);
                }
            } else if r.top > tb_mid && r.bottom <= tb_rect.bottom && h <= (180.0 * scale) as i32 {
                lower_tops.push(r.top);
            }
        }

        let pad = (10.0 * scale).round() as i32;
        let gap_top = upper_bottoms
            .into_iter()
            .max()
            .unwrap_or(tb_rect.top + (120.0 * scale) as i32)
            + pad;
        let gap_bottom = lower_tops
            .into_iter()
            .filter(|&t| t > gap_top)
            .min()
            .unwrap_or(tb_rect.bottom - (140.0 * scale) as i32)
            - pad;
        if gap_bottom - gap_top >= (88.0 * scale) as i32 {
            Some((gap_top, gap_bottom))
        } else {
            None
        }
    }
}

fn resolve_direction(gap: &TaskbarGap) -> PanelDirection {
    if gap.taskbar_hidden {
        match gap.edge {
            TaskbarEdge::Top => PanelDirection::FloatingDown,
            TaskbarEdge::Bottom | TaskbarEdge::Left | TaskbarEdge::Right => {
                PanelDirection::FloatingUp
            }
        }
    } else {
        match gap.edge {
            TaskbarEdge::Bottom => PanelDirection::UpFromBottom,
            TaskbarEdge::Top => PanelDirection::DownFromTop,
            TaskbarEdge::Left => PanelDirection::RightFromLeft,
            TaskbarEdge::Right => PanelDirection::LeftFromRight,
        }
    }
}

/// Pure solver that calculates the native window bounds and exact pill anchor coordinates.
/// Supports Bottom, Top, Left, Right, and Auto-Hidden taskbars cleanly without horizontal jump.
pub fn compute_window_bounds(
    gap: &TaskbarGap,
    config: &AppConfig,
    expanded: bool,
    expanded_w_logical: i32,
    expanded_h_logical: i32,
) -> DockWindowBounds {
    let scale = gap.dpi_scale.max(0.5);
    let direction = resolve_direction(gap);
    let offset_px = if config.alignment_mode == "manual" {
        config.manual_offset_x as f64 * scale
    } else {
        0.0
    };

    if matches!(
        direction,
        PanelDirection::FloatingUp | PanelDirection::FloatingDown
    ) {
        let (mon_l, mon_t, mon_r, mon_b) =
            if gap.monitor_right > gap.monitor_left && gap.monitor_bottom > gap.monitor_top {
                (
                    gap.monitor_left,
                    gap.monitor_top,
                    gap.monitor_right,
                    gap.monitor_bottom,
                )
            } else {
                (
                    gap.taskbar_left,
                    gap.taskbar_top.min(0),
                    gap.taskbar_right,
                    gap.taskbar_bottom,
                )
            };
        let margin_px = (12.0 * scale).round() as i32;
        let (mut usable_l, mut usable_r) = if !gap.taskbar_hidden {
            match gap.edge {
                TaskbarEdge::Left => (gap.taskbar_right + margin_px, mon_r - margin_px),
                TaskbarEdge::Right => (mon_l + margin_px, gap.taskbar_left - margin_px),
                TaskbarEdge::Bottom | TaskbarEdge::Top => (mon_l + margin_px, mon_r - margin_px),
            }
        } else {
            (mon_l + margin_px, mon_r - margin_px)
        };
        if usable_r <= usable_l + 60 {
            usable_l = mon_l + margin_px;
            usable_r = (mon_r - margin_px).max(usable_l + 60);
        }

        let taskbar_height_logical = 48.0;
        let bottom_inset_logical = 6.0;
        let desired_pill_px = (config.pill_width as f64 * scale).round() as i32;
        let pill_width_px = desired_pill_px.clamp(1, (usable_r - usable_l).max(1));
        let pill_width_logical = pill_width_px as f64 / scale;

        let base_center_x = if !gap.taskbar_hidden && gap.edge == TaskbarEdge::Left {
            usable_l as f64 + pill_width_px as f64 / 2.0
        } else if !gap.taskbar_hidden && gap.edge == TaskbarEdge::Right {
            usable_r as f64 - pill_width_px as f64 / 2.0
        } else {
            (gap.gap_left + gap.gap_right) as f64 / 2.0
        };
        let min_center_x = usable_l as f64 + pill_width_px as f64 / 2.0;
        let max_center_x = (usable_r as f64 - pill_width_px as f64 / 2.0).max(min_center_x);
        let pill_center_screen_x =
            (base_center_x + offset_px).clamp(min_center_x, max_center_x);

        let (win_w, win_h) = if !expanded {
            let w = (pill_width_px + (24.0 * scale).round() as i32).min(usable_r - usable_l);
            let h = (taskbar_height_logical * scale).round() as i32;
            (w.max(1), h.max(1))
        } else {
            let pad_x_logical = 32;
            let win_w_logical =
                expanded_w_logical.max(pill_width_logical.ceil() as i32) + pad_x_logical * 2;
            let win_h_logical = expanded_h_logical + 28 + 56;
            let w = ((win_w_logical as f64 * scale).round() as i32)
                .min((usable_r - usable_l).max(win_w_logical));
            let h = (win_h_logical as f64 * scale).round() as i32;
            (w.max(1), h.max(1))
        };

        let min_x = usable_l;
        let max_x = (usable_r - win_w).max(min_x);
        let x = (pill_center_screen_x - win_w as f64 / 2.0)
            .round()
            .clamp(min_x as f64, max_x as f64) as i32;
        let y = if direction == PanelDirection::FloatingDown {
            mon_t + margin_px
        } else {
            mon_b - margin_px - win_h
        };
        let pill_center_in_window_x = (pill_center_screen_x - x as f64) / scale;
        let pill_center_in_window_y = if direction == PanelDirection::FloatingDown {
            bottom_inset_logical + 18.0
        } else {
            (win_h as f64 / scale) - bottom_inset_logical - 18.0
        };

        return DockWindowBounds {
            x,
            y,
            width: win_w,
            height: win_h,
            pill_center_in_window_x,
            pill_center_in_window_y,
            pill_width_logical,
            pill_height_logical: 36.0,
            bottom_inset_logical,
            taskbar_height_logical,
            direction,
        };
    }

    if direction.is_vertical_taskbar() {
        let (mon_l, mon_t, mon_r, mon_b) =
            if gap.monitor_right > gap.monitor_left && gap.monitor_bottom > gap.monitor_top {
                (
                    gap.monitor_left,
                    gap.monitor_top,
                    gap.monitor_right,
                    gap.monitor_bottom,
                )
            } else {
                (
                    gap.taskbar_left.min(0),
                    gap.taskbar_top,
                    gap.taskbar_right.max(1280),
                    gap.taskbar_bottom,
                )
            };
        let tb_w_px = (gap.taskbar_right - gap.taskbar_left).max((44.0 * scale) as i32);
        let taskbar_w_logical = tb_w_px as f64 / scale;
        let pill_width_logical = (taskbar_w_logical - 8.0)
            .clamp(36.0, (taskbar_w_logical - 4.0).max(36.0));
        let inset_logical = ((taskbar_w_logical - pill_width_logical) * 0.5).max(2.0);

        let tb_h_px = (gap.taskbar_bottom - gap.taskbar_top).max((240.0 * scale) as i32);
        let (v_top, v_bot) = if gap.vertical_gap_bottom > gap.vertical_gap_top + (56.0 * scale) as i32 {
            (gap.vertical_gap_top, gap.vertical_gap_bottom)
        } else {
            let fallback_top = gap.taskbar_top + (96.0 * scale) as i32;
            let fallback_bot =
                (gap.taskbar_bottom - (140.0 * scale) as i32).max(fallback_top + (80.0 * scale) as i32);
            (fallback_top, fallback_bot)
        };
        let v_span = (v_bot - v_top).max((60.0 * scale) as i32);
        let desired_pill_h_px =
            ((config.pill_width as f64 * 0.44).clamp(76.0, 176.0) * scale).round() as i32;
        let pill_h_px = desired_pill_h_px.clamp((56.0 * scale).round() as i32, v_span);
        let pill_height_logical = pill_h_px as f64 / scale;

        let base_center_y = match config.taskbar_slot.as_str() {
            "widgets" => v_top as f64 + pill_h_px as f64 * 0.5,
            "right" => v_bot as f64 - pill_h_px as f64 * 0.5,
            _ => (v_top + v_bot) as f64 * 0.5,
        };
        let min_center_y = gap.taskbar_top as f64 + pill_h_px as f64 * 0.5 + 6.0 * scale;
        let max_center_y =
            (gap.taskbar_bottom as f64 - pill_h_px as f64 * 0.5 - 6.0 * scale).max(min_center_y);
        let pill_center_screen_y = (base_center_y + offset_px).clamp(min_center_y, max_center_y);

        if !expanded {
            let win_w = tb_w_px;
            let win_h = (pill_h_px + (24.0 * scale).round() as i32).min(tb_h_px);
            let x = gap.taskbar_left;
            let min_y = gap.taskbar_top;
            let max_y = (gap.taskbar_bottom - win_h).max(min_y);
            let y = (pill_center_screen_y - win_h as f64 * 0.5)
                .round()
                .clamp(min_y as f64, max_y as f64) as i32;
            return DockWindowBounds {
                x,
                y,
                width: win_w,
                height: win_h,
                pill_center_in_window_x: taskbar_w_logical * 0.5,
                pill_center_in_window_y: (pill_center_screen_y - y as f64) / scale,
                pill_width_logical,
                pill_height_logical,
                bottom_inset_logical: inset_logical,
                taskbar_height_logical: taskbar_w_logical,
                direction,
            };
        }

        let pad_outer_logical = 28;
        let pad_y_logical = 32;
        let win_w_logical = expanded_w_logical + pad_outer_logical + taskbar_w_logical.ceil() as i32;
        let win_h_logical =
            expanded_h_logical.max(pill_height_logical.ceil() as i32) + pad_y_logical * 2;
        let win_w = ((win_w_logical as f64 * scale).round() as i32)
            .min((mon_r - mon_l).max(win_w_logical));
        let win_h = ((win_h_logical as f64 * scale).round() as i32).min((mon_b - mon_t).max(1));

        let x = if direction == PanelDirection::RightFromLeft {
            gap.taskbar_left
        } else {
            gap.taskbar_right - win_w
        };
        let min_y = mon_t + (4.0 * scale).round() as i32;
        let max_y = (mon_b - win_h - (4.0 * scale).round() as i32).max(min_y);
        let y = (pill_center_screen_y - win_h as f64 * 0.5)
            .round()
            .clamp(min_y as f64, max_y as f64) as i32;
        let pill_center_in_window_x = if direction == PanelDirection::RightFromLeft {
            taskbar_w_logical * 0.5
        } else {
            (win_w as f64 / scale) - taskbar_w_logical * 0.5
        };
        let pill_center_in_window_y = (pill_center_screen_y - y as f64) / scale;

        return DockWindowBounds {
            x,
            y,
            width: win_w,
            height: win_h,
            pill_center_in_window_x,
            pill_center_in_window_y,
            pill_width_logical,
            pill_height_logical,
            bottom_inset_logical: inset_logical,
            taskbar_height_logical: taskbar_w_logical,
            direction,
        };
    }

    let tb_height_px = (gap.taskbar_bottom - gap.taskbar_top).max((36.0 * scale) as i32);
    let taskbar_height_logical = tb_height_px as f64 / scale;

    // Collapsed pill height is 36 logical px centered vertically in taskbar
    let pill_height_logical = 36.0;
    let bottom_inset_logical = ((taskbar_height_logical - pill_height_logical) / 2.0).max(4.0);

    let tb_w_px = (gap.taskbar_right - gap.taskbar_left).max(400);
    let widgets_corner_left = gap.taskbar_left + (8.0 * scale).round() as i32;
    let resolved_slot = match config.taskbar_slot.as_str() {
        "widgets" | "left" | "right" => config.taskbar_slot.as_str(),
        _ => {
            if !gap.widgets_present && gap.gap_right - widgets_corner_left >= (60.0 * scale) as i32 {
                "widgets"
            } else if gap.gap_right - gap.gap_left >= (36.0 * scale) as i32 {
                "left"
            } else if gap.right_gap_right - gap.right_gap_left >= (120.0 * scale) as i32 {
                "right"
            } else {
                "left"
            }
        }
    };

    let (slot_left, slot_right, flush_left) = match resolved_slot {
        "widgets" => (
            widgets_corner_left,
            gap.gap_right.max(widgets_corner_left + 1),
            true,
        ),
        "right" => {
            if gap.right_gap_right > gap.right_gap_left + (60.0 * scale) as i32 {
                (gap.right_gap_left, gap.right_gap_right, false)
            } else {
                let l = gap.taskbar_left + ((tb_w_px as f64 * 0.62) as i32);
                let r = (gap.taskbar_right - (220.0 * scale) as i32).max(l + 120);
                (l, r, false)
            }
        }
        _ => (gap.gap_left, gap.gap_right, false),
    };

    let gap_width_px = (slot_right - slot_left).max(1);
    let desired_pill_px = (config.pill_width as f64 * scale).round() as i32;
    let pill_width_px = desired_pill_px.clamp(1, gap_width_px);
    let pill_width_logical = pill_width_px as f64 / scale;

    let base_center_x = if flush_left {
        slot_left as f64 + pill_width_px as f64 / 2.0
    } else {
        (slot_left + slot_right) as f64 / 2.0
    };
    let min_center_x = gap.taskbar_left as f64 + pill_width_px as f64 / 2.0 + 6.0 * scale;
    let max_center_x = gap.taskbar_right as f64 - pill_width_px as f64 / 2.0 - 6.0 * scale;
    let pill_center_screen_x =
        (base_center_x + offset_px).clamp(min_center_x, max_center_x.max(min_center_x));

    if !expanded {
        // Window slightly wider than pill to allow spring horizontal overshoot without clipping
        let win_w = (pill_width_px + (24.0 * scale).round() as i32)
            .min(gap.taskbar_right - gap.taskbar_left);
        let win_h = tb_height_px;
        let min_x = gap.taskbar_left;
        let max_x = (gap.taskbar_right - win_w).max(min_x);
        let x = (pill_center_screen_x - win_w as f64 / 2.0)
            .round()
            .clamp(min_x as f64, max_x as f64) as i32;
        let y = gap.taskbar_top;

        let pill_center_in_window_x = (pill_center_screen_x - x as f64) / scale;
        let pill_center_in_window_y = if direction == PanelDirection::DownFromTop {
            bottom_inset_logical + pill_height_logical * 0.5
        } else {
            taskbar_height_logical - bottom_inset_logical - pill_height_logical * 0.5
        };
        return DockWindowBounds {
            x,
            y,
            width: win_w,
            height: win_h,
            pill_center_in_window_x,
            pill_center_in_window_y,
            pill_width_logical,
            pill_height_logical,
            bottom_inset_logical,
            taskbar_height_logical,
            direction,
        };
    }

    // Expanded bounds: generous transparent canvas anchored to taskbar edge
    // Extra horizontal and top/bottom padding leaves room for spring overshoot.
    let pad_x_logical = 32;
    let pad_outer_logical = 28;
    let win_w_logical = expanded_w_logical.max(pill_width_logical.ceil() as i32) + pad_x_logical * 2;
    let win_h_logical =
        expanded_h_logical + pad_outer_logical + taskbar_height_logical.ceil() as i32;

    let win_w = ((win_w_logical as f64 * scale).round() as i32)
        .min((gap.taskbar_right - gap.taskbar_left).max(win_w_logical));
    let win_h = (win_h_logical as f64 * scale).round() as i32;

    let min_x = gap.taskbar_left;
    let max_x = (gap.taskbar_right - win_w).max(min_x);
    let x = (pill_center_screen_x - win_w as f64 / 2.0)
        .round()
        .clamp(min_x as f64, max_x as f64) as i32;
    let y = if direction == PanelDirection::DownFromTop {
        gap.taskbar_top
    } else {
        gap.taskbar_bottom - win_h
    };

    let pill_center_in_window_x = (pill_center_screen_x - x as f64) / scale;
    let pill_center_in_window_y = if direction == PanelDirection::DownFromTop {
        bottom_inset_logical + pill_height_logical * 0.5
    } else {
        (win_h as f64 / scale) - bottom_inset_logical - pill_height_logical * 0.5
    };

    DockWindowBounds {
        x,
        y,
        width: win_w,
        height: win_h,
        pill_center_in_window_x,
        pill_center_in_window_y,
        pill_width_logical,
        pill_height_logical,
        bottom_inset_logical,
        taskbar_height_logical,
        direction,
    }
}

pub fn is_fullscreen_app_active() -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            return state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_BUSY;
        }
    }
    false
}

pub fn drop_trigger_bounds(gap: &TaskbarGap, dock: &DockWindowBounds) -> RECT {
    let scale = gap.dpi_scale.max(0.5);
    if dock.direction.is_vertical_taskbar() {
        let center_y = f64::from(dock.y) + dock.pill_center_in_window_y * scale;
        let half_h = dock.pill_height_logical.max(48.0) * scale * 0.5;
        let (left, right) = if dock.direction == PanelDirection::RightFromLeft {
            (
                gap.taskbar_right - (10.0 * scale).round() as i32,
                gap.taskbar_right + (48.0 * scale).round() as i32,
            )
        } else {
            (
                gap.taskbar_left - (48.0 * scale).round() as i32,
                gap.taskbar_left + (10.0 * scale).round() as i32,
            )
        };
        return RECT {
            left,
            top: (center_y - half_h).round() as i32,
            right,
            bottom: (center_y + half_h).round() as i32,
        };
    }

    let center = f64::from(dock.x) + dock.pill_center_in_window_x * scale;
    let half_width = dock.pill_width_logical * scale * 0.5;
    let (top, bottom) = match dock.direction {
        PanelDirection::UpFromBottom => (
            gap.taskbar_top - (48.0 * scale).round() as i32,
            gap.taskbar_top + (10.0 * scale).round() as i32,
        ),
        PanelDirection::DownFromTop => (
            gap.taskbar_bottom - (10.0 * scale).round() as i32,
            gap.taskbar_bottom + (48.0 * scale).round() as i32,
        ),
        PanelDirection::FloatingUp => (
            dock.y + dock.height - (72.0 * scale).round() as i32,
            dock.y + dock.height,
        ),
        PanelDirection::FloatingDown => (dock.y, dock.y + (72.0 * scale).round() as i32),
        PanelDirection::RightFromLeft | PanelDirection::LeftFromRight => unreachable!(),
    };
    RECT {
        left: (center - half_width).round() as i32,
        top,
        right: (center + half_width).round() as i32,
        bottom,
    }
}

pub fn configure_dock_hwnd(hwnd_raw: isize) {
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let new_ex = (ex_style | WS_EX_TOOLWINDOW.0 as i32 | WS_EX_TOPMOST.0 as i32)
            & !(WS_EX_APPWINDOW.0 as i32);
        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, new_ex);

        let disable_transitions = BOOL::from(true);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &disable_transitions as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );

        let exclude_peek = BOOL::from(true);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &exclude_peek as *const _ as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );

        let corner_pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const _,
            std::mem::size_of_val(&corner_pref) as u32,
        );

        let nc_policy = DWMNCRP_DISABLED;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &nc_policy as *const _ as *const _,
            std::mem::size_of_val(&nc_policy) as u32,
        );
    }
}

pub fn apply_window_bounds(hwnd_raw: isize, bounds: &DockWindowBounds, activate: bool) {
    let hwnd = HWND(hwnd_raw as *mut _);
    let flags = if activate {
        Default::default()
    } else {
        SWP_NOACTIVATE
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            flags,
        );
    }
}

pub fn ensure_topmost(hwnd_raw: isize) {
    let hwnd = HWND(hwnd_raw as *mut _);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

pub fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
    if has_package_identity() {
        return set_packaged_startup(enabled).map_err(|err| err.to_string());
    }
    set_unpacked_startup(enabled)
}

fn has_package_identity() -> bool {
    use windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE;
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
    let mut length = 0;
    unsafe { GetCurrentPackageFullName(&mut length, None) != APPMODEL_ERROR_NO_PACKAGE }
}

fn packaged_startup_task() -> windows::core::Result<windows::ApplicationModel::StartupTask> {
    windows::ApplicationModel::StartupTask::GetAsync(&windows::core::HSTRING::from(
        "DynamicTaskbarStartup",
    ))?.get()
}

/// Read Windows' authoritative state without changing the user's startup preference.
/// None means this is the portable build, which uses its saved registry preference.
pub fn packaged_startup_enabled() -> Result<Option<bool>, String> {
    if !has_package_identity() {
        return Ok(None);
    }
    packaged_startup_task()
        .and_then(|task| task.State())
        .map(|state| Some(startup_state_enabled(state)))
        .map_err(|err| err.to_string())
}

fn startup_state_enabled(state: windows::ApplicationModel::StartupTaskState) -> bool {
    use windows::ApplicationModel::StartupTaskState;
    matches!(state, StartupTaskState::Enabled | StartupTaskState::EnabledByPolicy)
}

fn set_packaged_startup(enabled: bool) -> windows::core::Result<()> {
    let task = packaged_startup_task()?;
    let state = if enabled {
        task.RequestEnableAsync()?.get()?
    } else {
        task.Disable()?;
        task.State()?
    };
    if startup_state_enabled(state) != enabled {
        return Err(windows::core::Error::new(
            windows::core::HRESULT(0x80070005u32 as i32),
            "Windows blocked this change. Check Settings > Apps > Startup or your administrator's policy.",
        ));
    }
    Ok(())
}

fn set_unpacked_startup(enabled: bool) -> Result<(), String> {
    let subkey = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = w!("Dynamic Taskbar");
    let legacy_values = [w!("TaskCove"), w!("DockPlus")];
    let exe = enabled.then(std::env::current_exe).transpose().map_err(|err| err.to_string())?;
    unsafe {
        let mut hkey = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if status.is_err() {
            return Err(format!("RegCreateKeyExW failed: {:?}", status));
        }

        let status = if let Some(exe) = exe {
            let quoted = format!("\"{}\"", exe.to_string_lossy());
            let mut wide: Vec<u16> = quoted.encode_utf16().collect();
            wide.push(0);
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr() as *const u8,
                wide.len() * std::mem::size_of::<u16>(),
            );
            RegSetValueExW(hkey, value_name, None, REG_SZ, Some(bytes))
        } else {
            RegDeleteValueW(hkey, value_name)
        };
        // Keep the previous startup entries until the updated entry is in place.
        let result = if status.is_ok() || (!enabled && status == ERROR_FILE_NOT_FOUND) {
            let mut cleanup_err = None;
            for legacy_value in legacy_values {
                let cleanup = RegDeleteValueW(hkey, legacy_value);
                if cleanup.is_err() && cleanup != ERROR_FILE_NOT_FOUND {
                    cleanup_err = Some(format!("Could not remove old startup entry: {cleanup:?}"));
                    break;
                }
            }
            match cleanup_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        } else {
            Err(format!("Could not update startup entry: {status:?}"))
        };

        let _ = RegCloseKey(hkey);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packaged_startup_respects_user_and_policy_states() {
        use windows::ApplicationModel::StartupTaskState as State;
        assert!(startup_state_enabled(State::Enabled));
        assert!(startup_state_enabled(State::EnabledByPolicy));
        assert!(!startup_state_enabled(State::Disabled));
        assert!(!startup_state_enabled(State::DisabledByUser));
        assert!(!startup_state_enabled(State::DisabledByPolicy));
    }

    fn sample_gap(scale: f64) -> TaskbarGap {
        let mon_r = (2560.0 * scale) as i32;
        let mon_b = (1440.0 * scale) as i32;
        TaskbarGap {
            taskbar_left: 0,
            taskbar_top: (mon_b as f64 - 48.0 * scale) as i32,
            taskbar_right: mon_r,
            taskbar_bottom: mon_b,
            gap_left: (170.0 * scale) as i32,
            gap_right: (920.0 * scale) as i32,
            dpi_scale: scale,
            detected_via_uia: true,
            edge: TaskbarEdge::Bottom,
            auto_hide: false,
            taskbar_hidden: false,
            widgets_present: true,
            right_gap_left: (1640.0 * scale) as i32,
            right_gap_right: (2240.0 * scale) as i32,
            vertical_gap_top: (460.0 * scale) as i32,
            vertical_gap_bottom: (920.0 * scale) as i32,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: mon_r,
            monitor_bottom: mon_b,
        }
    }

    #[test]
    fn collapsed_bounds_center_inside_gap() {
        let gap = sample_gap(1.0);
        let cfg = AppConfig::default();
        let b = compute_window_bounds(&gap, &cfg, false, 432, 268);

        assert_eq!(b.direction, PanelDirection::UpFromBottom);
        assert_eq!(b.y, 1392);
        assert_eq!(b.height, 48);
        assert!((b.pill_width_logical - cfg.pill_width as f64).abs() < 0.01);
        // Gap center is (170 + 920) / 2 = 545
        let screen_center = b.x as f64 + b.pill_center_in_window_x;
        assert!((screen_center - 545.0).abs() < 1.5);
    }

    #[test]
    fn narrow_gap_clamps_pill_width() {
        let mut gap = sample_gap(1.0);
        gap.gap_left = 180;
        gap.gap_right = 350; // narrower than the configured minimum
        let mut cfg = AppConfig::default();
        cfg.pill_width = 360;

        let b = compute_window_bounds(&gap, &cfg, false, 432, 268);
        assert_eq!(b.pill_width_logical, 170.0);
    }

    #[test]
    fn expanded_clamps_near_left_edge_without_moving_pill_center() {
        let mut gap = sample_gap(1.5);
        gap.gap_left = (120.0 * 1.5) as i32;
        gap.gap_right = (360.0 * 1.5) as i32;
        let cfg = AppConfig::default();

        let collapsed = compute_window_bounds(&gap, &cfg, false, 432, 268);
        let expanded = compute_window_bounds(&gap, &cfg, true, 432, 268);

        assert_eq!(expanded.y + expanded.height, gap.taskbar_bottom);
        assert!(expanded.x >= gap.taskbar_left);

        let collapsed_screen_center =
            collapsed.x as f64 + collapsed.pill_center_in_window_x * gap.dpi_scale;
        let expanded_screen_center =
            expanded.x as f64 + expanded.pill_center_in_window_x * gap.dpi_scale;
        assert!(
            (collapsed_screen_center - expanded_screen_center).abs() < 2.0,
            "pill center jumped: {collapsed_screen_center} vs {expanded_screen_center}"
        );
    }

    #[test]
    fn manual_offset_shifts_pill_center() {
        let gap = sample_gap(1.0);
        let mut cfg = AppConfig::default();
        cfg.alignment_mode = "manual".to_string();
        cfg.manual_offset_x = 120;

        let b = compute_window_bounds(&gap, &cfg, false, 432, 268);
        let screen_center = b.x as f64 + b.pill_center_in_window_x;
        assert!((screen_center - 665.0).abs() < 1.5);
    }

    #[test]
    fn drop_trigger_stays_over_the_pill_through_expansion_at_high_dpi() {
        let gap = sample_gap(1.5);
        let config = AppConfig {
            alignment_mode: "manual".into(),
            manual_offset_x: 74,
            ..AppConfig::default()
        };
        let collapsed = compute_window_bounds(&gap, &config, false, 404, 216);
        let expanded = compute_window_bounds(&gap, &config, true, 404, 216);
        let strip = drop_trigger_bounds(&gap, &collapsed);
        assert_eq!(strip, drop_trigger_bounds(&gap, &expanded));
        assert_eq!(strip.top, gap.taskbar_top - 72);
        assert_eq!(strip.bottom, gap.taskbar_top + 15);
        assert_eq!(strip.right - strip.left, config.pill_width * 3 / 2);
    }

    #[test]
    fn detect_display_refresh_hz_returns_sane_rate() {
        let hz = detect_display_refresh_hz(0);
        assert!((24..=500).contains(&hz), "unexpected display Hz: {hz}");
    }

    #[test]
    fn infer_edge_and_hidden_handles_all_four_edges_and_autohide() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        // Visible bars on each edge
        assert_eq!(
            infer_taskbar_edge(RECT { left: 0, top: 1032, right: 1920, bottom: 1080 }, mon, None),
            TaskbarEdge::Bottom
        );
        assert_eq!(
            infer_taskbar_edge(RECT { left: 0, top: 0, right: 1920, bottom: 48 }, mon, None),
            TaskbarEdge::Top
        );
        assert_eq!(
            infer_taskbar_edge(RECT { left: 0, top: 0, right: 72, bottom: 1080 }, mon, None),
            TaskbarEdge::Left
        );
        assert_eq!(
            infer_taskbar_edge(RECT { left: 1848, top: 0, right: 1920, bottom: 1080 }, mon, None),
            TaskbarEdge::Right
        );

        // Auto-hide collapsed vs revealed on Bottom and Left
        assert!(is_taskbar_rect_hidden(
            RECT { left: 0, top: 1078, right: 1920, bottom: 1126 },
            mon,
            TaskbarEdge::Bottom,
            true,
            true,
        ));
        assert!(!is_taskbar_rect_hidden(
            RECT { left: 0, top: 1032, right: 1920, bottom: 1080 },
            mon,
            TaskbarEdge::Bottom,
            true,
            true,
        ));
        assert!(is_taskbar_rect_hidden(
            RECT { left: -70, top: 0, right: 2, bottom: 1080 },
            mon,
            TaskbarEdge::Left,
            true,
            true,
        ));
        assert!(!is_taskbar_rect_hidden(
            RECT { left: 0, top: 0, right: 72, bottom: 1080 },
            mon,
            TaskbarEdge::Left,
            true,
            true,
        ));
    }

    #[test]
    fn top_taskbar_expands_downward_from_top_edge() {
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 0,
            taskbar_right: 1920,
            taskbar_bottom: 48,
            gap_left: 160,
            gap_right: 780,
            dpi_scale: 1.0,
            detected_via_uia: true,
            edge: TaskbarEdge::Top,
            auto_hide: false,
            taskbar_hidden: false,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 1920,
            monitor_bottom: 1080,
            ..TaskbarGap::default()
        };
        let cfg = AppConfig::default();
        let collapsed = compute_window_bounds(&gap, &cfg, false, 404, 216);
        let expanded = compute_window_bounds(&gap, &cfg, true, 404, 216);

        assert_eq!(collapsed.direction, PanelDirection::DownFromTop);
        assert_eq!(collapsed.y, 0);
        assert_eq!(collapsed.height, 48);
        assert_eq!(expanded.direction, PanelDirection::DownFromTop);
        assert_eq!(expanded.y, 0);
        assert!(expanded.height > collapsed.height);

        let drop = drop_trigger_bounds(&gap, &collapsed);
        assert_eq!(drop.top, gap.taskbar_bottom - 10);
        assert_eq!(drop.bottom, gap.taskbar_bottom + 48);
    }

    #[test]
    fn left_and_right_taskbars_dock_inside_vertical_bar_and_expand_seamlessly() {
        let cfg = AppConfig::default();
        let left_gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 0,
            taskbar_right: 72,
            taskbar_bottom: 1080,
            gap_left: 1200,
            gap_right: 1500,
            dpi_scale: 1.0,
            detected_via_uia: true,
            edge: TaskbarEdge::Left,
            auto_hide: false,
            taskbar_hidden: false,
            widgets_present: true,
            right_gap_left: 1500,
            right_gap_right: 1700,
            vertical_gap_top: 420,
            vertical_gap_bottom: 840,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 1920,
            monitor_bottom: 1080,
            ..TaskbarGap::default()
        };
        let left_c = compute_window_bounds(&left_gap, &cfg, false, 404, 216);
        let left_e = compute_window_bounds(&left_gap, &cfg, true, 404, 216);
        assert_eq!(left_c.direction, PanelDirection::RightFromLeft);
        assert_eq!(left_e.direction, PanelDirection::RightFromLeft);
        assert_eq!(left_c.x, 0);
        assert_eq!(left_c.width, 72);
        assert_eq!(left_e.x, 0);
        assert!(left_e.width > left_gap.taskbar_right + 380);
        let lc_cy = left_c.y as f64 + left_c.pill_center_in_window_y;
        let le_cy = left_e.y as f64 + left_e.pill_center_in_window_y;
        assert!((lc_cy - le_cy).abs() < 2.0, "left pill Y jumped: {lc_cy} vs {le_cy}");
        let left_drop = drop_trigger_bounds(&left_gap, &left_c);
        assert_eq!(left_drop.left, left_gap.taskbar_right - 10);
        assert_eq!(left_drop.right, left_gap.taskbar_right + 48);

        let right_gap = TaskbarGap {
            taskbar_left: 1848,
            taskbar_top: 0,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 1200,
            gap_right: 1500,
            dpi_scale: 1.0,
            detected_via_uia: true,
            edge: TaskbarEdge::Right,
            auto_hide: false,
            taskbar_hidden: false,
            widgets_present: true,
            right_gap_left: 1500,
            right_gap_right: 1700,
            vertical_gap_top: 420,
            vertical_gap_bottom: 840,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 1920,
            monitor_bottom: 1080,
            ..TaskbarGap::default()
        };
        let right_c = compute_window_bounds(&right_gap, &cfg, false, 404, 216);
        let right_e = compute_window_bounds(&right_gap, &cfg, true, 404, 216);
        assert_eq!(right_c.direction, PanelDirection::LeftFromRight);
        assert_eq!(right_c.x, 1848);
        assert_eq!(right_c.width, 72);
        assert_eq!(right_e.x + right_e.width, 1920);
        let rc_cy = right_c.y as f64 + right_c.pill_center_in_window_y;
        let re_cy = right_e.y as f64 + right_e.pill_center_in_window_y;
        assert!((rc_cy - re_cy).abs() < 2.0, "right pill Y jumped: {rc_cy} vs {re_cy}");
        let right_drop = drop_trigger_bounds(&right_gap, &right_c);
        assert_eq!(right_drop.left, right_gap.taskbar_left - 48);
        assert_eq!(right_drop.right, right_gap.taskbar_left + 10);
    }

    #[test]
    fn taskbar_slot_replaces_widgets_when_disabled_and_supports_left_right() {
        let mut gap = sample_gap(1.0);
        gap.gap_left = 12;
        gap.gap_right = 760;
        gap.widgets_present = false;
        gap.right_gap_left = 1480;
        gap.right_gap_right = 2240;

        // Auto + widgets disabled -> replaces far-left Widgets corner seamlessly
        let cfg_auto = AppConfig::default();
        let b_widgets = compute_window_bounds(&gap, &cfg_auto, false, 404, 216);
        let center_widgets = b_widgets.x as f64 + b_widgets.pill_center_in_window_x;
        assert!((center_widgets - (8.0 + cfg_auto.pill_width as f64 * 0.5)).abs() < 2.0);
        // Expanding from far-left Widgets corner keeps the same pill center without jumping right
        let b_widgets_exp = compute_window_bounds(&gap, &cfg_auto, true, 404, 216);
        let center_widgets_exp = b_widgets_exp.x as f64 + b_widgets_exp.pill_center_in_window_x;
        assert!((center_widgets - center_widgets_exp).abs() < 2.0);

        // Explicit left gap centers between gap_left and gap_right
        let cfg_left = AppConfig {
            taskbar_slot: "left".into(),
            ..AppConfig::default()
        };
        let b_left = compute_window_bounds(&gap, &cfg_left, false, 404, 216);
        let center_left = b_left.x as f64 + b_left.pill_center_in_window_x;
        assert!((center_left - ((12.0 + 760.0) * 0.5)).abs() < 2.0);

        // Explicit right gap centers between Start/Apps right edge and System Tray/Control Center
        let cfg_right = AppConfig {
            taskbar_slot: "right".into(),
            ..AppConfig::default()
        };
        let b_right = compute_window_bounds(&gap, &cfg_right, false, 404, 216);
        let center_right = b_right.x as f64 + b_right.pill_center_in_window_x;
        assert!((center_right - ((1480.0 + 2240.0) * 0.5)).abs() < 2.0);
    }

    #[test]
    fn autohide_hidden_top_uses_floating_down_and_bottom_uses_floating_up() {
        let cfg = AppConfig::default();
        let hidden_top = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: -46,
            taskbar_right: 1920,
            taskbar_bottom: 2,
            gap_left: 200,
            gap_right: 760,
            dpi_scale: 1.0,
            detected_via_uia: true,
            edge: TaskbarEdge::Top,
            auto_hide: true,
            taskbar_hidden: true,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 1920,
            monitor_bottom: 1080,
            ..TaskbarGap::default()
        };
        let top_bounds = compute_window_bounds(&hidden_top, &cfg, true, 344, 66);
        assert_eq!(top_bounds.direction, PanelDirection::FloatingDown);
        assert_eq!(top_bounds.y, 12);

        let mut hidden_bottom = hidden_top;
        hidden_bottom.edge = TaskbarEdge::Bottom;
        hidden_bottom.taskbar_top = 1078;
        hidden_bottom.taskbar_bottom = 1126;
        let bottom_bounds = compute_window_bounds(&hidden_bottom, &cfg, true, 344, 66);
        assert_eq!(bottom_bounds.direction, PanelDirection::FloatingUp);
        assert_eq!(bottom_bounds.y + bottom_bounds.height, 1080 - 12);

        let mut hidden_left = hidden_bottom;
        hidden_left.edge = TaskbarEdge::Left;
        let left_hidden_bounds = compute_window_bounds(&hidden_left, &cfg, false, 404, 216);
        assert_eq!(left_hidden_bounds.direction, PanelDirection::FloatingUp);
    }
}
