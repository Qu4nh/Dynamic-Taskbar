use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, HDC, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITORINFO, MonitorFromWindow, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClassNameW,
    GetClientRect, GetWindowLongPtrW, ICON_BIG, ICON_SMALL, IDC_ARROW, IsIconic, IsWindowVisible,
    LoadCursorW, MINMAXINFO, RegisterClassExW, SW_RESTORE, SW_SHOW, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CAPTURECHANGED, WM_CLOSE,
    WM_DPICHANGED, WM_DWMCOMPOSITIONCHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT,
    WM_PRINTCLIENT, WM_SETICON, WM_SETTINGCHANGE, WM_SIZE, WM_WINDOWPOSCHANGED, WNDCLASSEXW,
    WS_OVERLAPPEDWINDOW,
};
use windows::core::{Result, w};

use crate::config::AppConfig;
use crate::material::{BackdropBounds, BackdropKind, GlassBackdrop, set_client_alpha, set_dark_frame, set_dwm_attribute};
use crate::render::{D2dRenderer, TextAlign};
use crate::taskbar::TaskbarEdge;
use crate::theme::{ResolvedTheme, ThemePalette, rgba, with_alpha};
use crate::ui::{Rect, Tab, UiCommand};

const WINDOW_CLASS: &str = "DynamicTaskbarSettingsWindow";
const WIDTH: f32 = 908.0;
const HEIGHT: f32 = 536.0;
const MIN_WIDTH: f32 = 700.0;
const MIN_HEIGHT: f32 = 476.0;
const NAV_WIDTH: f32 = 214.0;
const PAGE_PADDING: f32 = 28.0;
const MAX_CONTENT_WIDTH: f32 = 760.0;
const ROW_HEIGHT: f32 = 64.0;
const ROW_SPACING: f32 = 5.0;
const SCROLL_STEP: f32 = 42.0;

#[derive(PartialEq)]
pub struct Snapshot {
    theme: String,
    alignment: String,
    taskbar_slot: String,
    idle: String,
    idle_widget: String,
    ai_quota_primary: String,
    app_integrations: bool,
    alert_banners: bool,
    clipboard_hud: bool,
    fullscreen_mode: String,
    hud_over_fullscreen: bool,
    ai_sources_summary: String,
    quota_ai: Vec<crate::ai_quota::AiProvider>,
    animation_fps: String,
    display_hz: u32,
    offset: i32,
    width: i32,
    hover_expand: bool,
    startup: bool,
    system_light: bool,
    accent: (f32, f32, f32),
    cover_accent: Option<(f32, f32, f32)>,
    detected_gap: bool,
    widgets_present: bool,
    taskbar_edge: TaskbarEdge,
    taskbar_auto_hide: bool,
    enabled_tabs: Vec<String>,
}

impl Snapshot {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: &AppConfig,
        system_light: bool,
        accent: (f32, f32, f32),
        detected_gap: bool,
        widgets_present: bool,
        taskbar_edge: TaskbarEdge,
        taskbar_auto_hide: bool,
        ai_sources_summary: String,
        quota_ai: Vec<crate::ai_quota::AiProvider>,
        display_hz: u32,
    ) -> Self {
        Self {
            theme: config.theme_mode.clone(),
            alignment: config.alignment_mode.clone(),
            taskbar_slot: config.taskbar_slot.clone(),
            idle: config.idle_mode.clone(),
            idle_widget: config.idle_widget.clone(),
            ai_quota_primary: config.ai_quota_primary.clone(),
            app_integrations: config.app_integrations,
            alert_banners: config.alert_banners,
            clipboard_hud: config.clipboard_hud,
            fullscreen_mode: config.fullscreen_mode.clone(),
            hud_over_fullscreen: config.hud_over_fullscreen,
            ai_sources_summary,
            quota_ai,
            animation_fps: config.animation_fps.clone(),
            display_hz,
            offset: config.manual_offset_x,
            width: config.pill_width,
            hover_expand: config.hover_to_expand,
            startup: config.launch_on_startup,
            system_light,
            accent,
            cover_accent: None,
            detected_gap,
            widgets_present,
            taskbar_edge,
            taskbar_auto_hide,
            enabled_tabs: config.enabled_tabs.clone(),
        }
    }

    pub fn with_cover_accent(mut self, accent: Option<(f32, f32, f32)>) -> Self {
        self.cover_accent = accent;
        self
    }

    fn palette(&self) -> ThemePalette {
        ThemePalette::resolve(&self.theme, self.system_light, self.accent, self.cover_accent)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Taskbar,
    Tabs,
    Appearance,
    Integrations,
    Startup,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Taskbar => "Taskbar",
            Self::Tabs => "Panel tabs",
            Self::Appearance => "Appearance",
            Self::Integrations => "Integrations",
            Self::Startup => "Startup",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DropdownId {
    Alignment,
    TaskbarSlot,
    FullscreenMode,
    Theme,
    Idle,
    IdleWidget,
    AnimationFps,
    AiQuotaPrimary,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Navigate(Page),
    ToggleDropdown(DropdownId),
    Alignment(&'static str),
    TaskbarSlot(&'static str),
    FullscreenMode(&'static str),
    HudOverFullscreen,
    Offset,
    Width,
    Redetect,
    ToggleTab(&'static str),
    MoveTab(&'static str, i32),
    ResetPanelTabs,
    Theme(&'static str),
    Idle(&'static str),
    IdleWidget(&'static str),
    HoverExpand,
    AnimationFps(&'static str),
    AppIntegrations,
    AlertBanners,
    ClipboardHud,
    AiQuotaPrimary(&'static str),
    RefreshAiQuota,
    Startup,
    Quit,
}

impl Action {
    fn slider_range(self) -> Option<(i32, i32, i32)> {
        match self {
            Self::Offset => Some((-1200, 1200, 10)),
            Self::Width => Some((180, 460, 2)),
            _ => None,
        }
    }

    fn dropdown_parent(self) -> Option<DropdownId> {
        match self {
            Self::Alignment(_) => Some(DropdownId::Alignment),
            Self::TaskbarSlot(_) => Some(DropdownId::TaskbarSlot),
            Self::FullscreenMode(_) => Some(DropdownId::FullscreenMode),
            Self::Theme(_) => Some(DropdownId::Theme),
            Self::Idle(_) => Some(DropdownId::Idle),
            Self::IdleWidget(_) => Some(DropdownId::IdleWidget),
            Self::AnimationFps(_) => Some(DropdownId::AnimationFps),
            Self::AiQuotaPrimary(_) => Some(DropdownId::AiQuotaPrimary),
            _ => None,
        }
    }
}

fn dropdown_options(snapshot: &Snapshot, id: DropdownId) -> Vec<(&'static str, String, Action)> {
    match id {
        DropdownId::Alignment => vec![
            ("auto", "Auto".into(), Action::Alignment("auto")),
            ("manual", "Manual".into(), Action::Alignment("manual")),
        ],
        DropdownId::TaskbarSlot => vec![
            ("auto", "Auto".into(), Action::TaskbarSlot("auto")),
            ("widgets", "Widgets spot".into(), Action::TaskbarSlot("widgets")),
            ("left", "Left (Widgets – Start)".into(), Action::TaskbarSlot("left")),
            ("right", "Right (Start – Tray)".into(), Action::TaskbarSlot("right")),
        ],
        DropdownId::FullscreenMode => vec![
            ("hide", "Hide".into(), Action::FullscreenMode("hide")),
            ("line", "Minimal edge bar".into(), Action::FullscreenMode("line")),
            ("keep", "Keep visible".into(), Action::FullscreenMode("keep")),
        ],
        DropdownId::Theme => vec![
            ("auto", "System".into(), Action::Theme("auto")),
            ("light", "Light".into(), Action::Theme("light")),
            ("dark", "Dark".into(), Action::Theme("dark")),
        ],
        DropdownId::Idle => vec![
            ("smart", "Smart".into(), Action::Idle("smart")),
            ("fixed", "Fixed".into(), Action::Idle("fixed")),
        ],
        DropdownId::IdleWidget => {
            let mut opts = vec![
                ("stats", "Stats".into(), Action::IdleWidget("stats")),
                ("nothing", "Nothing".into(), Action::IdleWidget("nothing")),
            ];
            if !snapshot.quota_ai.is_empty() || snapshot.idle_widget == "ai_quota" {
                opts.push(("ai_quota", "AI".into(), Action::IdleWidget("ai_quota")));
            }
            opts.push(("clock", "Clock".into(), Action::IdleWidget("clock")));
            opts.push(("media", "Media".into(), Action::IdleWidget("media")));
            opts.push(("apps", "Apps".into(), Action::IdleWidget("apps")));
            opts
        }
        DropdownId::AnimationFps => vec![
            (
                "display",
                format!("Display ({} Hz)", snapshot.display_hz),
                Action::AnimationFps("display"),
            ),
            ("30", "30 FPS".into(), Action::AnimationFps("30")),
            ("60", "60 FPS".into(), Action::AnimationFps("60")),
            ("90", "90 FPS".into(), Action::AnimationFps("90")),
            ("120", "120 FPS".into(), Action::AnimationFps("120")),
        ],
        DropdownId::AiQuotaPrimary => {
            let mut opts = vec![("auto", "Auto".into(), Action::AiQuotaPrimary("auto"))];
            for provider in &snapshot.quota_ai {
                opts.push((
                    provider.config_key(),
                    provider.label().into(),
                    Action::AiQuotaPrimary(provider.config_key()),
                ));
            }
            opts
        }
    }
}

fn dropdown_current_value(snapshot: &Snapshot, id: DropdownId) -> &str {
    match id {
        DropdownId::Alignment => &snapshot.alignment,
        DropdownId::TaskbarSlot => &snapshot.taskbar_slot,
        DropdownId::FullscreenMode => &snapshot.fullscreen_mode,
        DropdownId::Theme => &snapshot.theme,
        DropdownId::Idle => &snapshot.idle,
        DropdownId::IdleWidget => &snapshot.idle_widget,
        DropdownId::AnimationFps => &snapshot.animation_fps,
        DropdownId::AiQuotaPrimary => &snapshot.ai_quota_primary,
    }
}

fn compute_dropdown_menu_rect(trigger: Rect, item_count: usize, win_w: f32, win_h: f32) -> Rect {
    let item_h = 34.0;
    let pad = 4.0;
    let menu_w = trigger.w.max(196.0);
    let menu_h = (item_count.max(1) as f32 * item_h + pad * 2.0).min((win_h - 20.0).max(42.0));
    let x = trigger.x.clamp(10.0, (win_w - menu_w - 10.0).max(10.0));
    let below_y = trigger.y + trigger.h + 4.0;
    let y = if below_y + menu_h <= win_h - 10.0 {
        below_y
    } else {
        (trigger.y - menu_h - 4.0).max(10.0)
    };
    Rect::new(x, y, menu_w, menu_h)
}

fn ordered_panel_tabs(snapshot: &Snapshot) -> Vec<(&'static str, Tab, bool)> {
    let mut out = Vec::with_capacity(Tab::ALL.len());
    for key in &snapshot.enabled_tabs {
        if let Some(tab) = Tab::from_config_key(key.trim()) {
            let static_key = tab.config_key();
            if !out.iter().any(|&(k, _, _)| k == static_key) {
                out.push((static_key, tab, true));
            }
        }
    }
    for tab in Tab::ALL {
        let static_key = tab.config_key();
        if !out.iter().any(|&(k, _, _)| k == static_key) {
            out.push((static_key, tab, false));
        }
    }
    out
}

struct Control {
    rect: Rect,
    action: Action,
}

#[derive(Clone, Copy)]
struct Scrollbar {
    track: Rect,
    thumb: Rect,
}

impl Scrollbar {
    fn new(x: f32, top: f32, view_height: f32, offset: f32, limit: f32) -> Option<Self> {
        if limit <= 0.0 {
            return None;
        }
        let thumb_height = (view_height * (view_height / (view_height + limit)).max(0.15)).max(28.0);
        let thumb_top = top + (view_height - thumb_height) * (offset / limit);
        Some(Self {
            track: Rect::new(x, top, 4.0, view_height),
            thumb: Rect::new(x, thumb_top, 4.0, thumb_height),
        })
    }

    fn hit(&self, x: f32, y: f32) -> bool {
        Rect::new(self.track.x - 6.0, self.track.y, 16.0, self.track.h).contains(x, y)
    }

    fn offset_at(&self, thumb_top: f32, limit: f32) -> f32 {
        let travel = self.track.h - self.thumb.h;
        if travel <= 0.0 {
            return 0.0;
        }
        ((thumb_top - self.track.y) / travel).clamp(0.0, 1.0) * limit
    }

    fn page_step(&self) -> f32 {
        (self.track.h - ROW_HEIGHT).max(SCROLL_STEP)
    }

    fn paint(&self, renderer: &D2dRenderer, track: D2D1_COLOR_F, thumb: D2D1_COLOR_F) {
        renderer.fill_rounded_rect(self.track.x, self.track.y, self.track.w, self.track.h, 2.0, track);
        renderer.fill_rounded_rect(self.thumb.x, self.thumb.y, self.thumb.w, self.thumb.h, 2.0, thumb);
    }
}

struct State {
    snapshot: Snapshot,
    renderer: D2dRenderer,
    acrylic: bool,
    backdrop: Option<GlassBackdrop>,
    transparency: bool,
    notify: Box<dyn Fn(UiCommand)>,
    page: Page,
    scale: f32,
    controls: Vec<Control>,
    hover: Option<Action>,
    focus: Option<Action>,
    keyboard_focus: bool,
    pressed: Option<Action>,
    slider_value: Option<i32>,
    scroll_y: f32,
    max_scroll: f32,
    scrollbar: Option<Scrollbar>,
    scroll_grab: Option<f32>,
    open_dropdown: Option<DropdownId>,
    dropdown_trigger_rect: Option<Rect>,
    dropdown_menu_rect: Option<Rect>,
    dropdown_items: Vec<Control>,
}

pub fn is_open(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut name = [0; 40];
    let len = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    name[..len].iter().copied().eq(WINDOW_CLASS.encode_utf16())
}

pub fn close(hwnd: HWND) {
    if is_open(hwnd) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

pub fn show_existing(hwnd: HWND) -> bool {
    if !is_open(hwnd) {
        return false;
    }
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

pub fn open(owner: HWND, snapshot: Snapshot, notify: impl Fn(UiCommand) + 'static) -> Result<HWND> {
    let renderer = D2dRenderer::new()?;
    let instance = unsafe { GetModuleHandleW(None)? };
    let class_name: Vec<u16> = WINDOW_CLASS
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let class = windows::core::PCWSTR(class_name.as_ptr());
    let app_icon = crate::app_icon::load_app_hicon(instance.into(), 32);
    let app_icon_sm = crate::app_icon::load_app_hicon(instance.into(), 16);
    let window = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(window_proc),
        hInstance: instance.into(),
        hIcon: app_icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: class,
        ..Default::default()
    };

    let style = WS_OVERLAPPEDWINDOW;
    let dpi = unsafe { GetDpiForWindow(owner) }.max(96);
    let scale = dpi as f32 / 96.0;
    let mut frame = RECT {
        right: (WIDTH * scale).ceil() as i32,
        bottom: (HEIGHT * scale).ceil() as i32,
        ..Default::default()
    };
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (x, y, width, height) = unsafe {
        RegisterClassExW(&window);
        AdjustWindowRectExForDpi(&mut frame, style, false, Default::default(), dpi)?;
        let width = frame.right - frame.left;
        let height = frame.bottom - frame.top;
        if GetMonitorInfoW(
            MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .as_bool()
        {
            let area = monitor.rcWork;
            let width = width.min(area.right - area.left);
            let height = height.min(area.bottom - area.top);
            (
                area.left + (area.right - area.left - width) / 2,
                area.top + (area.bottom - area.top - height) / 2,
                width,
                height,
            )
        } else {
            (CW_USEDEFAULT, CW_USEDEFAULT, width, height)
        }
    };

    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            class,
            w!("Dynamic Taskbar Settings"),
            style,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(instance.into()),
            None,
        )?
    };
    unsafe {
        if !app_icon.is_invalid() {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(app_icon.0 as isize)));
        }
        if !app_icon_sm.is_invalid() {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(app_icon_sm.0 as isize)));
        }
    }
    apply_caption_theme(hwnd, &snapshot);
    let backdrop = GlassBackdrop::new(instance.into(), BackdropKind::Settings);
    let state = Box::new(RefCell::new(State {
        snapshot,
        renderer,
        acrylic: false,
        backdrop,
        transparency: crate::theme::transparency_enabled(),
        notify: Box::new(notify),
        page: Page::Taskbar,
        scale,
        controls: Vec::new(),
        hover: None,
        focus: None,
        keyboard_focus: false,
        pressed: None,
        slider_value: None,
        scroll_y: 0.0,
        max_scroll: 0.0,
        scrollbar: None,
        scroll_grab: None,
        open_dropdown: None,
        dropdown_trigger_rect: None,
        dropdown_menu_rect: None,
        dropdown_items: Vec::new(),
    }));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    }
    show_existing(hwnd);
    Ok(hwnd)
}

pub fn refresh(hwnd: HWND, snapshot: Snapshot) {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<State>;
    if let Some(state) = unsafe { ptr.as_ref() } {
        if let Ok(mut state) = state.try_borrow_mut() {
            if state.snapshot != snapshot {
                if state.snapshot.palette().kind != snapshot.palette().kind {
                    apply_caption_theme(hwnd, &snapshot);
                }
                state.snapshot = snapshot;
                state.sync_acrylic(hwnd, false);
                repaint(hwnd);
            }
        }
    }
}

fn settings_background(theme: ResolvedTheme) -> (u8, u8, u8) {
    match theme {
        ResolvedTheme::Light => (242, 242, 242),
        ResolvedTheme::Dark => (32, 32, 32),
    }
}

fn color_ref(rgb: (u8, u8, u8)) -> COLORREF {
    let (r, g, b) = rgb;
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

fn apply_caption_theme(hwnd: HWND, snapshot: &Snapshot) {
    let theme = snapshot.palette().kind;
    let dark = theme == ResolvedTheme::Dark;
    set_dark_frame(hwnd, dark);
    let caption = color_ref(settings_background(theme));
    let text = color_ref(if dark {
        (245, 245, 245)
    } else {
        (28, 28, 28)
    });
    set_dwm_attribute(hwnd, DWMWA_CAPTION_COLOR, &caption);
    set_dwm_attribute(hwnd, DWMWA_TEXT_COLOR, &text);
}

fn repaint(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

impl State {
    fn scroll_to(&mut self, offset: f32) {
        self.scroll_y = offset.clamp(0.0, self.max_scroll);
        self.open_dropdown = None;
        self.hover = None;
        if !matches!(self.focus, Some(Action::Navigate(_))) {
            self.focus = None;
        }
    }

    fn sync_acrylic(&mut self, hwnd: HWND, restack: bool) {
        let Some(backdrop) = &mut self.backdrop else { return };
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
        let dark = self.snapshot.palette().kind == ResolvedTheme::Dark;
        let mut client = RECT::default();
        let mut origin = POINT::default();
        let bounds = (visible && self.transparency
            && unsafe { GetClientRect(hwnd, &mut client) }.is_ok()
            && unsafe { ClientToScreen(hwnd, &mut origin) }.as_bool()
            && client.right > 0 && client.bottom > 0)
            .then_some(BackdropBounds {
                x: origin.x, y: origin.y, width: client.right, height: client.bottom,
                radius: 1,
            });
        let previous = self.acrylic;
        if bounds.is_none() {
            backdrop.hide();
            self.acrylic = false;
        } else if previous || set_client_alpha(hwnd, true) {
            self.acrylic = backdrop.update(hwnd, bounds, dark, restack);
            if !self.acrylic && !previous {
                set_client_alpha(hwnd, false);
            }
        }
        if previous != self.acrylic {
            if !self.acrylic { set_client_alpha(hwnd, false); }
            repaint(hwnd);
        }
    }

    fn render(&mut self, hwnd: HWND, dc: windows::Win32::Graphics::Gdi::HDC, screen: bool) {
        let mut client = RECT::default();
        if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
            return;
        }
        let (width, height) = (client.right, client.bottom);
        let dpi_scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
        let scale = dpi_scale
            .min(width as f32 / MIN_WIDTH)
            .min(height as f32 / MIN_HEIGHT);
        if scale <= 0.0 || !self.renderer.begin_frame(width, height, f64::from(scale)) {
            return;
        }
        self.scale = scale;
        self.controls.clear();
        self.scrollbar = None;
        self.dropdown_items.clear();
        self.dropdown_menu_rect = None;
        self.dropdown_trigger_rect = None;
        let pal = self.snapshot.palette();
        let dark = pal.kind == ResolvedTheme::Dark;
        let glass = self.acrylic && screen;
        let bg = settings_background(pal.kind);
        let background = rgba(bg.0, bg.1, bg.2, 1.0);
        let card = if glass && dark {
            rgba(255, 255, 255, 0.075)
        } else if glass {
            rgba(255, 255, 255, 0.58)
        } else if dark {
            rgba(43, 43, 43, 1.0)
        } else {
            rgba(250, 250, 250, 1.0)
        };
        let card_border = if dark {
            rgba(255, 255, 255, 0.075)
        } else {
            rgba(0, 0, 0, 0.10)
        };
        let surface = if dark {
            rgba(52, 52, 52, 1.0)
        } else {
            rgba(255, 255, 255, 1.0)
        };
        let button_hover = if dark {
            rgba(62, 62, 62, 1.0)
        } else {
            rgba(245, 245, 245, 1.0)
        };
        let nav_highlight = if dark {
            rgba(255, 255, 255, 0.075)
        } else {
            rgba(0, 0, 0, 0.052)
        };
        let track = if dark {
            rgba(255, 255, 255, 0.38)
        } else {
            rgba(0, 0, 0, 0.43)
        };
        let logical_w = width as f32 / scale;
        let logical_h = height as f32 / scale;
        let available_w = logical_w - NAV_WIDTH - PAGE_PADDING * 2.0;
        let content_w = available_w.min(MAX_CONTENT_WIDTH);
        let content_x = NAV_WIDTH + PAGE_PADDING + (available_w - content_w) * 0.5;
        let r = &self.renderer;
        if !glass {
            r.fill_rounded_rect(0.0, 0.0, logical_w, logical_h, 0.0, background);
        }

        r.draw_brand_icon(Rect::new(23.0, 25.0, 32.0, 32.0), 1.0);
        r.draw_text(
            "Dynamic Taskbar",
            &r.formats.bold_15,
            65.0,
            25.0,
            132.0,
            32.0,
            pal.text_primary,
            TextAlign::Left,
        );

        for (i, (page, icon)) in [
            (Page::Taskbar, "\u{E7F8}"),
            (Page::Tabs, "\u{E8A9}"),
            (Page::Appearance, "\u{E790}"),
            (Page::Integrations, "\u{E99A}"),
            (Page::Startup, "\u{E7E8}"),
        ]
        .into_iter()
        .enumerate()
        {
            let rect = Rect::new(14.0, 76.0 + i as f32 * 43.0, NAV_WIDTH - 26.0, 38.0);
            let action = Action::Navigate(page);
            if self.page == page || self.hover == Some(action) {
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0, nav_highlight);
            }
            if self.page == page {
                r.fill_rounded_rect(rect.x + 1.0, rect.y + 11.0, 3.0, 16.0, 1.5, pal.accent);
            }
            r.draw_text(
                icon,
                &r.formats.icon_16,
                rect.x + 12.0,
                rect.y,
                22.0,
                rect.h,
                if self.page == page {
                    pal.accent_text
                } else {
                    pal.text_secondary
                },
                TextAlign::Center,
            );
            r.draw_text(
                page.title(),
                &r.formats.settings_body,
                rect.x + 44.0,
                rect.y,
                rect.w - 52.0,
                rect.h,
                pal.text_primary,
                TextAlign::Left,
            );
            self.controls.push(Control { rect, action });
        }

        r.draw_text(
            self.page.title(),
            &r.formats.settings_title,
            content_x,
            18.0,
            content_w,
            48.0,
            pal.text_primary,
            TextAlign::Left,
        );
        let section = match self.page {
            Page::Taskbar => "Dock placement",
            Page::Tabs => "Sliding bar tabs",
            Page::Appearance => "Personalization",
            Page::Integrations => "Live Hub & AI",
            Page::Startup => "Session",
        };
        r.draw_text(
            section,
            &r.formats.semibold_13,
            content_x,
            83.0,
            content_w,
            22.0,
            pal.text_primary,
            TextAlign::Left,
        );

        if self.page == Page::Tabs {
            let reset_rect = Rect::new(content_x + content_w - 116.0, 77.0, 116.0, 28.0);
            let reset_action = Action::ResetPanelTabs;
            let reset_fill = if self.pressed == Some(reset_action) || self.hover == Some(reset_action) {
                button_hover
            } else {
                surface
            };
            r.fill_rounded_rect(reset_rect.x, reset_rect.y, reset_rect.w, reset_rect.h, 5.0, reset_fill);
            r.stroke_rounded_rect(reset_rect.x, reset_rect.y, reset_rect.w, reset_rect.h, 5.0, card_border, 1.0);
            r.draw_text(
                "Reset default",
                &r.formats.body_11_5,
                reset_rect.x + 6.0,
                reset_rect.y,
                reset_rect.w - 12.0,
                reset_rect.h,
                pal.text_primary,
                TextAlign::Center,
            );
            self.controls.push(Control {
                rect: reset_rect,
                action: reset_action,
            });

            let ordered = ordered_panel_tabs(&self.snapshot);
            let enabled_count = ordered.iter().filter(|t| t.2).count();
            let view_top = 110.0;
            let view_bot = (logical_h - 14.0).max(view_top + ROW_HEIGHT);
            let view_h = view_bot - view_top;
            let total_h = ordered.len() as f32 * (ROW_HEIGHT + ROW_SPACING) - ROW_SPACING;
            self.max_scroll = (total_h - view_h).max(0.0);
            self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);

            r.push_clip(content_x - 2.0, view_top, content_w + 4.0, view_h);
            for (i, &(key, tab, enabled)) in ordered.iter().enumerate() {
                let y = view_top + i as f32 * (ROW_HEIGHT + ROW_SPACING) - self.scroll_y;
                if y + ROW_HEIGHT < view_top || y > view_bot {
                    continue;
                }
                r.fill_rounded_rect(content_x, y, content_w, ROW_HEIGHT, 5.0, card);
                r.stroke_rounded_rect(content_x, y, content_w, ROW_HEIGHT, 5.0, card_border, 1.0);
                r.draw_text(
                    tab.icon(),
                    &r.formats.icon_16,
                    content_x + 14.0,
                    y,
                    25.0,
                    ROW_HEIGHT,
                    if enabled {
                        pal.text_primary
                    } else {
                        pal.text_secondary
                    },
                    TextAlign::Center,
                );

                let switch_x = content_x + content_w - 58.0;
                let switch_y = y + 22.0;
                let controls_left = if enabled { switch_x - 108.0 } else { switch_x - 56.0 };
                let text_x = content_x + 54.0;
                let text_w = (controls_left - text_x - 12.0).max(80.0);
                let detail = if tab == Tab::AiQuota && self.snapshot.quota_ai.is_empty() {
                    "Auto-hidden until an active-trackable AI agent is detected"
                } else {
                    tab.description()
                };
                r.draw_text(
                    tab.label(),
                    &r.formats.settings_body,
                    text_x,
                    y + 10.0,
                    text_w,
                    23.0,
                    pal.text_primary,
                    TextAlign::Left,
                );
                r.draw_text(
                    detail,
                    &r.formats.body_11_5,
                    text_x,
                    y + 32.0,
                    text_w,
                    20.0,
                    pal.text_secondary,
                    TextAlign::Left,
                );

                let row_interactable = y + 16.0 >= view_top - 4.0 && y + 48.0 <= view_bot + 4.0;
                if enabled {
                    let up_rect = Rect::new(switch_x - 104.0, y + 18.0, 28.0, 28.0);
                    let dn_rect = Rect::new(switch_x - 72.0, y + 18.0, 28.0, 28.0);
                    let can_up = i > 0;
                    let can_dn = i + 1 < enabled_count;
                    for (btn_rect, glyph, can_move, move_action) in [
                        (up_rect, "\u{E70E}", can_up, Action::MoveTab(key, -1)),
                        (dn_rect, "\u{E70D}", can_dn, Action::MoveTab(key, 1)),
                    ] {
                        let fill = if can_move
                            && (self.hover == Some(move_action) || self.pressed == Some(move_action))
                        {
                            button_hover
                        } else {
                            surface
                        };
                        r.fill_rounded_rect(btn_rect.x, btn_rect.y, btn_rect.w, btn_rect.h, 5.0, fill);
                        r.stroke_rounded_rect(
                            btn_rect.x,
                            btn_rect.y,
                            btn_rect.w,
                            btn_rect.h,
                            5.0,
                            card_border,
                            1.0,
                        );
                        r.draw_text(
                            glyph,
                            &r.formats.icon_11,
                            btn_rect.x,
                            btn_rect.y,
                            btn_rect.w,
                            btn_rect.h,
                            if can_move {
                                pal.text_primary
                            } else {
                                with_alpha(pal.text_secondary, 0.35)
                            },
                            TextAlign::Center,
                        );
                        if can_move && row_interactable {
                            self.controls.push(Control {
                                rect: btn_rect,
                                action: move_action,
                            });
                        }
                    }
                }

                let toggle_action = Action::ToggleTab(key);
                let sole_enabled = enabled && enabled_count <= 1;
                let state_label = if enabled { "On" } else { "Off" };
                let toggle_hit = Rect::new(switch_x - 38.0, y + 15.0, 82.0, 34.0);
                let switch_fill = if enabled {
                    if sole_enabled {
                        with_alpha(pal.accent, 0.55)
                    } else {
                        pal.accent
                    }
                } else if self.hover == Some(toggle_action) {
                    button_hover
                } else {
                    card
                };
                r.draw_text(
                    state_label,
                    &r.formats.settings_body,
                    switch_x - 40.0,
                    y + 15.0,
                    32.0,
                    34.0,
                    pal.text_primary,
                    TextAlign::Right,
                );
                r.fill_rounded_rect(switch_x, switch_y, 42.0, 20.0, 10.0, switch_fill);
                if !enabled {
                    r.stroke_rounded_rect(switch_x, switch_y, 42.0, 20.0, 10.0, track, 1.0);
                }
                let thumb_x = switch_x + if enabled { 26.0 } else { 4.0 };
                let thumb = if enabled && !dark {
                    rgba(255, 255, 255, 1.0)
                } else if enabled {
                    rgba(16, 16, 16, 1.0)
                } else {
                    pal.text_secondary
                };
                r.fill_rounded_rect(thumb_x, switch_y + 4.0, 12.0, 12.0, 6.0, thumb);
                if !sole_enabled && row_interactable {
                    self.controls.push(Control {
                        rect: toggle_hit,
                        action: toggle_action,
                    });
                }
            }
            r.pop_clip();
        }

        let edge_label = self.snapshot.taskbar_edge.label();
        let mode_detail = if matches!(self.snapshot.taskbar_edge, TaskbarEdge::Left | TaskbarEdge::Right) {
            "docked inside vertical taskbar"
        } else if self.snapshot.detected_gap {
            "Windows taskbar buttons detected"
        } else {
            "estimated taskbar gap"
        };
        let auto_hide_suffix = if self.snapshot.taskbar_auto_hide {
            " · auto-hide"
        } else {
            ""
        };
        let gap_detail = format!("{edge_label} taskbar · {mode_detail}{auto_hide_suffix}");
        let slot_detail = if matches!(self.snapshot.taskbar_edge, TaskbarEdge::Left | TaskbarEdge::Right) {
            "Where the dock sits along the vertical taskbar"
        } else if !self.snapshot.widgets_present {
            "Windows Widgets off — Auto replaces the Widgets spot"
        } else {
            "Replaces Widgets when off, or pick Left / Right gap"
        };
        let offset = format!("{} px", self.current_value(Action::Offset));
        let width_label = format!("{} px", self.current_value(Action::Width));
        let motion_detail = format!(
            "Match display ({} Hz) or limit motion frame rate",
            self.snapshot.display_hz
        );
        let rows: Vec<(&str, &str, &str, &str, Action)> = match self.page {
            Page::Taskbar => vec![
                (
                    "\u{E81E}",
                    "Alignment",
                    &gap_detail,
                    &self.snapshot.alignment,
                    Action::ToggleDropdown(DropdownId::Alignment),
                ),
                (
                    "\u{E76B}",
                    "Taskbar position",
                    slot_detail,
                    &self.snapshot.taskbar_slot,
                    Action::ToggleDropdown(DropdownId::TaskbarSlot),
                ),
                (
                    "\u{E8AB}",
                    "Horizontal offset",
                    "Move the dock along the taskbar",
                    &offset,
                    Action::Offset,
                ),
                (
                    "\u{E740}",
                    "Dock width",
                    "Space used by the dock when collapsed",
                    &width_label,
                    Action::Width,
                ),
                (
                    "\u{E7F4}",
                    "Fullscreen apps",
                    "Hide, shrink to a minimal edge bar, or stay visible over fullscreen apps",
                    &self.snapshot.fullscreen_mode,
                    Action::ToggleDropdown(DropdownId::FullscreenMode),
                ),
                (
                    "\u{E8A7}",
                    "Show live updates over fullscreen",
                    "Temporarily surface status updates and alerts over fullscreen apps",
                    if self.snapshot.hud_over_fullscreen {
                        "On"
                    } else {
                        "Off"
                    },
                    Action::HudOverFullscreen,
                ),
                (
                    "\u{E72C}",
                    "Detect taskbar gap",
                    "Measure the space between taskbar buttons",
                    "Detect again",
                    Action::Redetect,
                ),
            ],
            Page::Tabs => Vec::new(),
            Page::Appearance => vec![
                (
                    "\u{E790}",
                    "Theme",
                    "Colors for the panel and Settings",
                    &self.snapshot.theme,
                    Action::ToggleDropdown(DropdownId::Theme),
                ),
                (
                    "\u{E8FD}",
                    "Taskbar mode",
                    "Switch automatically during live events or stay fixed",
                    &self.snapshot.idle,
                    Action::ToggleDropdown(DropdownId::Idle),
                ),
                (
                    "\u{E80A}",
                    "Default when idle",
                    "Widget shown when no live activity is active",
                    &self.snapshot.idle_widget,
                    Action::ToggleDropdown(DropdownId::IdleWidget),
                ),
                (
                    "\u{E8B0}",
                    "Open on hover",
                    "Expand the dock when the pointer pauses over it",
                    if self.snapshot.hover_expand {
                        "On"
                    } else {
                        "Off"
                    },
                    Action::HoverExpand,
                ),
                (
                    "\u{E945}",
                    "Animation frame rate",
                    &motion_detail,
                    &self.snapshot.animation_fps,
                    Action::ToggleDropdown(DropdownId::AnimationFps),
                ),
            ],
            Page::Integrations => {
                let mut rows = vec![(
                    "\u{E71D}",
                    "Live app activities",
                    "Discord & calls, downloads, recordings, AI agents, To Do, and Email",
                    if self.snapshot.app_integrations {
                        "On"
                    } else {
                        "Off"
                    },
                    Action::AppIntegrations,
                )];
                if !self.snapshot.quota_ai.is_empty() {
                    rows.push((
                        "\u{E99A}",
                        "AI quota focus",
                        "Preferred AI agent shown on the collapsed taskbar pill",
                        &self.snapshot.ai_quota_primary,
                        Action::ToggleDropdown(DropdownId::AiQuotaPrimary),
                    ));
                }
                rows.push((
                    "\u{E72C}",
                    "Refresh AI quota",
                    &self.snapshot.ai_sources_summary,
                    "Refresh",
                    Action::RefreshAiQuota,
                ));
                rows.push((
                    "\u{EA8F}",
                    "Compact alerts",
                    "Low battery, high CPU/RAM, timer, Discord call, and AI agent alerts",
                    if self.snapshot.alert_banners {
                        "On"
                    } else {
                        "Off"
                    },
                    Action::AlertBanners,
                ));
                rows.push((
                    "\u{E77F}",
                    "Clipboard preview",
                    "Show a panel for copied screenshots, files, and HEX colors",
                    if self.snapshot.clipboard_hud {
                        "On"
                    } else {
                        "Off"
                    },
                    Action::ClipboardHud,
                ));
                rows
            }
            Page::Startup => vec![
                (
                    "\u{E7E8}",
                    "Run at sign-in",
                    "Start Dynamic Taskbar when you sign in to Windows",
                    if self.snapshot.startup { "On" } else { "Off" },
                    Action::Startup,
                ),
                (
                    "\u{E8BB}",
                    "Quit Dynamic Taskbar",
                    "Close the dock and its tray icon",
                    "Quit",
                    Action::Quit,
                ),
            ],
        };

        let view_top = 110.0;
        let view_bot = (logical_h - 14.0).max(view_top + ROW_HEIGHT);
        let view_h = view_bot - view_top;
        let mut extra_y = 0.0_f32;
        let mut row_ys = Vec::with_capacity(rows.len());
        for (i, &(_, _, _, _, action)) in rows.iter().enumerate() {
            if matches!(
                action,
                Action::ToggleDropdown(DropdownId::FullscreenMode) | Action::Redetect
            ) {
                extra_y += 36.0;
            }
            row_ys.push(view_top + i as f32 * (ROW_HEIGHT + ROW_SPACING) + extra_y);
        }
        let total_h = rows
            .last()
            .and_then(|_| row_ys.last())
            .map_or(0.0, |last_y| last_y + ROW_HEIGHT - view_top);
        if self.page != Page::Tabs {
            self.max_scroll = (total_h - view_h).max(0.0);
            self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll);
            r.push_clip(content_x - 4.0, view_top - 4.0, content_w + 8.0, view_h + 6.0);
        }

        for (i, &(icon, title, detail, label, action)) in rows.iter().enumerate() {
            let y = row_ys[i] - self.scroll_y;
            let section_header = match action {
                Action::ToggleDropdown(DropdownId::FullscreenMode) => Some("Fullscreen"),
                Action::Redetect => Some("Taskbar detection"),
                _ => None,
            };
            if let Some(hdr_title) = section_header {
                let hdr_y = y - 26.0;
                if hdr_y + 22.0 >= view_top && hdr_y <= view_bot {
                    r.draw_text(
                        hdr_title,
                        &r.formats.semibold_13,
                        content_x,
                        hdr_y,
                        content_w,
                        22.0,
                        pal.text_primary,
                        TextAlign::Left,
                    );
                }
            }
            if y + ROW_HEIGHT < view_top || y > view_bot {
                continue;
            }
            r.fill_rounded_rect(content_x, y, content_w, ROW_HEIGHT, 5.0, card);
            r.stroke_rounded_rect(content_x, y, content_w, ROW_HEIGHT, 5.0, card_border, 1.0);
            r.draw_text(
                icon,
                &r.formats.icon_16,
                content_x + 14.0,
                y,
                25.0,
                ROW_HEIGHT,
                pal.text_primary,
                TextAlign::Center,
            );

            let control_w = match action {
                Action::ToggleDropdown(_) => (content_w * 0.30).clamp(184.0, 214.0),
                _ => (content_w * 0.31).clamp(134.0, 210.0),
            };
            let control_x = content_x + content_w - control_w - 16.0;
            let text_x = content_x + 54.0;
            let text_w = control_x - text_x - 14.0;
            r.draw_text(
                title,
                &r.formats.settings_body,
                text_x,
                y + 10.0,
                text_w,
                23.0,
                pal.text_primary,
                TextAlign::Left,
            );
            r.draw_text(
                detail,
                &r.formats.body_11_5,
                text_x,
                y + 32.0,
                text_w,
                20.0,
                pal.text_secondary,
                TextAlign::Left,
            );
            let row_interactable = y + 14.0 >= view_top - 4.0 && y + ROW_HEIGHT - 12.0 <= view_bot + 4.0;
            let rect = Rect::new(control_x, y + 15.0, control_w, 34.0);
            if let Action::ToggleDropdown(drop_id) = action {
                let is_open = self.open_dropdown == Some(drop_id);
                let opts = dropdown_options(&self.snapshot, drop_id);
                let current_val = dropdown_current_value(&self.snapshot, drop_id);
                let display_label = opts
                    .iter()
                    .find(|(v, _, _)| *v == current_val)
                    .map(|(_, l, _)| l.as_str())
                    .or_else(|| opts.first().map(|(_, l, _)| l.as_str()))
                    .unwrap_or(label);

                let box_fill = if is_open || self.hover == Some(action) || self.pressed == Some(action) {
                    button_hover
                } else {
                    surface
                };
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0, box_fill);
                r.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0, card_border, 1.0);
                let bottom_line = if is_open {
                    pal.accent
                } else if dark {
                    rgba(255, 255, 255, 0.16)
                } else {
                    rgba(0, 0, 0, 0.18)
                };
                r.fill_rounded_rect(
                    rect.x + 1.0,
                    rect.y + rect.h - 1.5,
                    rect.w - 2.0,
                    if is_open { 2.0 } else { 1.0 },
                    0.5,
                    bottom_line,
                );
                r.draw_text(
                    display_label,
                    &r.formats.settings_body,
                    rect.x + 12.0,
                    rect.y,
                    (rect.w - 38.0).max(20.0),
                    rect.h,
                    pal.text_primary,
                    TextAlign::Left,
                );
                r.draw_text(
                    if is_open { "\u{E70E}" } else { "\u{E70D}" },
                    &r.formats.icon_11,
                    rect.x + rect.w - 26.0,
                    rect.y,
                    16.0,
                    rect.h,
                    pal.text_secondary,
                    TextAlign::Center,
                );
                if is_open && row_interactable {
                    self.dropdown_trigger_rect = Some(rect);
                }
                if row_interactable {
                    self.controls.push(Control { rect, action });
                }
                continue;
            }
            if let Some((min, max, _)) = action.slider_range() {
                let t = (self.current_value(action) - min) as f32 / (max - min) as f32;
                r.draw_text(
                    label,
                    &r.formats.semibold_11_5,
                    rect.x,
                    y + 9.0,
                    rect.w,
                    20.0,
                    pal.text_primary,
                    TextAlign::Right,
                );
                r.fill_rounded_rect(rect.x, y + 39.0, rect.w, 4.0, 2.0, track);
                if t > 0.0 {
                    r.fill_rounded_rect(rect.x, y + 39.0, rect.w * t, 4.0, 2.0, pal.accent);
                }
                let thumb_x = rect.x + rect.w * t;
                r.fill_rounded_rect(thumb_x - 10.0, y + 31.0, 20.0, 20.0, 10.0, surface);
                r.stroke_rounded_rect(thumb_x - 10.0, y + 31.0, 20.0, 20.0, 10.0, card_border, 1.0);
                r.fill_rounded_rect(thumb_x - 5.0, y + 36.0, 10.0, 10.0, 5.0, pal.accent);
            } else if matches!(
                action,
                Action::HoverExpand
                    | Action::HudOverFullscreen
                    | Action::AppIntegrations
                    | Action::AlertBanners
                    | Action::ClipboardHud
                    | Action::Startup
            ) {
                let on = label == "On";
                let switch_x = rect.x + rect.w - 42.0;
                let switch_y = y + 22.0;
                let fill = if on {
                    pal.accent
                } else if self.hover == Some(action) {
                    button_hover
                } else {
                    card
                };
                r.draw_text(
                    label,
                    &r.formats.settings_body,
                    switch_x - 54.0,
                    rect.y,
                    42.0,
                    rect.h,
                    pal.text_primary,
                    TextAlign::Right,
                );
                r.fill_rounded_rect(switch_x, switch_y, 42.0, 20.0, 10.0, fill);
                if !on {
                    r.stroke_rounded_rect(switch_x, switch_y, 42.0, 20.0, 10.0, track, 1.0);
                }
                let thumb_x = switch_x + if on { 26.0 } else { 4.0 };
                let thumb = if on && !dark {
                    rgba(255, 255, 255, 1.0)
                } else if on {
                    rgba(16, 16, 16, 1.0)
                } else {
                    pal.text_secondary
                };
                r.fill_rounded_rect(thumb_x, switch_y + 4.0, 12.0, 12.0, 6.0, thumb);
            } else {
                let fill = if self.pressed == Some(action) || self.hover == Some(action) {
                    button_hover
                } else {
                    surface
                };
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 6.0, fill);
                r.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, 5.0, card_border, 1.0);
                r.draw_text(
                    label,
                    &r.formats.settings_body,
                    rect.x + 6.0,
                    rect.y,
                    rect.w - 12.0,
                    rect.h,
                    pal.text_primary,
                    TextAlign::Center,
                );
            }
            if row_interactable {
                self.controls.push(Control { rect, action });
            }
        }
        if self.page != Page::Tabs {
            r.pop_clip();
        }
        self.scrollbar = Scrollbar::new(content_x + content_w + 8.0, view_top, view_h, self.scroll_y, self.max_scroll);
        if let Some(bar) = self.scrollbar {
            bar.paint(r, card_border, if self.scroll_grab.is_some() { pal.accent } else { track });
        }

        if let Some(control) = self
            .controls
            .iter()
            .find(|c| self.keyboard_focus && Some(c.action) == self.focus)
        {
            let rect = control.rect;
            r.stroke_rounded_rect(
                rect.x - 2.0,
                rect.y - 2.0,
                rect.w + 4.0,
                rect.h + 4.0,
                8.0,
                pal.accent,
                1.5,
            );
        }

        if let (Some(drop_id), Some(trigger)) = (self.open_dropdown, self.dropdown_trigger_rect) {
            let opts = dropdown_options(&self.snapshot, drop_id);
            let current_val = dropdown_current_value(&self.snapshot, drop_id);
            let menu_rect = compute_dropdown_menu_rect(trigger, opts.len(), logical_w, logical_h);
            self.dropdown_menu_rect = Some(menu_rect);

            r.fill_rounded_rect(
                menu_rect.x - 2.0,
                menu_rect.y + 4.0,
                menu_rect.w + 4.0,
                menu_rect.h + 2.0,
                9.0,
                rgba(0, 0, 0, if dark { 0.36 } else { 0.14 }),
            );
            r.fill_rounded_rect(
                menu_rect.x - 1.0,
                menu_rect.y + 2.0,
                menu_rect.w + 2.0,
                menu_rect.h + 1.0,
                8.5,
                rgba(0, 0, 0, if dark { 0.22 } else { 0.08 }),
            );

            let menu_bg = if dark {
                rgba(44, 44, 44, 0.99)
            } else {
                rgba(252, 252, 252, 0.99)
            };
            let menu_border = if dark {
                rgba(255, 255, 255, 0.12)
            } else {
                rgba(0, 0, 0, 0.12)
            };
            r.fill_rounded_rect(menu_rect.x, menu_rect.y, menu_rect.w, menu_rect.h, 8.0, menu_bg);
            r.stroke_rounded_rect(menu_rect.x, menu_rect.y, menu_rect.w, menu_rect.h, 8.0, menu_border, 1.0);

            for (idx, (val, label, choice_action)) in opts.into_iter().enumerate() {
                let item_y = menu_rect.y + 4.0 + idx as f32 * 34.0;
                if item_y + 32.0 > menu_rect.y + menu_rect.h {
                    break;
                }
                let item_rect = Rect::new(menu_rect.x + 4.0, item_y, menu_rect.w - 8.0, 32.0);
                let selected = val == current_val;
                let hovered = self.hover == Some(choice_action);
                if selected || hovered {
                    let fill = if selected { nav_highlight } else { button_hover };
                    r.fill_rounded_rect(item_rect.x, item_rect.y, item_rect.w, item_rect.h, 5.0, fill);
                }
                if selected {
                    r.fill_rounded_rect(
                        item_rect.x + 2.0,
                        item_rect.y + 8.0,
                        3.0,
                        16.0,
                        1.5,
                        pal.accent,
                    );
                }
                r.draw_text(
                    &label,
                    &r.formats.settings_body,
                    item_rect.x + 12.0,
                    item_rect.y,
                    (item_rect.w - 18.0).max(20.0),
                    item_rect.h,
                    pal.text_primary,
                    TextAlign::Left,
                );
                self.dropdown_items.push(Control {
                    rect: item_rect,
                    action: choice_action,
                });
            }
        }
        self.renderer.end_and_copy_to(dc, width, height);
    }

    fn control_at(&self, x: f32, y: f32) -> Option<&Control> {
        if self.open_dropdown.is_some() {
            if let Some(hit) = self
                .dropdown_items
                .iter()
                .find(|control| control.rect.contains(x, y))
            {
                return Some(hit);
            }
            if self
                .dropdown_trigger_rect
                .is_some_and(|rect| rect.contains(x, y))
            {
                return self
                    .controls
                    .iter()
                    .find(|control| control.rect.contains(x, y));
            }
            return None;
        }
        self.controls
            .iter()
            .find(|control| control.rect.contains(x, y))
    }

    fn current_value(&self, action: Action) -> i32 {
        if self.pressed == Some(action) {
            if let Some(value) = self.slider_value {
                return value;
            }
        }
        match action {
            Action::Offset => self.snapshot.offset,
            Action::Width => self.snapshot.width,
            _ => 0,
        }
    }

    fn position_slider(&mut self, action: Action, x: f32) {
        if let Some((min, max, _)) = action.slider_range() {
            if let Some(control) = self.controls.iter().find(|c| c.action == action) {
                let portion = ((x - control.rect.x) / control.rect.w).clamp(0.0, 1.0);
                self.slider_value = Some(min + (portion * (max - min) as f32).round() as i32);
            }
        }
    }

    fn apply_value(&self, action: Action, value: i32) {
        match action {
            Action::Offset => (self.notify)(UiCommand::SetOffset(value)),
            Action::Width => (self.notify)(UiCommand::SetPillWidth(value)),
            _ => {}
        }
    }

    fn activate(&mut self, action: Action) {
        if let Some(parent_id) = action.dropdown_parent() {
            self.open_dropdown = None;
            self.focus = Some(Action::ToggleDropdown(parent_id));
        }
        let command = match action {
            Action::Navigate(page) => {
                self.open_dropdown = None;
                self.scroll_y = 0.0;
                self.max_scroll = 0.0;
                self.scrollbar = None;
                self.page = page;
                self.focus = Some(action);
                return;
            }
            Action::ToggleDropdown(id) => {
                self.open_dropdown = if self.open_dropdown == Some(id) {
                    None
                } else {
                    Some(id)
                };
                self.focus = Some(action);
                return;
            }
            Action::Alignment(mode) => UiCommand::SetAlignMode(mode.into()),
            Action::TaskbarSlot(slot) => UiCommand::SetTaskbarSlot(slot.into()),
            Action::FullscreenMode(mode) => UiCommand::SetFullscreenMode(mode.into()),
            Action::HudOverFullscreen => UiCommand::ToggleHudOverFullscreen,
            Action::Redetect => UiCommand::RealignGap,
            Action::ToggleTab(key) => UiCommand::TogglePanelTab(key.into()),
            Action::MoveTab(key, delta) => UiCommand::MovePanelTab(key.into(), delta),
            Action::ResetPanelTabs => UiCommand::ResetPanelTabs,
            Action::Theme(theme) => UiCommand::SetTheme(theme.into()),
            Action::Idle(mode) => UiCommand::SetIdleMode(mode.into()),
            Action::IdleWidget(widget) => UiCommand::SetIdleWidget(widget.into()),
            Action::HoverExpand => UiCommand::ToggleHoverExpand,
            Action::AnimationFps(mode) => UiCommand::SetAnimationFps(mode.into()),
            Action::AppIntegrations => UiCommand::ToggleAppIntegrations,
            Action::AlertBanners => UiCommand::ToggleAlertBanners,
            Action::ClipboardHud => UiCommand::ToggleClipboardHud,
            Action::AiQuotaPrimary(provider) => UiCommand::SetAiQuotaPrimary(provider.into()),
            Action::RefreshAiQuota => UiCommand::RefreshAiQuota,
            Action::Startup => UiCommand::ToggleStartup,
            Action::Quit => UiCommand::QuitApp,
            Action::Offset | Action::Width => return,
        };
        (self.notify)(command);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_GETMINMAXINFO {
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let scale = dpi as f32 / 96.0;
        let mut frame = RECT {
            right: (MIN_WIDTH * scale).ceil() as i32,
            bottom: (MIN_HEIGHT * scale).ceil() as i32,
            ..Default::default()
        };
        unsafe {
            if AdjustWindowRectExForDpi(
                &mut frame,
                WS_OVERLAPPEDWINDOW,
                false,
                Default::default(),
                dpi,
            )
            .is_ok()
            {
                let limits = &mut *(lp.0 as *mut MINMAXINFO);
                limits.ptMinTrackSize.x = frame.right - frame.left;
                limits.ptMinTrackSize.y = frame.bottom - frame.top;
            }
        }
        return LRESULT(0);
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut RefCell<State>;
    let Some(state) = (unsafe { ptr.as_ref() }) else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> LRESULT {
        match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Ok(mut state) = state.try_borrow_mut() {
                state.render(hwnd, dc, true);
            }
            unsafe {
                let _ = EndPaint(hwnd, &ps);
            }
        }
        WM_PRINTCLIENT => {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.render(hwnd, HDC(wp.0 as *mut c_void), false);
            }
        }
        WM_SETTINGCHANGE | WM_DWMCOMPOSITIONCHANGED => {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.transparency = crate::theme::transparency_enabled();
                apply_caption_theme(hwnd, &state.snapshot);
                state.sync_acrylic(hwnd, true);
                repaint(hwnd);
            }
        }
        WM_WINDOWPOSCHANGED => {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.sync_acrylic(hwnd, true);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => repaint(hwnd),
        WM_DPICHANGED => unsafe {
            let bounds = &*(lp.0 as *const RECT);
            let _ = SetWindowPos(
                hwnd,
                None,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOZORDER,
            );
            repaint(hwnd);
        },
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let Ok(mut state) = state.try_borrow_mut() else {
                if msg == WM_LBUTTONUP {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                return LRESULT(0);
            };
            let (x, y) = crate::pointer_position(lp, f64::from(state.scale));
            if let Some(grab) = state.scroll_grab {
                if let Some(bar) = state.scrollbar {
                    let offset = bar.offset_at(y - grab, state.max_scroll);
                    state.scroll_to(offset);
                }
                if msg == WM_LBUTTONUP {
                    state.scroll_grab = None;
                    drop(state);
                    unsafe { let _ = ReleaseCapture(); }
                }
                repaint(hwnd);
                return LRESULT(0);
            }
            if msg == WM_LBUTTONDOWN && state.pressed.is_none()
                && let Some(bar) = state.scrollbar.filter(|bar| bar.hit(x, y))
            {
                state.keyboard_focus = false;
                if (bar.thumb.y..=bar.thumb.y + bar.thumb.h).contains(&y) {
                    state.scroll_grab = Some(y - bar.thumb.y);
                    let offset = state.scroll_y;
                    state.scroll_to(offset);
                    drop(state);
                    unsafe { SetCapture(hwnd); }
                } else {
                    let direction = if y < bar.thumb.y { -1.0 } else { 1.0 };
                    let offset = state.scroll_y + direction * bar.page_step();
                    state.scroll_to(offset);
                }
                repaint(hwnd);
                return LRESULT(0);
            }
            let hit = state.control_at(x, y).map(|control| control.action);
            match msg {
                WM_MOUSEMOVE => {
                    let old_hover = state.hover;
                    state.hover = hit;
                    if let Some(action) = state.pressed {
                        state.position_slider(action, x);
                    }
                    if state.hover != old_hover || state.slider_value.is_some() {
                        repaint(hwnd);
                    }
                    let mut tracker = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    unsafe {
                        let _ = TrackMouseEvent(&mut tracker);
                    }
                }
                WM_LBUTTONDOWN => {
                    if state.open_dropdown.is_some() && hit.is_none() {
                        state.open_dropdown = None;
                        state.pressed = None;
                        state.hover = None;
                        drop(state);
                        repaint(hwnd);
                        return LRESULT(0);
                    }
                    state.pressed = hit;
                    state.focus = hit;
                    state.keyboard_focus = false;
                    if let Some(action) = hit {
                        state.position_slider(action, x);
                    }
                    drop(state);
                    if hit.is_some() {
                        unsafe {
                            SetCapture(hwnd);
                        }
                    }
                    repaint(hwnd);
                }
                _ => {
                    if let Some(action) = state.pressed {
                        state.position_slider(action, x);
                    }
                    if let Some(action) = state.pressed.take() {
                        if let Some(value) = state.slider_value.take() {
                            state.apply_value(action, value);
                        } else if hit == Some(action) {
                            state.activate(action);
                        }
                    }
                    drop(state);
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    repaint(hwnd);
                }
            }
        }
        WM_MOUSELEAVE => {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.hover = None;
                repaint(hwnd);
            }
        }
        WM_MOUSEWHEEL => {
            if let Ok(mut state) = state.try_borrow_mut() {
                if state.scroll_grab.is_none() && state.pressed.is_none() {
                    let delta = f32::from((wp.0 >> 16) as i16);
                    let offset = state.scroll_y - delta * (SCROLL_STEP / 120.0);
                    state.scroll_to(offset);
                    repaint(hwnd);
                }
            }
        }
        WM_CAPTURECHANGED => {
            if let Ok(mut state) = state.try_borrow_mut() {
                state.pressed = None;
                state.slider_value = None;
                state.scroll_grab = None;
                repaint(hwnd);
            }
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            if let Ok(mut state) = state.try_borrow_mut() {
                if state.open_dropdown.is_some() {
                    state.open_dropdown = None;
                    state.hover = None;
                    drop(state);
                    repaint(hwnd);
                    return LRESULT(0);
                }
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        WM_KEYDOWN => {
            let Ok(mut state) = state.try_borrow_mut() else {
                return LRESULT(0);
            };
            match wp.0 as u16 {
                key if key == VK_TAB.0 => {
                    state.open_dropdown = None;
                    state.keyboard_focus = true;
                    let count = state.controls.len();
                    if count > 0 {
                        let backwards = unsafe { GetKeyState(VK_SHIFT.0.into()) } < 0;
                        let index = state
                            .controls
                            .iter()
                            .position(|c| Some(c.action) == state.focus);
                        let next = match (index, backwards) {
                            (Some(i), true) => (i + count - 1) % count,
                            (Some(i), false) => (i + 1) % count,
                            (None, true) => count - 1,
                            (None, false) => 0,
                        };
                        state.focus = Some(state.controls[next].action);
                    }
                }
                key if (key == VK_UP.0 || key == VK_DOWN.0) && state.open_dropdown.is_some() => {
                    state.keyboard_focus = true;
                    let count = state.dropdown_items.len();
                    if count > 0 {
                        let up = key == VK_UP.0;
                        let index = state
                            .dropdown_items
                            .iter()
                            .position(|c| Some(c.action) == state.focus || Some(c.action) == state.hover);
                        let next = match (index, up) {
                            (Some(i), true) => (i + count - 1) % count,
                            (Some(i), false) => (i + 1) % count,
                            (None, true) => count - 1,
                            (None, false) => 0,
                        };
                        let action = state.dropdown_items[next].action;
                        state.focus = Some(action);
                        state.hover = Some(action);
                    }
                }
                key if state.scroll_grab.is_none() && state.pressed.is_none() && state.max_scroll > 0.0
                    && [VK_UP, VK_DOWN, VK_PRIOR, VK_NEXT, VK_HOME, VK_END].iter().any(|vk| vk.0 == key) => {
                    let page_step = state.scrollbar.map_or(SCROLL_STEP, |bar| bar.page_step());
                    let offset = match key {
                        key if key == VK_UP.0 => state.scroll_y - SCROLL_STEP,
                        key if key == VK_DOWN.0 => state.scroll_y + SCROLL_STEP,
                        key if key == VK_PRIOR.0 => state.scroll_y - page_step,
                        key if key == VK_NEXT.0 => state.scroll_y + page_step,
                        key if key == VK_HOME.0 => 0.0,
                        key if key == VK_END.0 => state.max_scroll,
                        _ => state.scroll_y,
                    };
                    state.scroll_to(offset);
                }
                key if key == VK_RETURN.0 || key == VK_SPACE.0 => {
                    if let Some(action) = state.focus {
                        state.activate(action);
                    }
                }
                key if key == VK_LEFT.0 || key == VK_RIGHT.0 => {
                    if let Some(action) = state.focus {
                        if let Some((min, max, step)) = action.slider_range() {
                            let delta = if key == VK_LEFT.0 { -step } else { step };
                            state.apply_value(
                                action,
                                (state.current_value(action) + delta).clamp(min, max),
                            );
                        }
                    }
                }
                _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            }
            repaint(hwnd);
        }
        WM_CLOSE => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        WM_NCDESTROY => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            return DefWindowProcW(hwnd, msg, wp, lp);
        },
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
        LRESULT(0)
    }))
    .unwrap_or(LRESULT(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_quota::AiProvider;

    #[test]
    fn settings_scrollbar_drag_reaches_top_and_bottom() {
        let bar = Scrollbar::new(880.0, 110.0, 412.0, 73.0, 190.0).unwrap();
        assert!(bar.hit(878.0, bar.thumb.y));
        assert!(!bar.hit(860.0, bar.thumb.y));
        assert!((bar.offset_at(bar.thumb.y, 190.0) - 73.0).abs() < 0.001);
        assert_eq!(bar.offset_at(0.0, 190.0), 0.0);
        assert_eq!(bar.offset_at(600.0, 190.0), 190.0);
        assert!(Scrollbar::new(880.0, 110.0, 412.0, 0.0, 0.0).is_none());
    }

    #[test]
    fn settings_window_scrolls_to_the_last_taskbar_control() {
        use windows::Win32::Graphics::Gdi::UpdateWindow;
        use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

        struct Ole;
        impl Drop for Ole {
            fn drop(&mut self) {
                unsafe { OleUninitialize(); }
            }
        }
        struct SettingsWindow(HWND);
        impl Drop for SettingsWindow {
            fn drop(&mut self) {
                close(self.0);
            }
        }

        unsafe { OleInitialize(None).unwrap(); }
        let _ole = Ole;
        let window = SettingsWindow(open(HWND::default(), test_snapshot(Vec::new()), |_| {}).unwrap());
        let hwnd = window.0;
        let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<State>;
        let state = unsafe { &*state_ptr };
        let paint = || unsafe { let _ = UpdateWindow(hwnd); };
        let send = |message, wp, lp| unsafe {
            SendMessageW(hwnd, message, Some(WPARAM(wp)), Some(LPARAM(lp)));
        };
        paint();
        let (bar, scale, limit) = {
            let state = state.borrow();
            assert_eq!(state.scroll_y, 0.0);
            (state.scrollbar.unwrap(), state.scale, state.max_scroll)
        };

        send(WM_MOUSEWHEEL, usize::from((-120_i16) as u16) << 16, 0);
        assert_eq!(state.borrow().scroll_y, SCROLL_STEP.min(limit));
        send(WM_KEYDOWN, usize::from(VK_HOME.0), 0);
        assert_eq!(state.borrow().scroll_y, 0.0);
        paint();

        let pointer = |y: f32| {
            let x = ((bar.track.x + bar.track.w / 2.0) * scale).round() as u16;
            let y = (y * scale).round() as i16 as u16;
            (u32::from(x) | (u32::from(y) << 16)) as isize
        };
        send(WM_LBUTTONDOWN, 1, pointer(bar.thumb.y + 12.0));
        assert!(state.borrow().scroll_grab.is_some());
        send(WM_MOUSEMOVE, 1, pointer(bar.track.y + bar.track.h));
        send(WM_LBUTTONUP, 0, pointer(bar.track.y + bar.track.h));
        paint();
        let state = state.borrow();
        assert_eq!(state.scroll_y, limit);
        assert!(state.scroll_grab.is_none());
        assert!(state.controls.iter().any(|control| control.action == Action::Redetect));
    }

    fn test_snapshot(quota_ai: Vec<AiProvider>) -> Snapshot {
        Snapshot::new(
            &AppConfig::default(),
            false,
            (0.0, 0.4, 0.8),
            true,
            true,
            TaskbarEdge::Bottom,
            false,
            "Auto-detected".into(),
            quota_ai,
            144,
        )
    }

    #[test]
    fn dropdown_options_preserve_all_detected_ai_providers_and_display_hz() {
        let snap = test_snapshot(vec![
            AiProvider::Codex,
            AiProvider::Antigravity,
            AiProvider::Claude,
            AiProvider::Gemini,
            AiProvider::DeepSeek,
            AiProvider::Grok,
        ]);
        let fps = dropdown_options(&snap, DropdownId::AnimationFps);
        assert_eq!(fps[0].1, "Display (144 Hz)");
        assert_eq!(fps.len(), 5);

        let idle_opts = dropdown_options(&snap, DropdownId::IdleWidget);
        assert!(idle_opts.iter().any(|(k, l, _)| *k == "nothing" && l == "Nothing"));

        let slot_opts = dropdown_options(&snap, DropdownId::TaskbarSlot);
        assert_eq!(
            slot_opts.iter().map(|(k, _, _)| *k).collect::<Vec<_>>(),
            vec!["auto", "widgets", "left", "right"]
        );

        let fs_opts = dropdown_options(&snap, DropdownId::FullscreenMode);
        assert_eq!(
            fs_opts.iter().map(|(k, _, _)| *k).collect::<Vec<_>>(),
            vec!["hide", "line", "keep"]
        );

        let ai = dropdown_options(&snap, DropdownId::AiQuotaPrimary);
        assert_eq!(ai.len(), 7);
        assert_eq!(ai[0].0, "auto");
        assert_eq!(ai[6].1, "Grok");

        for &id in &[
            DropdownId::Alignment,
            DropdownId::TaskbarSlot,
            DropdownId::FullscreenMode,
            DropdownId::Theme,
            DropdownId::Idle,
            DropdownId::IdleWidget,
            DropdownId::AnimationFps,
            DropdownId::AiQuotaPrimary,
        ] {
            for (_, _, action) in dropdown_options(&snap, id) {
                assert_eq!(action.dropdown_parent(), Some(id));
            }
        }

        // With no AI quota detected, Settings hides AI in IdleWidget and leaves only Auto in AiQuotaPrimary
        let no_quota_snap = test_snapshot(Vec::new());
        assert!(!dropdown_options(&no_quota_snap, DropdownId::IdleWidget)
            .iter()
            .any(|(k, _, _)| *k == "ai_quota"));
        assert_eq!(dropdown_options(&no_quota_snap, DropdownId::AiQuotaPrimary).len(), 1);
    }

    #[test]
    fn dropdown_menu_flips_upward_near_window_bottom() {
        let normal = compute_dropdown_menu_rect(Rect::new(660.0, 125.0, 180.0, 34.0), 4, 908.0, 536.0);
        assert!(normal.y > 125.0 + 34.0);
        assert!(normal.y + normal.h <= 526.0);

        let bottom_trigger = Rect::new(660.0, 460.0, 180.0, 34.0);
        let flipped = compute_dropdown_menu_rect(bottom_trigger, 5, 908.0, 536.0);
        assert!(flipped.y + flipped.h <= bottom_trigger.y);
        assert!(flipped.y >= 10.0);
    }

    #[test]
    fn panel_tabs_order_lists_enabled_first_then_disabled() {
        let mut cfg = AppConfig::default();
        cfg.enabled_tabs = vec!["apps".into(), "media".into(), "timer".into()];
        let snap = Snapshot::new(
            &cfg,
            false,
            (0.0, 0.4, 0.8),
            true,
            false,
            TaskbarEdge::Bottom,
            false,
            "Auto-detected".into(),
            Vec::new(),
            60,
        );
        let ordered = ordered_panel_tabs(&snap);
        let keys: Vec<(&str, bool)> = ordered.iter().map(|&(k, _, en)| (k, en)).collect();
        assert_eq!(
            keys,
            vec![
                ("apps", true),
                ("media", true),
                ("timer", true),
                ("shelf", false),
                ("system", false),
                ("ai_quota", false),
            ]
        );
    }
}
