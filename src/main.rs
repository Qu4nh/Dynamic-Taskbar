#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_requests;
mod ai_quota;
mod app_icon;
mod config;
mod discord;
mod discord_voice;
mod file_drop;
mod hardware_hud;
mod launcher;
mod lyrics;
mod material;
mod media;
mod notify_hook;
mod render;
mod settings;
mod shelf;
mod single_instance;
mod spring;
mod sysmon;
mod taskbar;
mod theme;
mod timer;
mod ui;
mod windows_activity;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{CloseHandle, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::Ole::{DROPEFFECT_MOVE, OleInitialize, OleUninitialize, RevokeDragDrop};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentProcess, INFINITE,
    SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, MOD_CONTROL, RegisterHotKey, ReleaseCapture, SetCapture, TrackMouseEvent,
    TME_LEAVE, TRACKMOUSEEVENT, UnregisterHotKey, VK_CONTROL, VK_ESCAPE, VK_V,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, ICON_BIG, ICON_SMALL, IDC_ARROW,
    IDC_HAND, KillTimer, LoadCursorW, MSG, PostMessageW, PostQuitMessage, RegisterClassExW,
    SW_HIDE, SW_SHOWNOACTIVATE, SendMessageW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, GWLP_USERDATA, HMENU, WA_INACTIVE,
    WM_ACTIVATE, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DROPFILES, WM_DWMCOLORIZATIONCOLORCHANGED, WM_DWMCOMPOSITIONCHANGED,
    WM_ENDSESSION, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCDESTROY, WM_QUERYENDSESSION, WM_SETICON, WM_SETCURSOR, WM_SETTINGCHANGE,
    WM_TIMER, WindowFromPoint, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use config::AppConfig;
use file_drop::{DropTrigger, FileDrag, TRIGGER_CAPTURE_ENDED, TRIGGER_CAPTURE_STARTED, WM_DROP_TRIGGER};
use launcher::make_launcher_item;
use media::{MediaCommand, MediaInput, MediaRequest, MediaState};
use render::D2dRenderer;
use sysmon::{SysMonCollector, SystemStats};
use taskbar::{DockWindowBounds, TaskbarGap};
use timer::TimerState;
use ui::{
    AlertBanner, AlertCommand, AlertIcon, AlertTone, DockAppearance, FileDragUpdate, FileTile,
    Tab, UiCommand, UiController, EXPANDED_H_LOGICAL, EXPANDED_W_LOGICAL,
};

const WM_APP_WAKE: u32 = WM_APP + 1;
const TIMER_HOVER_EXPAND: usize = 2;
const TIMER_POINTER_LEAVE: usize = 5;
const TIMER_DROP_TRIGGER_HIDE: usize = 6;
const TIMER_LOCK_KEYS: usize = 7;
const TIMER_UI_REDRAW: usize = 8;
const LOCK_KEYS_POLL_MS: u32 = 250;
const HOVER_DWELL_MS: u32 = 95;
const POINTER_LEAVE_MS: u32 = 240;
const TIMER_DRAG_LEAVE: usize = 3;
const WM_APP_DEACTIVATED: u32 = WM_APP + 2;
const TIMER_NOTICE: usize = 4;
const TIMER_NOTICE_MS: u32 = 4_000;
const HOTKEY_PASTE_SHELF: i32 = 1;
const WM_APP_FRAME: u32 = WM_APP + 4;

static FRAME_PENDING: AtomicBool = AtomicBool::new(false);

thread_local! {
    static PENDING_WAKE: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AnimationRate {
    Idle,
    ProgressOnly,
    Ambient,
    LyricSweep,
    Full,
}

impl AnimationRate {
    fn effective_fps(self, match_display: bool, target_fps: u32, display_hz: u32) -> Option<u32> {
        let full_fps = if match_display {
            display_hz
        } else {
            target_fps.min(display_hz)
        }
        .max(1);
        match self {
            Self::Idle => None,
            Self::ProgressOnly => Some(full_fps.min(4).max(1)),
            Self::Ambient => Some(full_fps.min(30).max(1)),
            Self::LyricSweep => Some(full_fps.min(60).max(1)),
            Self::Full => Some(full_fps),
        }
    }
}

struct PacerState {
    rate: AnimationRate,
    match_display: bool,
    target_fps: u32,
    display_hz: u32,
    stop: bool,
}

struct FramePacer {
    shared: Arc<(Mutex<PacerState>, Condvar)>,
}

impl FramePacer {
    fn new(wake_hwnd: SendHwnd, match_display: bool, target_fps: u32, display_hz: u32) -> Self {
        let shared = Arc::new((
            Mutex::new(PacerState {
                rate: AnimationRate::Idle,
                match_display,
                target_fps: target_fps.max(30),
                display_hz: display_hz.clamp(30, 360),
                stop: false,
            }),
            Condvar::new(),
        ));
        let thread_shared = Arc::clone(&shared);
        std::thread::spawn(move || run_frame_pacer(thread_shared, wake_hwnd));
        Self { shared }
    }

    fn set_rate(&self, rate: AnimationRate) {
        if let Ok(mut guard) = self.shared.0.lock() {
            if guard.rate != rate {
                let waking = guard.rate == AnimationRate::Idle || rate > guard.rate;
                guard.rate = rate;
                if waking {
                    FRAME_PENDING.store(false, Ordering::Release);
                }
                self.shared.1.notify_all();
            }
        }
    }

    fn configure(&self, match_display: bool, target_fps: u32, display_hz: u32) {
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.match_display = match_display;
            guard.target_fps = target_fps.max(30);
            guard.display_hz = display_hz.clamp(30, 360);
            if guard.rate != AnimationRate::Idle {
                self.shared.1.notify_all();
            }
        }
    }
}

impl Drop for FramePacer {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.stop = true;
            self.shared.1.notify_all();
        }
    }
}

fn wait_high_res(timer: windows::Win32::Foundation::HANDLE, wait: Duration) {
    let nanos = wait.as_nanos().clamp(500_000, 500_000_000);
    if !timer.is_invalid() {
        let due_100ns = -((nanos / 100) as i64).max(1);
        unsafe {
            if SetWaitableTimer(timer, &due_100ns, 0, None, None, false).is_ok() {
                let _ = WaitForSingleObject(timer, INFINITE);
                return;
            }
        }
    }
    std::thread::sleep(wait);
}

fn run_frame_pacer(shared: Arc<(Mutex<PacerState>, Condvar)>, wake_hwnd: SendHwnd) {
    let timer = unsafe {
        CreateWaitableTimerExW(
            None,
            PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            TIMER_ALL_ACCESS.0,
        )
        .unwrap_or_default()
    };
    let mut next_deadline = Instant::now();

    loop {
        let (rate, match_display, target_fps, display_hz) = {
            let Ok(mut guard) = shared.0.lock() else { break };
            while guard.rate == AnimationRate::Idle && !guard.stop {
                guard = match shared.1.wait(guard) {
                    Ok(g) => g,
                    Err(_) => return,
                };
                next_deadline = Instant::now();
            }
            if guard.stop {
                break;
            }
            (guard.rate, guard.match_display, guard.target_fps, guard.display_hz)
        };

        let Some(fps) = rate.effective_fps(match_display, target_fps, display_hz) else {
            continue;
        };
        let interval = Duration::from_nanos(1_000_000_000 / u64::from(fps));
        let now = Instant::now();
        next_deadline += interval;
        if next_deadline <= now {
            next_deadline = now + interval;
        }
        let remaining = next_deadline.saturating_duration_since(now);
        let mut interrupted = false;
        if remaining > Duration::from_millis(35) {
            if let Ok(mut guard) = shared.0.lock() {
                let mut left = next_deadline.saturating_duration_since(Instant::now());
                while guard.rate == rate && !guard.stop && !left.is_zero() {
                    let (g, res) = match shared.1.wait_timeout(guard, left) {
                        Ok(pair) => pair,
                        Err(_) => return,
                    };
                    guard = g;
                    if guard.rate != rate || guard.stop {
                        interrupted = true;
                        break;
                    }
                    if res.timed_out() {
                        break;
                    }
                    left = next_deadline.saturating_duration_since(Instant::now());
                }
            }
        } else if remaining >= Duration::from_micros(400) {
            wait_high_res(timer, remaining);
        }

        if interrupted {
            next_deadline = Instant::now();
            continue;
        }

        let still_active = shared
            .0
            .lock()
            .is_ok_and(|g| g.rate != AnimationRate::Idle && !g.stop);
        if still_active && !FRAME_PENDING.swap(true, Ordering::AcqRel) {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(wake_hwnd.0 as *mut _)),
                    WM_APP_FRAME,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    if !timer.is_invalid() {
        unsafe {
            let _ = CloseHandle(timer);
        }
    }
}

#[derive(Clone, Copy)]
struct SendHwnd(isize);

impl SendHwnd {
    fn wake(self) {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(self.0 as *mut _)),
                WM_APP_WAKE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

enum WorkerEvent {
    MediaUpdate(MediaState),
    LyricsUpdate(u64, lyrics::Result),
    MediaCommandRejected,
    FileDrag(FileDrag),
    SettingsAction(UiCommand),
    StatsUpdate(SystemStats),
    ConnectedAppsUpdate(
        windows_activity::WindowsActivities,
        windows_activity::ConnectedApps,
        Option<PathBuf>,
    ),
    AudioOutputChanged(hardware_hud::AudioOutputDevice),
    BluetoothEvent(hardware_hud::BluetoothEvent),
    NotifyHookUpdate(Option<notify_hook::NotifyPayload>),
    AiQuotaUpdate(ai_quota::AiQuotaState),
    AgentRequestUpdate(Option<agent_requests::AgentRequest>),
    TimerTick,
    TaskbarCheck(TaskbarGap, bool),
    PickedShelfFiles(Vec<PathBuf>),
    DroppedUrlSaved(Result<PathBuf, String>),
    PickedShortcutTarget(String, bool),
    TrayClick,
    MenuAction(MenuId),
}

struct TrayHandles {
    _tray: Option<TrayIcon>,
    item_pin: CheckMenuItem,
    item_startup: CheckMenuItem,
    id_toggle: MenuId,
    id_pin: MenuId,
    id_settings: MenuId,
    id_realign: MenuId,
    id_startup: MenuId,
    id_quit: MenuId,
}

struct AppContext {
    hwnd: HWND,
    config: AppConfig,
    media: MediaState,
    media_synced_at: Instant,
    media_seek_hold: Option<(f64, Instant)>,
    stats: SystemStats,
    timer: TimerState,
    gap: TaskbarGap,
    bounds: DockWindowBounds,
    system_light: bool,
    apps_light: bool,
    color_prevalence: bool,
    sys_accent: (f32, f32, f32),
    taskbar_surface: theme::TaskbarSurface,
    last_surface_sample: Instant,

    ui: UiController,
    renderer: D2dRenderer,

    worker_rx: Receiver<WorkerEvent>,
    worker_tx: Sender<WorkerEvent>,
    media_cmd_tx: Arc<Sender<MediaInput>>,
    discord_cmd_tx: Sender<discord::DiscordAudioCommand>,
    lyrics_tx: Sender<(u64, lyrics::Track)>,
    ai_quota_refresh_tx: Sender<()>,
    prev_discord_in_call: bool,
    lyrics_track: Option<lyrics::Track>,
    lyrics_result: Option<lyrics::Result>,
    lyrics_id: u64,
    tray: TrayHandles,

    anim_rate: AnimationRate,
    last_rendered_media_bucket: Option<(u32, i32)>,
    redraw_timer_deadline: Option<Instant>,
    display_hz: u32,
    frame_pacer: FramePacer,
    tracking_mouse: bool,
    hover_timer_active: bool,
    paste_hotkey_registered: bool,
    collapse_cooldown_until: Instant,
    drag_restore_tab: Option<Tab>,
    settings_hwnd: HWND,
    dialog_open: bool,
    fullscreen_active: bool,
    hidden_for_autohide: bool,
    dock_hidden: bool,
    lock_keys: hardware_hud::LockKeyState,
    display_mode: (u32, u32, u32),
    last_clock_minute: u64,
    clipboard_listener_registered: bool,
    shelf_self_copy_until: Instant,
    prev_privacy: Option<hardware_hud::PrivacyState>,
    ai_quota_initialized: bool,
    ai_quota_warned: HashMap<(ai_quota::AiProvider, u64), u8>,
    last_topmost_refresh: Instant,
    last_trim: Instant,
    drop_trigger: Option<DropTrigger>,
    outbound_tile_drag: Rc<Cell<bool>>,
    prev_power: Option<(bool, bool, Option<u8>)>,
    low_battery_warned: bool,
    critical_battery_warned: bool,
    full_battery_warned: bool,
    high_cpu_streak: u8,
    high_ram_streak: u8,
    last_cpu_alert: Option<Instant>,
    last_ram_alert: Option<Instant>,
    dismissed_agent_requests: Vec<String>,
}

fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSizeEx(
            GetCurrentProcess(),
            usize::MAX,
            usize::MAX,
            SETPROCESSWORKINGSETSIZEEX_FLAGS(0),
        );
    }
}

impl AppContext {
    fn has_thin_line_signal(&self) -> bool {
        (self.media.active && self.media.is_playing)
            || self.ui.connected_apps.call.is_some()
            || self.ui.connected_apps.discord.call.is_some()
            || self.ui.connected_apps.recording.is_some()
            || self.ui.connected_apps.download.is_some()
            || self.ui.connected_apps.win_process.is_some()
            || self.timer.is_in_progress()
            || self.timer.stopwatch_running
    }

    fn is_thin_line_mode(&self) -> bool {
        self.fullscreen_active
            && self.config.fullscreen_mode == "line"
            && !self.ui.expanded
            && !self.ui.target_expanded
            && !self.ui.is_alert_visible()
            && self.has_thin_line_signal()
    }

    fn should_hide_for_fullscreen(&self) -> bool {
        if !self.fullscreen_active || self.ui.expanded || self.ui.target_expanded {
            return false;
        }
        if self.config.fullscreen_mode == "keep" {
            return false;
        }
        if self.config.hud_over_fullscreen && self.ui.is_alert_visible() {
            return false;
        }
        if self.config.fullscreen_mode == "line" {
            return !self.has_thin_line_signal();
        }
        true
    }

    fn is_dock_hidden(&self) -> bool {
        self.should_hide_for_fullscreen() || self.hidden_for_autohide
    }

    fn should_hide_for_autohide(&self) -> bool {
        self.gap.auto_hide
            && self.gap.taskbar_hidden
            && !self.ui.expanded
            && !self.ui.target_expanded
            && !self.ui.pinned
            && !self.ui.is_dragging
            && !self.ui.is_alert_visible()
    }

    fn sync_window_visibility(&mut self, fullscreen_override: Option<bool>) -> bool {
        if let Some(fs) = fullscreen_override {
            self.fullscreen_active = fs;
        }
        self.hidden_for_autohide = self.should_hide_for_autohide();
        let now_hidden = self.is_dock_hidden();
        let changed = now_hidden != self.dock_hidden;
        self.dock_hidden = now_hidden;
        if changed {
            self.sync_drop_trigger();
            self.sync_paste_hotkey();
            unsafe {
                let _ = ShowWindow(
                    self.hwnd,
                    if now_hidden { SW_HIDE } else { SW_SHOWNOACTIVATE },
                );
            }
            if !now_hidden {
                taskbar::ensure_topmost(self.hwnd.0 as isize);
                if !self.gap.taskbar_hidden {
                    self.refresh_taskbar_surface(false);
                }
                return true;
            }
        }
        false
    }

    fn maybe_trim_working_set(&mut self, min_interval: Duration) {
        if self.last_trim.elapsed() >= min_interval {
            self.last_trim = Instant::now();
            trim_working_set();
        }
    }

    fn sync_drop_trigger(&mut self) {
        let hidden = self.is_dock_hidden();
        if let Some(trigger) = self.drop_trigger.as_mut() {
            let enabled = !hidden && !self.dialog_open && !self.outbound_tile_drag.get();
            trigger.sync(self.hwnd, enabled.then(|| taskbar::drop_trigger_bounds(&self.gap, &self.bounds)));
        }
    }

    fn sample_current_taskbar_surface(&self) -> Option<theme::TaskbarSurface> {
        if self.is_dock_hidden() || self.gap.taskbar_hidden {
            return None;
        }
        let expanded_bounds = taskbar::compute_window_bounds(
            &self.gap,
            &self.effective_config(),
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let (span_left, span_right) = ui::panel_horizontal_span_px(&expanded_bounds, self.gap.dpi_scale);
        let (span_top, span_bottom) = if expanded_bounds.direction.is_vertical_taskbar() {
            ui::panel_vertical_span_px(&expanded_bounds, self.gap.dpi_scale)
        } else {
            (expanded_bounds.y, expanded_bounds.y + expanded_bounds.height)
        };
        theme::sample_taskbar_surface(
            self.gap.edge,
            self.gap.taskbar_left,
            self.gap.taskbar_top,
            self.gap.taskbar_right,
            self.gap.taskbar_bottom,
            span_left,
            span_right,
            span_top,
            span_bottom,
            self.gap.dpi_scale,
        )
    }

    fn refresh_taskbar_surface(&mut self, allow_fallback: bool) -> bool {
        let prev = self.taskbar_surface;
        self.last_surface_sample = Instant::now();
        if let Some(surface) = self.sample_current_taskbar_surface() {
            self.taskbar_surface = surface;
        } else if allow_fallback {
            self.taskbar_surface = theme::TaskbarSurface::fallback(
                self.system_light,
                self.color_prevalence,
                self.sys_accent,
            );
        }
        self.taskbar_surface.max_delta(&prev) > 0.008
    }

    fn render_now(&mut self) {
        self.sync_drop_trigger();
        if self.is_dock_hidden() {
            self.schedule_ui_redraw();
            self.set_animation_rate(self.desired_animation_rate());
            return;
        }
        self.refresh_lyrics();
        let mut effective_media = self.media.clone();
        effective_media.position_secs = self.media.position_after(self.media_synced_at.elapsed());
        let lyrics_result = self.lyrics_track.as_ref()
            .filter(|track| track.matches(&self.media))
            .and(self.lyrics_result.as_ref());

        let thin_line_mode = self.is_thin_line_mode();
        if self.renderer.begin_frame(
            self.bounds.width,
            self.bounds.height,
            self.gap.dpi_scale,
        ) {
            if !self.ui.has_motion() && !thin_line_mode && !self.ui.lyrics_open && !self.ui.has_toast() {
                self.renderer.cache_compact_meter();
            }
            self.ui.render(
                &mut self.renderer,
                &self.bounds,
                &self.config,
                &effective_media,
                lyrics_result,
                &self.stats,
                &self.timer,
                &self.gap,
                DockAppearance {
                    system_light: self.system_light,
                    taskbar_surface: Some(self.taskbar_surface),
                    accent: self.sys_accent,
                    thin_line_mode,
                },
            );
            self.renderer.end_and_present(
                self.hwnd,
                self.bounds.x,
                self.bounds.y,
                self.bounds.width,
                self.bounds.height,
                self.gap.dpi_scale.max(0.5) as f32,
            );
            self.last_rendered_media_bucket = media_progress_bucket(&effective_media);
        }
        self.schedule_ui_redraw();
        self.set_animation_rate(self.desired_animation_rate());
    }

    fn animated_media_surface(&self) -> bool {
        let has_timed_lyrics = self.lyrics_result.as_ref().and_then(|result| result.as_ref().ok())
            .is_some_and(|data| data.sync != lyrics::Sync::Static);
        self.media.active && self.media.is_playing
            && (self.ui.has_animated_media_surface(has_timed_lyrics) || self.is_thin_line_mode())
    }

    fn desired_animation_rate(&self) -> AnimationRate {
        let lyrics_sync = self
            .lyrics_result
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map(|data| data.sync);
        resolve_animation_rate(
            self.is_dock_hidden(),
            self.ui.has_motion(),
            self.media.active,
            self.media.is_playing,
            self.ui.lyrics_open,
            lyrics_sync,
            self.ui.target_expanded,
            self.ui.active_tab,
            self.ui.shows_compact_lyrics_bar(),
            self.renderer.has_playback_meter(),
            self.animated_media_surface(),
        )
    }

    fn schedule_ui_redraw(&mut self) {
        let now = Instant::now();
        let deadline = self.ui.next_redraw_deadline(!self.is_dock_hidden());
        if deadline == self.redraw_timer_deadline {
            return;
        }
        self.redraw_timer_deadline = deadline;
        unsafe {
            if let Some(deadline) = deadline {
                let ms = deadline.saturating_duration_since(now)
                    .as_micros().div_ceil(1_000).clamp(1, u128::from(u32::MAX)) as u32;
                if SetTimer(Some(self.hwnd), TIMER_UI_REDRAW, ms, None) == 0 {
                    self.redraw_timer_deadline = None;
                }
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_UI_REDRAW);
            }
        }
    }

    fn advance_ui_frame(&mut self, allow_meter_patch: bool) {
        let was_moving = self.ui.has_motion();
        let had_toast = self.ui.has_toast();
        let had_alert = self.ui.alert.is_some();
        let (_, collapsed_done) = self.ui.step(self.media.active && self.media.is_playing);
        let overlay_changed =
            (had_toast && !self.ui.has_toast()) || (had_alert && self.ui.alert.is_none());
        if collapsed_done {
            self.recompute_bounds(false);
            self.sync_window_visibility(None);
            self.maybe_trim_working_set(Duration::from_secs(30));
        }
        let mut probe_media = self.media.clone();
        probe_media.position_secs = self.media.position_after(self.media_synced_at.elapsed());
        let progress_changed = media_progress_bucket(&probe_media) != self.last_rendered_media_bucket;
        let lyrics_surface_active = self.media.active
            && self.media.is_playing
            && self.ui.lyrics_open
            && self
                .lyrics_result
                .as_ref()
                .and_then(|res| res.as_ref().ok())
                .is_some_and(|data| data.sync != lyrics::Sync::Static);
        let progress_visible =
            (self.ui.target_expanded && self.ui.active_tab == Tab::Media) || self.is_thin_line_mode();
        if allow_meter_patch
            && !was_moving
            && !collapsed_done
            && !overlay_changed
            && !self.ui.has_motion()
            && !self.is_dock_hidden()
            && !lyrics_surface_active
            && (!progress_changed || !progress_visible)
        {
            if self.renderer.has_playback_meter() {
                if self.renderer.present_meter_frame(self.hwnd, self.ui.meter_phase()) {
                    self.set_animation_rate(self.desired_animation_rate());
                    return;
                }
            } else if !progress_changed {
                self.set_animation_rate(self.desired_animation_rate());
                return;
            }
        }
        self.render_now();
    }

    fn refresh_lyrics(&mut self) {
        if !self.ui.lyrics_open {
            return;
        }
        if self.lyrics_track.as_ref().is_some_and(|track| track.matches(&self.media)) {
            return;
        }
        let next_track = lyrics::Track::from_media(&self.media);
        if next_track.is_none() && self.lyrics_track.is_none() && self.lyrics_result.is_none() {
            return;
        }
        self.lyrics_id = self.lyrics_id.wrapping_add(1);
        self.lyrics_track = next_track;
        self.lyrics_result = None;
        self.ui.reset_lyrics_scroll();
        if let Some(track) = self.lyrics_track.clone() {
            if self.lyrics_tx.send((self.lyrics_id, track)).is_err() {
                self.lyrics_result = Some(Err(lyrics::LookupError::Unavailable));
            }
        }
    }

    fn set_animation_rate(&mut self, rate: AnimationRate) {
        if rate != self.anim_rate {
            if self.anim_rate == AnimationRate::Idle && rate != AnimationRate::Idle {
                self.ui.reset_anim_clock();
            }
            self.frame_pacer.set_rate(rate);
            self.anim_rate = rate;
        }
    }

    fn apply_animation_pacing(&mut self) {
        let hz = taskbar::detect_display_refresh_hz(self.hwnd.0 as isize);
        self.display_hz = hz;
        let (match_display, target_fps) = self.config.resolved_animation_fps(hz);
        self.frame_pacer.configure(match_display, target_fps, hz);
    }

    fn track_pointer_leave(&mut self) {
        if !self.tracking_mouse {
            let mut tracker = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            self.tracking_mouse = unsafe { TrackMouseEvent(&mut tracker).is_ok() };
        }
    }

    fn dock_pointer(&self) -> Option<(f32, f32)> {
        let mut point = POINT::default();
        unsafe {
            GetCursorPos(&mut point).ok()?;
            if WindowFromPoint(point) != self.hwnd || !ScreenToClient(self.hwnd, &mut point).as_bool() {
                return None;
            }
        }
        let scale = self.gap.dpi_scale.max(0.5) as f32;
        Some((point.x as f32 / scale, point.y as f32 / scale))
    }

    fn timer_finished(&mut self) {
        timer::play_completion_beep();
        self.set_hover_timer(false);
        self.present_alert(ui::AlertBanner {
            id: "timer_done".into(),
            icon: ui::AlertIcon::Glyph("\u{E73E}"),
            tone: ui::AlertTone::Amber,
            title: "Timer Finished".into(),
            subtitle: self.timer.mode.clone(),
            badge: Some("Done".into()),
            actions: vec![
                ui::AlertButton {
                    label: "+5 min".into(),
                    command: ui::AlertCommand::TimerAdd5m,
                },
                ui::AlertButton {
                    label: "Dismiss".into(),
                    command: ui::AlertCommand::Dismiss,
                },
            ],
            expires_at: Some(Instant::now() + Duration::from_secs(20)),
            click_command: None,
        });
        if !self.ui.alert.as_ref().is_some_and(|alert| alert.id == "timer_done") {
            self.ui.show_timer_notice(Duration::from_millis(u64::from(TIMER_NOTICE_MS)));
            unsafe { let _ = SetTimer(Some(self.hwnd), TIMER_NOTICE, TIMER_NOTICE_MS, None); }
        }
    }

    fn clear_timer_notice(&mut self) {
        self.ui.clear_timer_notice();
        unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_NOTICE); }
    }

    fn record_dismissed_agent_id(&mut self, req_id: &str) {
        if !self.dismissed_agent_requests.iter().any(|s| s == req_id) {
            if self.dismissed_agent_requests.len() >= 48 {
                self.dismissed_agent_requests.remove(0);
            }
            self.dismissed_agent_requests.push(req_id.to_string());
        }
    }

    fn dismiss_and_record_agent_alert(&mut self) {
        if let Some(req_id) = self
            .ui
            .alert
            .as_ref()
            .and_then(|a| a.id.strip_prefix("agent_"))
            .map(ToOwned::to_owned)
        {
            self.record_dismissed_agent_id(&req_id);
        }
        self.ui.dismiss_alert();
    }

    fn present_alert(&mut self, banner: AlertBanner) {
        if self.config.alert_banners {
            self.present_notice(banner);
        }
    }

    fn present_notice(&mut self, banner: AlertBanner) {
        let fs_blocked = self.fullscreen_active
            && self.config.fullscreen_mode != "keep"
            && !self.config.hud_over_fullscreen;
        if fs_blocked || self.ui.target_expanded {
            return;
        }
        if self.ui.alert.as_ref().is_some_and(|current| {
            !current.actions.is_empty()
                && (banner.actions.is_empty()
                    || (banner.id.starts_with("clipboard_screenshot_")
                        && !current.id.starts_with("clipboard_screenshot_")))
        }) {
            return;
        }
        self.ui.show_alert(banner);
        self.recompute_bounds(self.ui.expanded);
        self.sync_window_visibility(None);
        taskbar::ensure_topmost(self.hwnd.0 as isize);
        self.render_now();
    }

    fn open_or_focus_ai_provider(&self, provider: ai_quota::AiProvider) {
        let hwnd_opt = self.ui.connected_apps.ai_window(provider).map(|(hwnd, _)| hwnd);
        if !hwnd_opt.is_some_and(windows_activity::focus_window) {
            launcher::launch_target(provider.usage_url());
        }
    }

    fn open_or_focus_discord(&mut self) {
        let focused = self
            .ui
            .connected_apps
            .discord
            .hwnd
            .is_some_and(windows_activity::focus_window);
        let opened = focused
            || self
                .ui
                .connected_apps
                .discord
                .launch_targets()
                .into_iter()
                .any(|t| launcher::launch_target(&t));
        if !opened {
            self.ui.show_toast("Could not open Discord");
        } else if !self.ui.pinned {
            self.request_collapse();
        }
    }

    fn toggle_discord_mute(&mut self) {
        if let Some(ref mut dcall) = self.ui.connected_apps.discord.call {
            if !dcall.can_control_audio {
                self.ui.show_toast("Open Discord audio to control mic");
            } else if dcall.deafened {
                dcall.deafened = false;
                dcall.mic_muted = false;
            } else {
                dcall.mic_muted = !dcall.mic_muted;
            }
        }
        let _ = self
            .discord_cmd_tx
            .send(discord::DiscordAudioCommand::ToggleMute);
    }

    fn toggle_discord_deafen(&mut self) {
        if let Some(ref mut dcall) = self.ui.connected_apps.discord.call {
            if !dcall.can_control_audio {
                self.ui.show_toast("Open Discord audio to control sound");
            } else if dcall.deafened {
                dcall.deafened = false;
                dcall.mic_muted = false;
            } else {
                dcall.deafened = true;
                dcall.mic_muted = true;
            }
        }
        let _ = self
            .discord_cmd_tx
            .send(discord::DiscordAudioCommand::ToggleDeafen);
    }

    fn effective_config(&self) -> AppConfig {
        let mut cfg = self.config.clone();
        if self.ui.lyrics_open && self.media.active {
            cfg.pill_width = cfg.pill_width.max(380);
        }
        cfg
    }

    fn recompute_bounds(&mut self, expanded: bool) {
        let cfg = self.effective_config();
        self.bounds = if expanded {
            taskbar::compute_window_bounds(&self.gap, &cfg, true, EXPANDED_W_LOGICAL, EXPANDED_H_LOGICAL)
        } else if let Some((aw, ah)) = self.ui.active_alert_canvas_size() {
            taskbar::compute_window_bounds(&self.gap, &cfg, true, aw, ah)
        } else {
            taskbar::compute_window_bounds(&self.gap, &cfg, false, EXPANDED_W_LOGICAL, EXPANDED_H_LOGICAL)
        };
        self.ui.sync_collapsed_size(
            self.bounds.pill_width_logical as f32,
            self.bounds.pill_height_logical as f32,
        );
    }

    fn set_hover_timer(&mut self, enabled: bool) {
        if enabled == self.hover_timer_active {
            return;
        }
        unsafe {
            if enabled {
                self.hover_timer_active =
                    SetTimer(Some(self.hwnd), TIMER_HOVER_EXPAND, HOVER_DWELL_MS, None) != 0;
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_HOVER_EXPAND);
                self.hover_timer_active = false;
            }
        }
    }

    fn sync_paste_hotkey(&mut self) {
        let want = self.ui.target_expanded
            && !self.is_dock_hidden()
            && !self.dialog_open
            && (!self.ui.pinned || self.tracking_mouse);
        if want && !self.paste_hotkey_registered {
            if unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_PASTE_SHELF, MOD_CONTROL, u32::from(VK_V.0)) }.is_ok() {
                self.paste_hotkey_registered = true;
            }
        } else if !want && self.paste_hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_PASTE_SHELF);
            }
            self.paste_hotkey_registered = false;
        }
    }

    fn paste_clipboard_to_shelf(&mut self, expected_sequence: Option<u32>) -> bool {
        let pasted = match shelf::read_clipboard_for_shelf(self.hwnd, expected_sequence) {
            Ok(Some(shelf::ClipboardPaste::Screenshot(path))) => {
                let _ = self.add_shelf_files(vec![path.clone()]);
                self.ui.active_tab = Tab::Shelf;
                let path_str = path.to_string_lossy().to_string();
                self.shelf_self_copy_until = Instant::now() + Duration::from_millis(750);
                let _ = shelf::copy_files_to_clipboard(self.hwnd, std::slice::from_ref(&path_str));
                self.ui.show_toast("Screenshot saved to Shelf · Ready to paste/drag");
                true
            }
            Ok(Some(shelf::ClipboardPaste::Files(paths))) => {
                let added = self.add_shelf_files(paths);
                self.ui.active_tab = Tab::Shelf;
                self.ui.show_toast(if added {
                    "Added files to Shelf"
                } else {
                    "Already on Shelf"
                });
                true
            }
            Ok(None) => {
                self.ui.show_toast("Clipboard has no image or files");
                false
            }
            Err(_) => {
                self.ui.show_toast("Could not read clipboard");
                false
            }
        };
        self.render_now();
        pasted
    }

    fn request_expand(&mut self, activate: bool, tab: Option<Tab>) {
        self.set_hover_timer(false);
        unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_POINTER_LEAVE); }
        self.ui.begin_expand(tab);
        if self.ui.active_tab == Tab::AiQuota {
            let _ = self.ai_quota_refresh_tx.send(());
        }
        self.recompute_bounds(true);
        self.sync_window_visibility(None);
        if !self.gap.taskbar_hidden && self.last_surface_sample.elapsed() >= Duration::from_secs(5) {
            self.refresh_taskbar_surface(false);
        }
        if activate {
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        taskbar::ensure_topmost(self.hwnd.0 as isize);
        self.render_now();
        if self.dock_pointer().is_some() {
            self.tracking_mouse = false;
            self.track_pointer_leave();
        }
        self.sync_paste_hotkey();
    }

    fn request_collapse(&mut self) {
        self.set_hover_timer(false);
        unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_POINTER_LEAVE); }
        self.collapse_cooldown_until = Instant::now() + Duration::from_millis(380);
        self.ui.begin_collapse(
            self.bounds.pill_width_logical as f32,
            self.bounds.pill_height_logical as f32,
        );
        self.sync_paste_hotkey();
        self.render_now();
    }

    fn settings_snapshot(&self) -> settings::Snapshot {
        let quota_ai = self
            .ui
            .ai_quota
            .panel_providers()
            .into_iter()
            .map(|p| p.provider)
            .collect();
        settings::Snapshot::new(
            &self.config,
            self.apps_light,
            self.sys_accent,
            self.gap.detected_via_uia,
            self.gap.widgets_present,
            self.gap.edge,
            self.gap.auto_hide,
            self.ui.ai_quota.source_summary(),
            quota_ai,
            self.display_hz,
        ).with_cover_accent(self.ui.cover_accent())
    }

    fn open_settings(&mut self) {
        if settings::show_existing(self.settings_hwnd) {
            return;
        }

        self.request_collapse();
        let tx = self.worker_tx.clone();
        let wake = SendHwnd(self.hwnd.0 as isize);
        match settings::open(self.hwnd, self.settings_snapshot(), move |action| {
            let _ = tx.send(WorkerEvent::SettingsAction(action));
            wake.wake();
        }) {
            Ok(hwnd) => self.settings_hwnd = hwnd,
            Err(_) => self.ui.show_toast("Could not open Settings"),
        }
    }

    fn send_media_command(&self, command: MediaCommand) {
        let _ = self.media_cmd_tx.send(MediaInput::Command(MediaRequest {
            session_id: self.media.session_id,
            command,
        }));
    }

    fn seek_media(&mut self, target_secs: f64) {
        let clamped = if self.media.duration_secs > 0.0 {
            target_secs.clamp(0.0, self.media.duration_secs)
        } else {
            target_secs.max(0.0)
        };
        self.media.position_secs = clamped;
        self.media_synced_at = Instant::now();
        self.media_seek_hold = Some((clamped, Instant::now() + Duration::from_millis(800)));
        self.send_media_command(MediaCommand::Seek(clamped));
        self.render_now();
    }

    fn handle_file_drag(&mut self, event: FileDrag) {
        match event {
            FileDrag::Enter => {
                unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_DRAG_LEAVE); }
                if !self.ui.is_dragging {
                    self.drag_restore_tab = self.ui.target_expanded.then_some(self.ui.active_tab);
                    self.ui.is_dragging = true;
                    self.request_expand(false, Some(Tab::Shelf));
                }
            }
            FileDrag::Leave => {
                if self.ui.is_dragging {
                    unsafe { let _ = SetTimer(Some(self.hwnd), TIMER_DRAG_LEAVE, 260, None); }
                }
            }
            FileDrag::Drop(paths) => {
                unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_DRAG_LEAVE); }
                self.ui.is_dragging = false;
                self.drag_restore_tab = None;
                self.add_shelf_files(paths);
                self.request_expand(true, Some(Tab::Shelf));
            }
            FileDrag::DropUrl(url) => {
                unsafe { let _ = KillTimer(Some(self.hwnd), TIMER_DRAG_LEAVE); }
                self.ui.is_dragging = false;
                self.drag_restore_tab = None;
                self.request_expand(true, Some(Tab::Shelf));
                self.ui.show_toast("Saving image to Shelf…");
                let tx = self.worker_tx.clone();
                let wake = SendHwnd(self.hwnd.0 as isize);
                std::thread::spawn(move || {
                    let res = shelf::download_url_to_captures(&url);
                    let _ = tx.send(WorkerEvent::DroppedUrlSaved(res));
                    wake.wake();
                });
            }
        }
    }

    fn end_file_drag(&mut self) {
        self.ui.is_dragging = false;
        if let Some(tab) = self.drag_restore_tab.take() {
            self.ui.active_tab = tab;
            self.render_now();
        } else {
            self.request_collapse();
        }
    }

    fn add_shelf_files(&mut self, paths: Vec<PathBuf>) -> bool {
        let before = self.config.shelf_items.len();
        if !shelf::add_paths(&mut self.config.shelf_items, paths) {
            return false;
        }
        let added = self.config.shelf_items.len().saturating_sub(before);
        self.ui.animate_shelf_additions(&self.config.shelf_items[..added]);
        let _ = self.config.save();
        true
    }

    fn remove_file_tile(&mut self, file: &FileTile) {
        if let Some((index, item)) = shelf::remove_item(&mut self.config.shelf_items, &file.id) {
            self.ui.animate_shelf_removal(index, item);
            let _ = self.config.save();
        }
    }

    fn process_ui_commands(&mut self, cmds: Vec<UiCommand>) {
        for cmd in cmds {
            match cmd {
                UiCommand::OpenPill(tab) => {
                    if tab == Tab::Timer {
                        self.clear_timer_notice();
                    }
                    self.request_expand(true, Some(tab));
                }
                UiCommand::OpenSettings => self.open_settings(),
                UiCommand::ToggleLyrics => {
                    self.ui.lyrics_open = !self.ui.lyrics_open;
                    self.ui.reset_lyrics_scroll();
                    self.recompute_bounds(self.ui.expanded);
                }
                UiCommand::RetryLyrics => self.lyrics_track = None,
                UiCommand::OpenLyricsLink(url) => { launcher::launch_target(&url); },
                UiCommand::SetPinned(p) => {
                    self.ui.pinned = p;
                    self.tray.item_pin.set_checked(p);
                    self.sync_paste_hotkey();
                    self.sync_window_visibility(None);
                }
                UiCommand::MediaPrev => {
                    self.send_media_command(MediaCommand::Previous);
                }
                UiCommand::MediaToggle => {
                    self.send_media_command(MediaCommand::TogglePlayPause);
                }
                UiCommand::MediaNext => {
                    self.send_media_command(MediaCommand::Next);
                }
                UiCommand::MediaSeek(secs) => {
                    self.seek_media(secs);
                }
                UiCommand::ShelfAddDialog => {
                    if !self.dialog_open {
                        self.dialog_open = true;
                        self.sync_paste_hotkey();
                        let tx = self.worker_tx.clone();
                        let wake = SendHwnd(self.hwnd.0 as isize);
                        std::thread::spawn(move || {
                            let files = rfd::FileDialog::new().pick_files().unwrap_or_default();
                            let _ = tx.send(WorkerEvent::PickedShelfFiles(files));
                            wake.wake();
                        });
                    }
                }
                UiCommand::ShelfPaste => {
                    self.paste_clipboard_to_shelf(None);
                }
                UiCommand::ShelfScreenshot => {
                    self.request_collapse();
                    if !launcher::launch_target("ms-screenclip:") {
                        self.ui.show_toast("Could not start Screen Snip");
                    }
                }
                UiCommand::ShelfCopyAll => {
                    let paths: Vec<String> = self
                        .config
                        .shelf_items
                        .iter()
                        .map(|i| i.path.clone())
                        .collect();
                    self.shelf_self_copy_until = Instant::now() + Duration::from_millis(750);
                    if shelf::copy_files_to_clipboard(self.hwnd, &paths).is_err() {
                        self.ui.show_toast("No existing files in shelf");
                    }
                }
                UiCommand::ShelfClear => {
                    let removed = std::mem::take(&mut self.config.shelf_items);
                    for (index, item) in removed.into_iter().enumerate() {
                        self.ui.animate_shelf_removal(index, item);
                    }
                    self.ui.shelf_scroll = 0.0;
                    let _ = self.config.save();
                }
                UiCommand::ShelfCopyItem(idx) => {
                    if let Some(item) = self.config.shelf_items.get(idx) {
                        self.shelf_self_copy_until = Instant::now() + Duration::from_millis(750);
                        if shelf::copy_files_to_clipboard(self.hwnd, std::slice::from_ref(&item.path)).is_err() {
                            self.ui.show_toast("File missing on disk");
                        }
                    }
                }
                UiCommand::ShelfOpenItem(path) => {
                    shelf::open_item(&path);
                }
                UiCommand::ShelfRevealItem(idx) => {
                    if let Some(item) = self.config.shelf_items.get(idx) {
                        shelf::reveal_in_explorer(&item.path);
                    }
                }
                UiCommand::ShelfRemoveItem(idx) => {
                    if idx < self.config.shelf_items.len() {
                        let item = self.config.shelf_items.remove(idx);
                        self.ui.animate_shelf_removal(idx, item);
                        let _ = self.config.save();
                    }
                }
                UiCommand::TimerPreset(mins, mode) => {
                    self.clear_timer_notice();
                    self.timer.set_preset(mins, mode);
                }
                UiCommand::TimerToggle => {
                    self.clear_timer_notice();
                    self.timer.toggle();
                }
                UiCommand::TimerReset => {
                    self.clear_timer_notice();
                    self.timer.reset();
                }
                UiCommand::TimerMode(stopwatch) => {
                    self.timer.set_stopwatch_mode(stopwatch);
                }
                UiCommand::StopwatchToggle => {
                    self.timer.stopwatch_toggle();
                }
                UiCommand::StopwatchReset => {
                    self.timer.stopwatch_reset();
                }
                UiCommand::StopwatchLap => {
                    self.timer.stopwatch_lap();
                }
                UiCommand::OpenWindowsActivity(activity) => {
                    if activity == windows_activity::WindowsActivity::Discord {
                        self.open_or_focus_discord();
                    } else {
                        let opened = activity
                            .open_hwnd(self.ui.windows_activities)
                            .is_some_and(windows_activity::focus_window)
                            || launcher::launch_target(activity.target())
                            || launcher::launch_target(activity.fallback_target());
                        if !opened {
                            self.ui.show_toast(format!("Could not open {}", activity.title()));
                        } else if !self.ui.pinned {
                            self.request_collapse();
                        }
                    }
                }
                UiCommand::FocusAppWindow(hwnd_raw) => {
                    if !windows_activity::focus_window(hwnd_raw) {
                        self.ui.show_toast("App window is no longer open");
                    } else if !self.ui.pinned {
                        self.request_collapse();
                    }
                }
                UiCommand::OpenDownloads => {
                    if let Some(dir) = dirs::download_dir() {
                        let target = dir.to_string_lossy().to_string();
                        if !launcher::launch_target(&target) {
                            self.ui.show_toast("Could not open Downloads");
                        } else if !self.ui.pinned {
                            self.request_collapse();
                        }
                    }
                }
                UiCommand::DiscordToggleMute => self.toggle_discord_mute(),
                UiCommand::DiscordToggleDeafen => self.toggle_discord_deafen(),
                UiCommand::OpenDiscord => self.open_or_focus_discord(),
                UiCommand::OpenAiProvider(provider) => {
                    self.open_or_focus_ai_provider(provider);
                    if !self.ui.pinned {
                        self.request_collapse();
                    }
                }
                UiCommand::RefreshAiQuota => {
                    let _ = self.ai_quota_refresh_tx.send(());
                    self.ui.show_toast("Refreshing AI quota…");
                }
                UiCommand::AppLaunch(idx) => {
                    if let Some(item) = self.config.launcher_items.get(idx) {
                        if !launcher::launch_target(&item.target) {
                            self.ui.show_toast(format!("Failed to launch {}", item.name));
                        }
                    }
                }
                UiCommand::AppRemove(idx) => {
                    if idx < self.config.launcher_items.len() {
                        self.config.launcher_items.remove(idx);
                        let _ = self.config.save();
                    }
                }
                UiCommand::AppBrowse(is_folder) => {
                    if !self.dialog_open {
                        self.dialog_open = true;
                        let tx = self.worker_tx.clone();
                        let wake = SendHwnd(self.hwnd.0 as isize);
                        std::thread::spawn(move || {
                            let picked = if is_folder {
                                rfd::FileDialog::new()
                                    .set_title("Choose folder shortcut")
                                    .pick_folder()
                            } else {
                                rfd::FileDialog::new()
                                    .set_title("Choose application or file shortcut")
                                    .pick_file()
                            };
                            let target = picked
                                .map(|p| p.to_string_lossy().to_string())
                                .unwrap_or_default();
                            let _ = tx.send(WorkerEvent::PickedShortcutTarget(target, is_folder));
                            wake.wake();
                        });
                    }
                }
                UiCommand::SetTheme(m) => {
                    self.config.theme_mode = m;
                    let _ = self.config.save();
                }
                UiCommand::SetAlignMode(m) => {
                    self.config.alignment_mode = m;
                    if self.config.alignment_mode == "auto" {
                        self.config.manual_offset_x = 0;
                    }
                    self.config.normalize();
                    let _ = self.config.save();
                    self.recompute_bounds(self.ui.expanded);
                    self.refresh_taskbar_surface(false);
                }
                UiCommand::SetTaskbarSlot(slot) => {
                    self.config.taskbar_slot = slot;
                    self.config.normalize();
                    let _ = self.config.save();
                    self.recompute_bounds(self.ui.expanded);
                    self.refresh_taskbar_surface(false);
                }
                UiCommand::SetOffset(off) => {
                    self.config.alignment_mode = "manual".to_string();
                    self.config.manual_offset_x = off;
                    self.config.normalize();
                    let _ = self.config.save();
                    self.recompute_bounds(self.ui.expanded);
                    self.refresh_taskbar_surface(false);
                }
                UiCommand::SetPillWidth(w) => {
                    self.config.pill_width = w;
                    self.config.normalize();
                    let _ = self.config.save();
                    self.recompute_bounds(self.ui.expanded);
                }
                UiCommand::SetIdleMode(m) => {
                    self.config.idle_mode = m;
                    self.config.normalize();
                    let _ = self.config.save();
                }
                UiCommand::SetIdleWidget(w) => {
                    self.config.idle_widget = w;
                    self.config.normalize();
                    let _ = self.config.save();
                }
                UiCommand::SetAiQuotaPrimary(p) => {
                    self.config.ai_quota_primary = p;
                    self.config.normalize();
                    let _ = self.config.save();
                }
                UiCommand::ToggleAppIntegrations => {
                    self.config.app_integrations = !self.config.app_integrations;
                    let _ = self.config.save();
                }
                UiCommand::ToggleAlertBanners => {
                    self.config.alert_banners = !self.config.alert_banners;
                    if !self.config.alert_banners {
                        self.ui.dismiss_alert();
                    }
                    let _ = self.config.save();
                }
                UiCommand::ToggleClipboardHud => {
                    self.config.clipboard_hud = !self.config.clipboard_hud;
                    let _ = self.config.save();
                }
                UiCommand::SetFullscreenMode(mode) => {
                    self.config.fullscreen_mode = mode;
                    self.config.normalize();
                    let _ = self.config.save();
                    self.sync_window_visibility(None);
                }
                UiCommand::ToggleHudOverFullscreen => {
                    self.config.hud_over_fullscreen = !self.config.hud_over_fullscreen;
                    let _ = self.config.save();
                    self.sync_window_visibility(None);
                }
                UiCommand::ToggleHoverExpand => {
                    self.config.hover_to_expand = !self.config.hover_to_expand;
                    self.set_hover_timer(false);
                    let _ = self.config.save();
                }
                UiCommand::SetAnimationFps(mode) => {
                    self.config.animation_fps = mode;
                    self.config.normalize();
                    let _ = self.config.save();
                    self.apply_animation_pacing();
                    let (match_display, fps) = self.config.resolved_animation_fps(self.display_hz);
                    self.ui.show_toast(if match_display {
                        format!("Motion synced to display ({} Hz)", self.display_hz)
                    } else {
                        format!("Motion capped at {fps} FPS")
                    });
                }
                UiCommand::TogglePanelTab(key) => {
                    if self.config.toggle_tab(&key) {
                        let _ = self.config.save();
                        self.ui.sync_enabled_tabs(&self.config.enabled_tabs);
                    } else {
                        self.ui.show_toast("Keep at least one panel tab visible");
                    }
                }
                UiCommand::MovePanelTab(key, delta) => {
                    if self.config.move_tab(&key, delta) {
                        let _ = self.config.save();
                        self.ui.sync_enabled_tabs(&self.config.enabled_tabs);
                    }
                }
                UiCommand::ResetPanelTabs => {
                    self.config.reset_enabled_tabs();
                    let _ = self.config.save();
                    self.ui.sync_enabled_tabs(&self.config.enabled_tabs);
                    self.ui.show_toast("Reset panel tabs to default");
                }
                UiCommand::ToggleStartup => {
                    self.toggle_startup();
                }
                UiCommand::RealignGap => {
                    self.gap = taskbar::detect_taskbar_gap_once();
                    self.recompute_bounds(self.ui.expanded);
                    self.refresh_taskbar_surface(false);
                    self.ui.show_toast(if self.gap.detected_via_uia {
                        "Aligned to Windows 11 Taskbar gap"
                    } else {
                        "Aligned using fallback bounds"
                    });
                }
                UiCommand::AlertAction(action) => {
                    match action {
                        ui::AlertCommand::Dismiss => {
                            self.clear_timer_notice();
                            self.dismiss_and_record_agent_alert();
                        }
                        ui::AlertCommand::TimerAdd5m => {
                            self.clear_timer_notice();
                            self.ui.dismiss_alert();
                            let mode = self.timer.mode.clone();
                            self.timer.set_preset(5, mode);
                            self.timer.toggle();
                            self.ui.show_toast("+5 min timer started");
                        }
                        ui::AlertCommand::OpenDownloads => {
                            self.ui.dismiss_alert();
                            if let Some(dir) = dirs::download_dir() {
                                let target = dir.to_string_lossy().to_string();
                                if !launcher::launch_target(&target) {
                                    self.ui.show_toast("Could not open Downloads");
                                }
                            }
                        }
                        ui::AlertCommand::AddFileToShelf(path) => {
                            self.ui.dismiss_alert();
                            let added = self.add_shelf_files(vec![path]);
                            self.ui.show_toast(if added {
                                "Added download to Shelf"
                            } else {
                                "Already on Shelf"
                            });
                        }
                        ui::AlertCommand::RevealFile(path) => {
                            self.ui.dismiss_alert();
                            shelf::reveal_in_explorer(&path.to_string_lossy());
                        }
                        AlertCommand::SaveClipboardToShelf(sequence) => {
                            self.ui.dismiss_alert();
                            if self.paste_clipboard_to_shelf(Some(sequence)) {
                                self.request_expand(true, Some(Tab::Shelf));
                                return;
                            }
                        }
                        ui::AlertCommand::OpenTab(tab) => {
                            self.ui.dismiss_alert();
                            self.request_expand(true, Some(tab));
                            return;
                        }
                        ui::AlertCommand::FocusAgent(provider) => {
                            self.dismiss_and_record_agent_alert();
                            self.open_or_focus_ai_provider(provider);
                        }
                        ui::AlertCommand::DiscordToggleMute => {
                            self.toggle_discord_mute();
                            self.ui.dismiss_alert();
                        }
                        ui::AlertCommand::OpenDiscord => {
                            self.ui.dismiss_alert();
                            self.open_or_focus_discord();
                        }
                        ui::AlertCommand::AgentHookDecision { path, id, allow } => {
                            self.record_dismissed_agent_id(&id);
                            self.ui.dismiss_alert();
                            if agent_requests::respond_to_hook_request(&path, &id, allow).is_ok() {
                                self.ui.show_toast(if allow {
                                    "Accepted agent request"
                                } else {
                                    "Denied agent request"
                                });
                            } else {
                                self.ui.show_toast("Request expired");
                            }
                        }
                    }
                }
                UiCommand::QuitApp => unsafe {
                    let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                },
            }
        }
        self.refresh_settings();
        if self.fullscreen_active {
            self.sync_window_visibility(None);
        }
        self.render_now();
    }

    fn toggle_startup(&mut self) {
        let enabled = !self.config.launch_on_startup;
        match taskbar::set_launch_on_startup(enabled) {
            Ok(()) => {
                self.config.launch_on_startup = enabled;
                let _ = self.config.save();
            }
            Err(_) => {
                if let Ok(Some(actual)) = taskbar::packaged_startup_enabled() {
                    self.config.launch_on_startup = actual;
                }
                self.ui.show_toast("Cannot change startup. Check Windows Settings > Apps > Startup");
            }
        }
        self.tray.item_startup.set_checked(self.config.launch_on_startup);
        self.refresh_settings();
    }

    fn refresh_settings(&self) {
        if settings::is_open(self.settings_hwnd) {
            settings::refresh(self.settings_hwnd, self.settings_snapshot());
        }
    }

    fn drain_worker_events(&mut self) {
        let mut dirty = false;
        while let Ok(ev) = self.worker_rx.try_recv() {
            match ev {
                WorkerEvent::MediaUpdate(mut media) => {
                    let was_active = self.media.active;
                    let redraw_media = media.compact_contents_changed(&self.media)
                        || self.ui.expanded || self.ui.lyrics_open || self.is_thin_line_mode();
                    let show_track = was_active
                        && media.active
                        && media.is_playing
                        && (self.media.title != media.title || self.media.artist != media.artist)
                        && self.config.idle_mode == "fixed"
                        && self.config.idle_widget != "media"
                        && !self.ui.lyrics_open
                        && self.ui.alert.is_none();
                    let same_track = self.media.active
                        && media.active
                        && self.media.session_id == media.session_id
                        && self.media.title == media.title
                        && self.media.artist == media.artist
                        && self.media.album == media.album;
                    let hold_elapsed = self.media_synced_at.elapsed();
                    media.reanchor(&self.media, hold_elapsed);
                    if let Some((target, until)) = self.media_seek_hold {
                        if !same_track || Instant::now() >= until {
                            self.media_seek_hold = None;
                        } else if (media.position_secs - target).abs() <= 2.5 {
                            self.media_seek_hold = None;
                        } else {
                            media.position_secs = self.media.position_after(hold_elapsed);
                        }
                    }
                    self.media = media;
                    self.media_synced_at = Instant::now();
                    if self.fullscreen_active {
                        self.sync_window_visibility(None);
                    }
                    if self.ui.lyrics_open && was_active != self.media.active {
                        self.recompute_bounds(self.ui.expanded);
                    }
                    if show_track {
                        let artist = if self.media.artist.is_empty() {
                            &self.media.app_name
                        } else {
                            &self.media.artist
                        };
                        self.present_notice(AlertBanner::notice(
                            "media_track", AlertIcon::Glyph("\u{E8D6}"), AlertTone::Info,
                            self.media.title.clone(), artist.clone(),
                            Duration::from_millis(2400), AlertCommand::OpenTab(Tab::Media),
                        ));
                    }
                    dirty |= redraw_media;
                }
                WorkerEvent::LyricsUpdate(id, result) => {
                    if id == self.lyrics_id {
                        self.lyrics_result = Some(result);
                        dirty = true;
                    }
                }
                WorkerEvent::MediaCommandRejected => {
                    self.media_seek_hold = None;
                    self.ui.show_toast("Playback command unavailable");
                    dirty = true;
                }
                WorkerEvent::FileDrag(event) => self.handle_file_drag(event),
                WorkerEvent::ConnectedAppsUpdate(win_act, apps, completed_download) => {
                    let call_snapshot = apps.discord.call.as_ref().map(|c| {
                        (
                            c.subtitle(),
                            apps.discord
                                .icon_path
                                .clone()
                                .or_else(|| apps.discord.exe_path.clone()),
                        )
                    });
                    let now_in_call = call_snapshot.is_some();
                    let next_privacy = apps.privacy.clone();
                    self.ui.windows_activities = win_act;
                    self.ui.connected_apps = apps;
                    self.ui.ai_quota.merge_running_apps(&self.ui.connected_apps);
                    self.ui.ensure_valid_active_tab();
                    if !self.prev_discord_in_call && now_in_call {
                        if let Some((subtitle, icon_opt)) = call_snapshot {
                            self.present_alert(ui::AlertBanner {
                                id: "discord_call_started".into(),
                                icon: ui::AlertIcon::ExePath(icon_opt, "\u{E717}"),
                                tone: ui::AlertTone::Green,
                                title: "Discord Call Connected".into(),
                                subtitle,
                                badge: Some("Live".into()),
                                actions: vec![
                                    ui::AlertButton {
                                        label: "Mute".into(),
                                        command: ui::AlertCommand::DiscordToggleMute,
                                    },
                                    ui::AlertButton {
                                        label: "Open".into(),
                                        command: ui::AlertCommand::OpenDiscord,
                                    },
                                ],
                                expires_at: Some(Instant::now() + Duration::from_millis(4500)),
                                click_command: Some(ui::AlertCommand::OpenDiscord),
                            });
                        }
                    } else if self.prev_discord_in_call && !now_in_call {
                        if self
                            .ui
                            .alert
                            .as_ref()
                            .is_some_and(|a| a.id == "discord_call_started")
                        {
                            self.ui.dismiss_alert();
                        }
                    }
                    self.prev_discord_in_call = now_in_call;
                    if let Some(previous) = self.prev_privacy.replace(next_privacy.clone()) {
                        if let Some(cam_app) = next_privacy.camera_app.as_ref()
                            .filter(|app| previous.camera_app.as_ref() != Some(*app))
                        {
                            self.present_notice(AlertBanner::notice(
                                "camera_active", AlertIcon::Glyph("\u{E714}"), AlertTone::Green,
                                format!("Camera · {cam_app}"), "Camera active",
                                Duration::from_millis(2500), AlertCommand::OpenTab(Tab::Apps),
                            ));
                        } else if let Some(mic_app) = next_privacy.mic_app.as_ref()
                            .filter(|app| next_privacy.camera_app.is_none()
                                && previous.mic_app.as_ref() != Some(*app)
                                && (!now_in_call || !app.eq_ignore_ascii_case("Discord")))
                        {
                            self.present_notice(AlertBanner::notice(
                                "mic_active", AlertIcon::Glyph("\u{E720}"), AlertTone::Amber,
                                format!("Mic · {mic_app}"), "Microphone active",
                                Duration::from_millis(2500), AlertCommand::OpenTab(Tab::Apps),
                            ));
                        }
                    }
                    if let Some(path) = completed_download {
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Download")
                            .to_string();
                        self.present_alert(ui::AlertBanner {
                            id: format!("dl_{name}"),
                            icon: ui::AlertIcon::Glyph("\u{E896}"),
                            tone: ui::AlertTone::Green,
                            title: "Download Complete".into(),
                            subtitle: name,
                            badge: Some("Saved".into()),
                            actions: vec![
                                ui::AlertButton {
                                    label: "Add to Shelf".into(),
                                    command: ui::AlertCommand::AddFileToShelf(path.clone()),
                                },
                                ui::AlertButton {
                                    label: "Open Folder".into(),
                                    command: ui::AlertCommand::RevealFile(path),
                                },
                            ],
                            expires_at: Some(Instant::now() + Duration::from_secs(8)),
                            click_command: Some(ui::AlertCommand::OpenDownloads),
                        });
                    }
                    dirty = true;
                }
                WorkerEvent::AudioOutputChanged(dev) => {
                    let sub = if dev.adapter.is_empty() {
                        "Audio output".to_string()
                    } else {
                        dev.adapter
                    };
                    self.present_notice(AlertBanner::notice(
                        "audio_output", AlertIcon::Glyph("\u{E7F6}"), AlertTone::Info,
                        dev.name, sub, Duration::from_millis(2600), AlertCommand::OpenTab(Tab::System),
                    ));
                    dirty = true;
                }
                WorkerEvent::BluetoothEvent(ev) => {
                    match ev {
                        hardware_hud::BluetoothEvent::Connected { name, battery_pct } => {
                            let mut banner = AlertBanner::notice(
                                "bluetooth_connected", AlertIcon::Glyph("\u{E702}"), AlertTone::Green,
                                name, "Bluetooth connected", Duration::from_millis(3200),
                                AlertCommand::OpenTab(Tab::System),
                            );
                            banner.badge = battery_pct.map(|pct| format!("{pct}%"));
                            self.present_notice(banner);
                        }
                        hardware_hud::BluetoothEvent::Disconnected { name } => {
                            self.present_notice(AlertBanner::notice(
                                "bluetooth_disconnected", AlertIcon::Glyph("\u{E702}"), AlertTone::Amber,
                                name, "Bluetooth disconnected", Duration::from_millis(2400),
                                AlertCommand::OpenTab(Tab::System),
                            ));
                        }
                    }
                    dirty = true;
                }
                WorkerEvent::NotifyHookUpdate(payload_opt) => {
                    match payload_opt {
                        Some(payload) => {
                            let tone = match payload.tone.as_str() {
                                "green" => AlertTone::Green,
                                "amber" => AlertTone::Amber,
                                "danger" => AlertTone::Danger,
                                _ => AlertTone::Info,
                            };
                            let command = if payload.alert { AlertCommand::Dismiss } else { AlertCommand::OpenTab(Tab::System) };
                            let mut banner = AlertBanner::notice(
                                format!("notify_{}", payload.id), AlertIcon::Glyph("\u{E756}"), tone,
                                payload.title, payload.subtitle, Duration::from_secs(payload.ttl_secs), command,
                            );
                            banner.badge = payload.progress.map(|p| format!("{p}%"));
                            if payload.alert {
                                self.present_alert(banner);
                            } else {
                                self.present_notice(banner);
                            }
                        }
                        None => {
                            if self.ui.alert.as_ref().is_some_and(|alert| alert.id.starts_with("notify_")) {
                                self.ui.dismiss_alert();
                            }
                        }
                    }
                    dirty = true;
                }
                WorkerEvent::AiQuotaUpdate(mut quota) => {
                    quota.merge_running_apps(&self.ui.connected_apps);
                    let mut pending_quota_alert = None;
                    for p in quota.quota_providers() {
                        let Some(win) = p.preferred_window().or(p.primary.as_ref()) else {
                            continue;
                        };
                        let used = win.used_percent;
                        let reset_key = (p.provider, win.resets_at_unix.unwrap_or(0));
                        let prev_tier = self.ai_quota_warned.get(&reset_key).copied().unwrap_or(0);
                        let next_tier = if used >= 90.0 {
                            90
                        } else if used >= 70.0 {
                            70
                        } else {
                            0
                        };
                        if !self.ai_quota_initialized && next_tier == 70 {
                            self.ai_quota_warned.insert(reset_key, 70);
                            continue;
                        }
                        if next_tier > prev_tier {
                            self.ai_quota_warned.insert(reset_key, next_tier);
                            if pending_quota_alert.is_none() {
                                pending_quota_alert = Some((
                                    p.provider,
                                    win.label.clone(),
                                    win.remaining_percent(),
                                    next_tier,
                                ));
                            }
                        } else if next_tier == 0 && prev_tier > 0 {
                            self.ai_quota_warned.remove(&reset_key);
                        }
                    }
                    self.ai_quota_initialized = true;
                    self.ui.ai_quota = quota;
                    self.ui.ensure_valid_active_tab();
                    if let Some((provider, win_lbl, rem_pct, tier)) = pending_quota_alert {
                        self.present_alert(ui::AlertBanner {
                            id: format!("quota_{}_{}", provider.config_key(), tier),
                            icon: ui::AlertIcon::AiProvider(provider),
                            tone: if tier >= 90 {
                                ui::AlertTone::Danger
                            } else {
                                ui::AlertTone::Amber
                            },
                            title: format!("{} · {:.0}% left", provider.label(), rem_pct),
                            subtitle: format!("{win_lbl} window reached {tier}% used"),
                            badge: Some(format!("{tier}%")),
                            actions: Vec::new(),
                            expires_at: Some(Instant::now() + Duration::from_secs(7)),
                            click_command: Some(ui::AlertCommand::OpenTab(Tab::AiQuota)),
                        });
                    }
                    dirty = true;
                }
                WorkerEvent::AgentRequestUpdate(req_opt) => {
                    match req_opt {
                        Some(req) => {
                            if !self.dismissed_agent_requests.iter().any(|s| s == &req.id) {
                                let alert_id = format!("agent_{}", req.id);
                                if self.ui.alert.as_ref().map(|a| a.id.as_str()) != Some(alert_id.as_str()) {
                                    let banner = match req.source {
                                        agent_requests::RequestSource::HookFile(path) => ui::AlertBanner {
                                            id: alert_id,
                                            icon: ui::AlertIcon::AiProvider(req.provider),
                                            tone: ui::AlertTone::Info,
                                            title: req.title,
                                            subtitle: req.detail,
                                            badge: Some("Request".into()),
                                            actions: vec![
                                                ui::AlertButton {
                                                    label: "Deny".into(),
                                                    command: ui::AlertCommand::AgentHookDecision {
                                                        path: path.clone(),
                                                        id: req.id.clone(),
                                                        allow: false,
                                                    },
                                                },
                                                ui::AlertButton {
                                                    label: "Accept".into(),
                                                    command: ui::AlertCommand::AgentHookDecision {
                                                        path,
                                                        id: req.id,
                                                        allow: true,
                                                    },
                                                },
                                            ],
                                            expires_at: None,
                                            click_command: None,
                                        },
                                        agent_requests::RequestSource::SessionDetected => ui::AlertBanner {
                                            id: alert_id,
                                            icon: ui::AlertIcon::AiProvider(req.provider),
                                            tone: ui::AlertTone::Amber,
                                            title: req.title,
                                            subtitle: req.detail,
                                            badge: Some("Waiting".into()),
                                            actions: vec![
                                                ui::AlertButton {
                                                    label: "Dismiss".into(),
                                                    command: ui::AlertCommand::Dismiss,
                                                },
                                                ui::AlertButton {
                                                    label: "Open".into(),
                                                    command: ui::AlertCommand::FocusAgent(req.provider),
                                                },
                                            ],
                                            expires_at: Some(Instant::now() + Duration::from_secs(30)),
                                            click_command: None,
                                        },
                                    };
                                    self.present_alert(banner);
                                }
                            }
                        }
                        None => {
                            if self.ui.alert.as_ref().is_some_and(|a| a.id.starts_with("agent_")) {
                                self.ui.dismiss_alert();
                                dirty = true;
                            }
                        }
                    }
                }
                WorkerEvent::SettingsAction(action) => self.process_ui_commands(vec![action]),
                WorkerEvent::StatsUpdate(stats) => {
                    if let Some((was_ac, was_charging, _)) = self.prev_power {
                        if (!was_ac && stats.on_ac_power) || (!was_charging && stats.is_charging) {
                            let title = if stats.battery_percent.is_some() {
                                "Charging".to_string()
                            } else {
                                "AC Power".to_string()
                            };
                            self.present_alert(ui::AlertBanner {
                                id: "power_ac".into(),
                                icon: ui::AlertIcon::Glyph("\u{EA93}"),
                                tone: ui::AlertTone::Green,
                                title,
                                subtitle: "Power adapter connected".into(),
                                badge: stats.battery_percent.map(|p| format!("{p}%")),
                                actions: Vec::new(),
                                expires_at: Some(Instant::now() + Duration::from_millis(3800)),
                                click_command: Some(ui::AlertCommand::Dismiss),
                            });
                        } else if was_ac && !stats.on_ac_power {
                            if let Some(p) = stats.battery_percent {
                                self.present_alert(ui::AlertBanner {
                                    id: "power_bat".into(),
                                    icon: ui::AlertIcon::Glyph("\u{E83F}"),
                                    tone: ui::AlertTone::Amber,
                                    title: "On Battery".into(),
                                    subtitle: "Charger unplugged".into(),
                                    badge: Some(format!("{p}%")),
                                    actions: Vec::new(),
                                    expires_at: Some(Instant::now() + Duration::from_millis(3400)),
                                    click_command: Some(ui::AlertCommand::Dismiss),
                                });
                            }
                        }
                    }

                    if stats.on_ac_power && stats.battery_percent == Some(100) && !self.full_battery_warned {
                        self.full_battery_warned = true;
                        self.present_alert(ui::AlertBanner {
                            id: "bat_full".into(),
                            icon: ui::AlertIcon::Glyph("\u{EA93}"),
                            tone: ui::AlertTone::Green,
                            title: "Battery Full".into(),
                            subtitle: "Safe to unplug charger".into(),
                            badge: Some("100%".into()),
                            actions: Vec::new(),
                            expires_at: Some(Instant::now() + Duration::from_secs(4)),
                            click_command: Some(ui::AlertCommand::Dismiss),
                        });
                    } else if stats.battery_percent.is_some_and(|p| p < 95) || !stats.on_ac_power {
                        self.full_battery_warned = false;
                    }

                    if !stats.on_ac_power && stats.battery_percent.is_some_and(|p| p <= 10) && !self.critical_battery_warned {
                        self.critical_battery_warned = true;
                        self.low_battery_warned = true;
                        if let Some(p) = stats.battery_percent {
                            self.present_alert(ui::AlertBanner {
                                id: "bat_crit".into(),
                                icon: ui::AlertIcon::Glyph("\u{EBB5}"),
                                tone: ui::AlertTone::Danger,
                                title: "Battery Critical".into(),
                                subtitle: "Plug in charger immediately".into(),
                                badge: Some(format!("{p}%")),
                                actions: Vec::new(),
                                expires_at: Some(Instant::now() + Duration::from_millis(6500)),
                                click_command: Some(ui::AlertCommand::Dismiss),
                            });
                        }
                    } else if !stats.on_ac_power && stats.battery_percent.is_some_and(|p| p <= 20) && !self.low_battery_warned {
                        self.low_battery_warned = true;
                        if let Some(p) = stats.battery_percent {
                            self.present_alert(ui::AlertBanner {
                                id: "bat_low".into(),
                                icon: ui::AlertIcon::Glyph("\u{EBAA}"),
                                tone: ui::AlertTone::Amber,
                                title: "Low Battery".into(),
                                subtitle: "Connect power adapter soon".into(),
                                badge: Some(format!("{p}%")),
                                actions: Vec::new(),
                                expires_at: Some(Instant::now() + Duration::from_millis(5500)),
                                click_command: Some(ui::AlertCommand::Dismiss),
                            });
                        }
                    } else if stats.on_ac_power || stats.battery_percent.is_some_and(|p| p > 25) {
                        self.low_battery_warned = false;
                        self.critical_battery_warned = false;
                    } else if stats.battery_percent.is_some_and(|p| p > 15) {
                        self.critical_battery_warned = false;
                    }

                    if stats.cpu_percent >= 90.0 {
                        self.high_cpu_streak = self.high_cpu_streak.saturating_add(1);
                        let cooled = self
                            .last_cpu_alert
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(90));
                        if self.high_cpu_streak >= 6 && cooled {
                            self.last_cpu_alert = Some(Instant::now());
                            self.present_alert(ui::AlertBanner {
                                id: "cpu_hot".into(),
                                icon: ui::AlertIcon::Glyph("\u{E9D9}"),
                                tone: ui::AlertTone::Danger,
                                title: "CPU High Load / Hot".into(),
                                subtitle: format!("Sustained {:.0}% CPU usage", stats.cpu_percent),
                                badge: Some(format!("{:.0}%", stats.cpu_percent)),
                                actions: Vec::new(),
                                expires_at: Some(Instant::now() + Duration::from_millis(5500)),
                                click_command: Some(ui::AlertCommand::OpenTab(Tab::System)),
                            });
                        }
                    } else if stats.cpu_percent < 75.0 {
                        self.high_cpu_streak = 0;
                    }

                    if stats.ram_percent >= 90.0 {
                        self.high_ram_streak = self.high_ram_streak.saturating_add(1);
                        let cooled = self
                            .last_ram_alert
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(90));
                        if self.high_ram_streak >= 5 && cooled {
                            self.last_ram_alert = Some(Instant::now());
                            self.present_alert(ui::AlertBanner {
                                id: "ram_hot".into(),
                                icon: ui::AlertIcon::Glyph("\u{E964}"),
                                tone: ui::AlertTone::Danger,
                                title: "RAM Overloaded".into(),
                                subtitle: format!("{:.1} / {:.1} GB in use", stats.ram_used_gb, stats.ram_total_gb),
                                badge: Some(format!("{:.0}%", stats.ram_percent)),
                                actions: Vec::new(),
                                expires_at: Some(Instant::now() + Duration::from_millis(5500)),
                                click_command: Some(ui::AlertCommand::OpenTab(Tab::System)),
                            });
                        }
                    } else if stats.ram_percent < 82.0 {
                        self.high_ram_streak = 0;
                    }

                    self.prev_power =
                        Some((stats.on_ac_power, stats.is_charging, stats.battery_percent));

                    dirty |= self.ui.stats_need_redraw(&self.stats, &stats);
                    self.stats = stats;
                }
                WorkerEvent::TimerTick => {
                    let minute = discord::now_unix_secs() / 60;
                    let clock_changed = minute != self.last_clock_minute;
                    self.last_clock_minute = minute;
                    let (changed, finished) = self.timer.tick_one_second();
                    if changed {
                        if finished {
                            self.timer_finished();
                        }
                        dirty = true;
                    } else if (self.ui.shows_call_duration() && self.ui.connected_apps.discord.call.is_some())
                        || (self.ui.shows_clock() && clock_changed)
                    {
                        dirty = true;
                    }
                }
                WorkerEvent::TaskbarCheck(new_gap, fullscreen) => {
                    if new_gap != self.gap {
                        self.gap = new_gap;
                        self.recompute_bounds(self.ui.expanded);
                        if !fullscreen && !self.gap.taskbar_hidden {
                            self.refresh_taskbar_surface(false);
                        }
                        self.apply_animation_pacing();
                        self.refresh_settings();
                        dirty = true;
                    }
                    if self.sync_window_visibility(Some(fullscreen)) {
                        dirty = true;
                    }
                    if !self.is_dock_hidden() && !dirty {
                        if !self.gap.taskbar_hidden
                            && self.last_surface_sample.elapsed() >= Duration::from_secs(30)
                            && self.refresh_taskbar_surface(false)
                        {
                            dirty = true;
                        }
                        if self.last_topmost_refresh.elapsed() >= Duration::from_secs(5) {
                            self.last_topmost_refresh = Instant::now();
                            taskbar::ensure_topmost(self.hwnd.0 as isize);
                        }
                    }
                }
                WorkerEvent::PickedShelfFiles(paths) => {
                    self.dialog_open = false;
                    self.sync_paste_hotkey();
                    if self.add_shelf_files(paths) {
                        dirty = true;
                    }
                }
                WorkerEvent::DroppedUrlSaved(res) => {
                    match res {
                        Ok(path) => {
                            let _ = self.add_shelf_files(vec![path]);
                            self.ui.active_tab = Tab::Shelf;
                            self.ui.show_toast("Saved to Shelf");
                        }
                        Err(_) => {
                            self.ui.show_toast("Could not save dropped image");
                        }
                    }
                    dirty = true;
                }
                WorkerEvent::PickedShortcutTarget(target, is_folder) => {
                    self.dialog_open = false;
                    self.sync_paste_hotkey();
                    if !target.is_empty() {
                        let kind = if is_folder {
                            "folder".to_string()
                        } else {
                            launcher::infer_icon_kind(&target)
                        };
                        let item = make_launcher_item(String::new(), target, kind);
                        let name = item.name.clone();
                        self.config.launcher_items.push(item);
                        let _ = self.config.save();
                        self.ui.show_toast(format!("Added {name}"));
                        dirty = true;
                    }
                }
                WorkerEvent::TrayClick => {
                    if self.ui.expanded {
                        self.ui.pinned = false;
                        self.tray.item_pin.set_checked(false);
                        self.request_collapse();
                    } else {
                        self.request_expand(true, None);
                    }
                }
                WorkerEvent::MenuAction(id) => {
                    if id == self.tray.id_quit {
                        unsafe {
                            let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        }
                    } else if id == self.tray.id_settings {
                        self.open_settings();
                    } else if id == self.tray.id_toggle {
                        if self.ui.expanded {
                            self.ui.pinned = false;
                            self.tray.item_pin.set_checked(false);
                            self.request_collapse();
                        } else {
                            self.request_expand(true, None);
                        }
                    } else if id == self.tray.id_pin {
                        self.ui.pinned = !self.ui.pinned;
                        self.tray.item_pin.set_checked(self.ui.pinned);
                        if self.ui.pinned && !self.ui.expanded {
                            self.request_expand(false, None);
                        }
                        self.sync_paste_hotkey();
                        dirty = true;
                    } else if id == self.tray.id_realign {
                        self.gap = taskbar::detect_taskbar_gap_once();
                        self.recompute_bounds(self.ui.expanded);
                        self.refresh_taskbar_surface(false);
                        dirty = true;
                    } else if id == self.tray.id_startup {
                        self.toggle_startup();
                        dirty = true;
                    }
                }
            }
        }

        if dirty {
            if self.fullscreen_active {
                self.sync_window_visibility(None);
            }
            self.refresh_settings();
            self.render_now();
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = notify_hook::try_handle_cli_args(&args) {
        std::process::exit(code);
    }

    // Hold this handle until shutdown, before any UI, startup changes, or workers.
    let _instance = match single_instance::InstanceGuard::acquire() {
        Ok(Some(instance)) => instance,
        Ok(None) => return,
        Err(error) => {
            eprintln!("Failed to acquire the Dynamic Taskbar instance lock: {error}");
            return;
        }
    };

    taskbar::enable_dpi_awareness();
    let ole_initialized = unsafe { OleInitialize(None).is_ok() };

    let mut config = AppConfig::load();
    shelf::refresh_exists(&mut config.shelf_items);
    match taskbar::packaged_startup_enabled() {
        Ok(Some(enabled)) => config.launch_on_startup = enabled,
        Ok(None) => {
            let _ = taskbar::set_launch_on_startup(config.launch_on_startup);
        }
        Err(_) => config.launch_on_startup = false,
    }

    let initial_gap = taskbar::detect_taskbar_gap_once();
    let initial_bounds = taskbar::compute_window_bounds(
        &initial_gap,
        &config,
        false,
        EXPANDED_W_LOGICAL,
        EXPANDED_H_LOGICAL,
    );

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
    let app_icon = app_icon::load_app_hicon(hinstance, 32);
    let app_icon_sm = app_icon::load_app_hicon(hinstance, 16);
    let class_name = w!("DynamicTaskbarNativeWnd");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        hIcon: app_icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        RegisterClassExW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class_name,
            w!("Dynamic Taskbar"),
            WS_POPUP,
            initial_bounds.x,
            initial_bounds.y,
            initial_bounds.width,
            initial_bounds.height,
            None,
            Some(HMENU::default()),
            Some(hinstance),
            None,
        )
        .expect("Failed to create Dynamic Taskbar layered window")
    };
    unsafe {
        if !app_icon.is_invalid() {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(app_icon.0 as isize)));
        }
        if !app_icon_sm.is_invalid() {
            SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(app_icon_sm.0 as isize)));
        }
    }

    taskbar::configure_dock_hwnd(hwnd.0 as isize);
    let (worker_tx, worker_rx) = mpsc::channel::<WorkerEvent>();
    let send_hwnd = SendHwnd(hwnd.0 as isize);
    let drop_tx = worker_tx.clone();
    let outbound_tile_drag = Rc::new(Cell::new(false));
    let block_drop = outbound_tile_drag.clone();
    let notify_drop = move |event| {
        let _ = drop_tx.send(WorkerEvent::FileDrag(event));
        send_hwnd.wake();
    };
    if !ole_initialized || file_drop::register(hwnd, move || block_drop.get(), notify_drop.clone()).is_err() {
        unsafe { DragAcceptFiles(hwnd, true); }
    }
    let drop_trigger = if ole_initialized {
        DropTrigger::new(hwnd, hinstance, notify_drop).ok()
    } else {
        None
    };

    // Tray menu
    let tray_menu = Menu::new();
    let item_toggle = MenuItem::new("Toggle Dynamic Taskbar", true, None);
    let item_pin = CheckMenuItem::new("Pin Expanded", true, false, None);
    let item_settings = MenuItem::new("Dynamic Taskbar Settings", true, None);
    let item_realign = MenuItem::new("Re-align to Taskbar Gap", true, None);
    let item_startup = CheckMenuItem::new(
        "Launch on Windows Startup",
        true,
        config.launch_on_startup,
        None,
    );
    let item_quit = MenuItem::new("Quit Dynamic Taskbar", true, None);

    let id_toggle = item_toggle.id().clone();
    let id_pin = item_pin.id().clone();
    let id_realign = item_realign.id().clone();
    let id_settings = item_settings.id().clone();
    let id_startup = item_startup.id().clone();
    let id_quit = item_quit.id().clone();

    let _ = tray_menu.append(&item_toggle);
    let _ = tray_menu.append(&item_pin);
    let _ = tray_menu.append(&item_settings);
    let _ = tray_menu.append(&item_realign);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_startup);
    let _ = tray_menu.append(&PredefinedMenuItem::separator());
    let _ = tray_menu.append(&item_quit);

    let tray_tx = worker_tx.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = tray_tx.send(WorkerEvent::TrayClick);
            send_hwnd.wake();
        }
    }));

    let menu_tx = worker_tx.clone();
    MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
        let _ = menu_tx.send(WorkerEvent::MenuAction(event.id));
        send_hwnd.wake();
    }));

    let tray_icon = app_icon::build_tray_icon();
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(tray_menu))
        .with_tooltip("Dynamic Taskbar — Adaptive Taskbar Hub")
        .with_icon(tray_icon)
        .build()
        .ok();

    let (media_cmd_tx, media_cmd_rx) = mpsc::channel::<MediaInput>();
    let media_cmd_tx = Arc::new(media_cmd_tx);
    spawn_media_thread(media_cmd_rx, Arc::downgrade(&media_cmd_tx), worker_tx.clone(), send_hwnd);
    let (lyrics_tx, lyrics_rx) = mpsc::channel();
    let lyrics_worker_tx = worker_tx.clone();
    std::thread::spawn(move || lyrics::run_worker(lyrics_rx, |id, result| {
        let _ = lyrics_worker_tx.send(WorkerEvent::LyricsUpdate(id, result));
        send_hwnd.wake();
    }));
    spawn_sysmon_thread(worker_tx.clone(), send_hwnd);
    let (discord_cmd_tx, discord_cmd_rx) = mpsc::channel::<discord::DiscordAudioCommand>();
    spawn_windows_activity_thread(discord_cmd_rx, worker_tx.clone(), send_hwnd);
    let (ai_quota_refresh_tx, ai_quota_refresh_rx) = mpsc::channel::<()>();
    spawn_ai_quota_thread(ai_quota_refresh_rx, worker_tx.clone(), send_hwnd);
    spawn_timer_thread(worker_tx.clone(), send_hwnd);
    spawn_taskbar_watcher_thread(worker_tx.clone(), send_hwnd);

    let renderer = D2dRenderer::new().expect("Failed to initialize Direct2D / DirectWrite");
    let mut ui = UiController::new(initial_bounds.pill_width_logical as f32);
    ui.sync_enabled_tabs(&config.enabled_tabs);
    let system_light = theme::read_system_uses_light_theme();
    let apps_light = theme::read_apps_use_light_theme();
    let color_prevalence = theme::read_color_prevalence();
    let sys_accent = theme::read_system_accent_rgb();
    let expanded_bounds = taskbar::compute_window_bounds(
        &initial_gap,
        &config,
        true,
        EXPANDED_W_LOGICAL,
        EXPANDED_H_LOGICAL,
    );
    let (span_left, span_right) = ui::panel_horizontal_span_px(&expanded_bounds, initial_gap.dpi_scale);
    let (span_top, span_bottom) = if expanded_bounds.direction.is_vertical_taskbar() {
        ui::panel_vertical_span_px(&expanded_bounds, initial_gap.dpi_scale)
    } else {
        (expanded_bounds.y, expanded_bounds.y + expanded_bounds.height)
    };
    let taskbar_surface = if initial_gap.taskbar_hidden {
        theme::TaskbarSurface::fallback(system_light, color_prevalence, sys_accent)
    } else {
        theme::sample_taskbar_surface(
            initial_gap.edge,
            initial_gap.taskbar_left,
            initial_gap.taskbar_top,
            initial_gap.taskbar_right,
            initial_gap.taskbar_bottom,
            span_left,
            span_right,
            span_top,
            span_bottom,
            initial_gap.dpi_scale,
        )
        .unwrap_or_else(|| theme::TaskbarSurface::fallback(system_light, color_prevalence, sys_accent))
    };
    let initial_hidden_for_autohide = initial_gap.auto_hide && initial_gap.taskbar_hidden;

    let display_mode = taskbar::detect_display_mode(hwnd.0 as isize);
    let display_hz = display_mode.2;
    let (match_display, target_fps) = config.resolved_animation_fps(display_hz);
    let frame_pacer = FramePacer::new(send_hwnd, match_display, target_fps, display_hz);
    let clipboard_listener_registered = unsafe { AddClipboardFormatListener(hwnd).is_ok() };
    let lock_keys = hardware_hud::read_lock_keys();
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_LOCK_KEYS, LOCK_KEYS_POLL_MS, None);
    }

    let ctx = Rc::new(RefCell::new(AppContext {
        hwnd,
        config,
        media: MediaState::default(),
        media_synced_at: Instant::now(),
        media_seek_hold: None,
        stats: SystemStats::default(),
        timer: TimerState::default(),
        gap: initial_gap,
        bounds: initial_bounds,
        system_light,
        apps_light,
        color_prevalence,
        sys_accent,
        taskbar_surface,
        last_surface_sample: Instant::now(),
        ui,
        renderer,
        worker_rx,
        worker_tx,
        media_cmd_tx,
        discord_cmd_tx,
        lyrics_tx,
        ai_quota_refresh_tx,
        prev_discord_in_call: false,
        lyrics_track: None,
        lyrics_result: None,
        lyrics_id: 0,
        tray: TrayHandles {
            _tray: tray,
            item_pin,
            item_startup,
            id_toggle,
            id_pin,
            id_settings,
            id_realign,
            id_startup,
            id_quit,
        },
        anim_rate: AnimationRate::Idle,
        last_rendered_media_bucket: None,
        redraw_timer_deadline: None,
        display_hz,
        frame_pacer,
        tracking_mouse: false,
        hover_timer_active: false,
        paste_hotkey_registered: false,
        collapse_cooldown_until: Instant::now(),
        drag_restore_tab: None,
        settings_hwnd: HWND::default(),
        dialog_open: false,
        fullscreen_active: false,
        hidden_for_autohide: initial_hidden_for_autohide,
        dock_hidden: initial_hidden_for_autohide,
        lock_keys,
        display_mode,
        last_clock_minute: discord::now_unix_secs() / 60,
        clipboard_listener_registered,
        shelf_self_copy_until: Instant::now(),
        prev_privacy: None,
        ai_quota_initialized: false,
        ai_quota_warned: HashMap::new(),
        last_topmost_refresh: Instant::now(),
        last_trim: Instant::now(),
        drop_trigger,
        outbound_tile_drag,
        prev_power: None,
        low_battery_warned: false,
        critical_battery_warned: false,
        full_battery_warned: false,
        high_cpu_streak: 0,
        high_ram_streak: 0,
        last_cpu_alert: None,
        last_ram_alert: None,
        dismissed_agent_requests: Vec::new(),
    }));

    let raw_ctx = Rc::into_raw(ctx.clone());
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw_ctx as isize);
    }

    ctx.borrow_mut().render_now();
    trim_working_set();
    unsafe {
        if !ctx.borrow().is_dock_hidden() {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let settings_hwnd = ctx.borrow().settings_hwnd;
        settings::close(settings_hwnd);
        drop(ctx);
        if ole_initialized {
            OleUninitialize();
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<AppContext>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let ctx_ref = unsafe { &*ptr };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> LRESULT {
        match msg {
        WM_DROP_TRIGGER => {
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            if wparam.0 == TRIGGER_CAPTURE_STARTED {
                taskbar::ensure_topmost(hwnd.0 as isize);
            }
            if let Some(trigger) = ctx.drop_trigger.as_mut() {
                unsafe { let _ = KillTimer(Some(hwnd), TIMER_DROP_TRIGGER_HIDE); }
                if wparam.0 == TRIGGER_CAPTURE_ENDED {
                    // OLE can release mouse capture before delivering the drop.
                    unsafe { let _ = SetTimer(Some(hwnd), TIMER_DROP_TRIGGER_HIDE, 140, None); }
                } else {
                    trigger.set_active(wparam.0 == TRIGGER_CAPTURE_STARTED);
                    ctx.sync_drop_trigger();
                }
            }
            LRESULT(0)
        }
        WM_APP_WAKE => {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                ctx.drain_worker_events();
            } else {
                PENDING_WAKE.set(true);
            }
            LRESULT(0)
        }
        WM_APP_FRAME => {
            FRAME_PENDING.store(false, Ordering::Release);
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            if ctx.anim_rate != AnimationRate::Idle {
                ctx.advance_ui_frame(true);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let id = wparam.0;
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            match id {
                TIMER_UI_REDRAW => {
                    if ctx.redraw_timer_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        unsafe { let _ = KillTimer(Some(hwnd), TIMER_UI_REDRAW); }
                        ctx.redraw_timer_deadline = None;
                        ctx.advance_ui_frame(false);
                    }
                }
                TIMER_DROP_TRIGGER_HIDE => {
                    unsafe { let _ = KillTimer(Some(hwnd), TIMER_DROP_TRIGGER_HIDE); }
                    if let Some(trigger) = ctx.drop_trigger.as_mut() {
                        trigger.set_active(false);
                        ctx.sync_drop_trigger();
                    }
                }
                TIMER_HOVER_EXPAND if ctx.hover_timer_active => {
                    ctx.set_hover_timer(false);
                    if ctx.config.hover_to_expand && !ctx.ui.target_expanded && !ctx.ui.is_dragging
                        && ctx.ui.pressed_key.is_none() && !ctx.dialog_open && !ctx.is_dock_hidden()
                        && Instant::now() >= ctx.collapse_cooldown_until
                    {
                        if let Some((x, y)) = ctx.dock_pointer() {
                            if ctx.ui.pill_rect.contains(x, y) {
                                if let Some(tab) = ctx.ui.compact_hover_tab(x, y) {
                                    ctx.request_expand(false, Some(tab));
                                }
                            }
                        }
                    }
                }
                TIMER_POINTER_LEAVE => {
                    unsafe { let _ = KillTimer(Some(hwnd), TIMER_POINTER_LEAVE); }
                    if !ctx.tracking_mouse && ctx.ui.target_expanded && !ctx.ui.pinned && !ctx.dialog_open
                        && !ctx.ui.has_tile_drag() && !ctx.ui.is_media_scrubbing()
                        && !ctx.outbound_tile_drag.get() {
                        if ctx.dock_pointer().is_some() {
                            ctx.track_pointer_leave();
                        } else {
                            ctx.request_collapse();
                        }
                    }
                }
                TIMER_DRAG_LEAVE => {
                    unsafe { let _ = KillTimer(Some(hwnd), TIMER_DRAG_LEAVE); }
                    if ctx.ui.is_dragging {
                        ctx.end_file_drag();
                    }
                }
                TIMER_NOTICE => {
                    ctx.clear_timer_notice();
                    ctx.render_now();
                }
                TIMER_LOCK_KEYS => {
                    let next = hardware_hud::read_lock_keys();
                    let prev = ctx.lock_keys;
                    ctx.lock_keys = next;
                    let change = if next.caps_lock != prev.caps_lock {
                        Some(("caps_lock", "Caps Lock", next.caps_lock))
                    } else if next.num_lock != prev.num_lock {
                        Some(("num_lock", "Num Lock", next.num_lock))
                    } else {
                        None
                    };
                    if let Some((id, label, on)) = change {
                        ctx.present_notice(AlertBanner::notice(
                            id, AlertIcon::Glyph("\u{E765}"),
                            if on { AlertTone::Amber } else { AlertTone::Info },
                            label, if on { "On" } else { "Off" }, Duration::from_secs(2),
                            AlertCommand::OpenTab(Tab::System),
                        ));
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            ctx.track_pointer_leave();
            if ctx.ui.target_expanded && !ctx.paste_hotkey_registered {
                ctx.sync_paste_hotkey();
            }
            let (x, y) = pointer_position(lparam, ctx.gap.dpi_scale);
            if ctx.ui.update_media_scrub(x) {
                ctx.set_hover_timer(false);
                ctx.render_now();
                return LRESULT(0);
            }
            match ctx.ui.update_tile_drag(x, y) {
                FileDragUpdate::Outside(file) => {
                    let outbound = ctx.outbound_tile_drag.clone();
                    outbound.set(true);
                    let tile = ctx.config.shelf_items.iter().enumerate()
                        .find(|(_, item)| item.id == file.id)
                        .map(|(index, item)| (index, item.clone()));
                    if let Some((index, item)) = tile {
                        ctx.ui.begin_shelf_outbound(index, item, x, y);
                    }
                    ctx.render_now();
                    drop(ctx);
                    unsafe { let _ = ReleaseCapture(); }
                    // The OLE modal loop dispatches window messages on this same thread.
                    let outcome = file_drop::drag_file_out(hwnd, &file.path);
                    outbound.set(false);
                    if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                        let moved = outcome.as_ref().is_ok_and(|effect| effect.contains(DROPEFFECT_MOVE));
                        if moved {
                            ctx.remove_file_tile(&file);
                        } else if outcome.is_err() {
                            ctx.ui.show_toast("File unavailable");
                        }
                        ctx.ui.finish_shelf_outbound(!moved);
                        ctx.maybe_trim_working_set(Duration::from_secs(15));
                        if ctx.ui.target_expanded && !ctx.ui.pinned && ctx.dock_pointer().is_none() {
                            if !ctx.ui.shelf_departure_pending() {
                                ctx.request_collapse();
                                return LRESULT(0);
                            }
                            ctx.tracking_mouse = false;
                            unsafe { let _ = SetTimer(Some(hwnd), TIMER_POINTER_LEAVE, POINTER_LEAVE_MS, None); }
                        }
                        ctx.render_now();
                    }
                    return LRESULT(0);
                }
                FileDragUpdate::Redraw => {
                    ctx.set_hover_timer(false);
                    ctx.render_now();
                    return LRESULT(0);
                }
                FileDragUpdate::None => {}
            }
            let over_alert = ctx.ui.is_alert_visible() && ctx.ui.is_pointer_over_alert(x, y);
            ctx.ui.set_alert_hover_paused(over_alert);
            let over_pill = ctx.ui.pill_rect.contains(x, y);
            let should_hover_expand = over_pill && !over_alert && ctx.config.hover_to_expand
                && !ctx.ui.target_expanded && !ctx.ui.is_dragging && ctx.ui.pressed_key.is_none()
                && Instant::now() >= ctx.collapse_cooldown_until
                && ctx.ui.compact_hover_tab(x, y).is_some();
            ctx.set_hover_timer(should_hover_expand);
            unsafe { let _ = KillTimer(Some(hwnd), TIMER_POINTER_LEAVE); }
            if ctx.ui.update_hover_at(x, y) {
                ctx.render_now();
            } else {
                ctx.schedule_ui_redraw();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            ctx.tracking_mouse = false;
            ctx.set_hover_timer(false);
            ctx.ui.set_alert_hover_paused(false);
            ctx.sync_paste_hotkey();
            if ctx.ui.target_expanded && !ctx.ui.pinned && !ctx.ui.is_dragging {
                unsafe { let _ = SetTimer(Some(hwnd), TIMER_POINTER_LEAVE, POINTER_LEAVE_MS, None); }
            }
            ctx.ui.hovered_key = None;
            ctx.ui.set_hover(false);
            ctx.render_now();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            unsafe {
                SetCapture(hwnd);
            }
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            let (x, y) = pointer_position(lparam, ctx.gap.dpi_scale);
            ctx.set_hover_timer(false);
            ctx.ui.on_pointer_down(x, y);
            if ctx.ui.pressed_key.is_some() {
                ctx.render_now();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                unsafe {
                    let _ = ReleaseCapture();
                }
                return LRESULT(0);
            };
            let (x, y) = pointer_position(lparam, ctx.gap.dpi_scale);
            let media_dur = ctx.media.duration_secs;
            if let Some(target_secs) = ctx.ui.finish_media_scrub(x, media_dur) {
                unsafe {
                    let _ = ReleaseCapture();
                }
                ctx.process_ui_commands(vec![UiCommand::MediaSeek(target_secs)]);
                return LRESULT(0);
            }
            if let Some(file) = ctx.ui.finish_tile_drag(x, y) {
                ctx.remove_file_tile(&file);
            }
            unsafe {
                let _ = ReleaseCapture();
            }
            let prev_tab = ctx.ui.active_tab;
            let timer = ctx.timer.clone();
            let cmds = ctx.ui.on_pointer_up(x, y, &timer);
            if ctx.ui.active_tab != prev_tab && ctx.ui.active_tab == Tab::AiQuota {
                let _ = ctx.ai_quota_refresh_tx.send(());
            }
            ctx.process_ui_commands(cmds);
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_PASTE_SHELF as usize => {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                if ctx.ui.target_expanded && !ctx.is_dock_hidden() && !ctx.dialog_open {
                    ctx.paste_clipboard_to_shelf(None);
                }
            } else {
                PENDING_WAKE.set(true);
            }
            LRESULT(0)
        }
        WM_KEYDOWN
            if wparam.0 == usize::from(VK_V.0)
                && (unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } as u16 & 0x8000) != 0 =>
        {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                if ctx.ui.target_expanded && !ctx.is_dock_hidden() && !ctx.dialog_open {
                    ctx.paste_clipboard_to_shelf(None);
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE | WM_KEYDOWN if msg != WM_KEYDOWN || wparam.0 == usize::from(VK_ESCAPE.0) => {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                if ctx.ui.cancel_tile_drag() | ctx.ui.cancel_media_scrub() {
                    if msg != WM_CAPTURECHANGED {
                        unsafe { let _ = ReleaseCapture(); }
                    }
                    ctx.render_now();
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as f32;
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            let shelf_len = ctx.config.shelf_items.len();
            let apps_len = ctx.config.launcher_items.len();
            let static_lines = ctx.lyrics_result.as_ref().and_then(|result| result.as_ref().ok())
                .filter(|data| data.sync == lyrics::Sync::Static)
                .map_or(0, |data| data.lines.len());
            ctx.ui.on_wheel(delta, shelf_len, apps_len, static_lines);
            ctx.render_now();
            LRESULT(0)
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wparam.0 as *mut _);
            let paths = file_drop::paths_from_hdrop(hdrop);
            unsafe { DragFinish(hdrop); }
            if !paths.is_empty() {
                if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                    ctx.handle_file_drag(FileDrag::Drop(paths));
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                // Activation can be sent synchronously while opening Settings.
                unsafe { let _ = PostMessageW(Some(hwnd), WM_APP_DEACTIVATED, WPARAM(0), LPARAM(0)); }
            }
            LRESULT(0)
        }
        WM_APP_DEACTIVATED => {
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            if unsafe { GetForegroundWindow() } != hwnd
                && ctx.ui.target_expanded && !ctx.dialog_open && !ctx.ui.has_tile_drag()
                && !ctx.ui.is_media_scrubbing()
                && !ctx.outbound_tile_drag.get() && !ctx.ui.shelf_departure_pending()
            {
                ctx.request_collapse();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let cursor_id = if ctx_ref.try_borrow().is_ok_and(|ctx| ctx.ui.hovered_key.is_some()) {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            unsafe {
                if let Ok(hc) = LoadCursorW(None, cursor_id) {
                    SetCursor(Some(hc));
                }
            }
            LRESULT(1)
        }
        WM_CLIPBOARDUPDATE => {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                if ctx.config.clipboard_hud
                    && Instant::now() >= ctx.shelf_self_copy_until
                    && !ctx.ui.target_expanded
                    && !ctx.dialog_open
                {
                    if let Some((preview, sequence)) = shelf::inspect_clipboard_preview(hwnd) {
                        let banner = match preview {
                            shelf::ClipboardPreview::Screenshot => AlertBanner::screenshot(sequence),
                            shelf::ClipboardPreview::Files(paths) => {
                                let count = paths.len();
                                let first = paths
                                    .first()
                                    .and_then(|p| p.file_name())
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("File");
                                let label = if count == 1 {
                                    first.to_string()
                                } else {
                                    format!("{count} files copied")
                                };
                                AlertBanner::notice(
                                    format!("clipboard_files_{sequence}"), AlertIcon::Glyph("\u{E8F7}"),
                                    AlertTone::Info, label, "Save to Shelf", Duration::from_secs(4),
                                    AlertCommand::SaveClipboardToShelf(sequence),
                                )
                            }
                            shelf::ClipboardPreview::HexColor { hex, rgb: (r, g, b) } => AlertBanner::notice(
                                format!("clipboard_color_{sequence}"), AlertIcon::ColorSwatch(r, g, b),
                                AlertTone::Info, hex, format!("RGB({r}, {g}, {b})"),
                                Duration::from_millis(3200), AlertCommand::OpenTab(Tab::Shelf),
                            ),
                        };
                        ctx.present_notice(banner);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                let next_mode = taskbar::detect_display_mode(hwnd.0 as isize);
                let prev_mode = ctx.display_mode;
                ctx.apply_animation_pacing();
                ctx.refresh_settings();
                if next_mode != prev_mode && next_mode.0 > 0 && next_mode.1 > 0 {
                    ctx.display_mode = next_mode;
                    ctx.present_notice(AlertBanner::notice(
                        "display_mode", AlertIcon::Glyph("\u{E7F4}"), AlertTone::Info,
                        format!("{}×{} · {} Hz", next_mode.0, next_mode.1, next_mode.2),
                        "Display settings", Duration::from_millis(2600), AlertCommand::OpenTab(Tab::System),
                    ));
                }
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED | WM_DWMCOMPOSITIONCHANGED => {
            let Ok(mut ctx) = ctx_ref.try_borrow_mut() else {
                return LRESULT(0);
            };
            ctx.system_light = theme::read_system_uses_light_theme();
            ctx.apps_light = theme::read_apps_use_light_theme();
            ctx.color_prevalence = theme::read_color_prevalence();
            ctx.sys_accent = theme::read_system_accent_rgb();
            ctx.refresh_taskbar_surface(true);
            ctx.refresh_settings();
            ctx.render_now();
            LRESULT(0)
        }
        WM_QUERYENDSESSION => {
            if let Ok(ctx) = ctx_ref.try_borrow() {
                let _ = ctx.config.save();
            }
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                if let Ok(ctx) = ctx_ref.try_borrow() {
                    let _ = ctx.config.save();
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(ctx) = ctx_ref.try_borrow() {
                let _ = ctx.config.save();
            }
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Ok(mut ctx) = ctx_ref.try_borrow_mut() {
                let _ = ctx.config.save();
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_LOCK_KEYS);
                    let _ = KillTimer(Some(hwnd), TIMER_UI_REDRAW);
                    if ctx.clipboard_listener_registered {
                        let _ = RemoveClipboardFormatListener(hwnd);
                        ctx.clipboard_listener_registered = false;
                    }
                }
                if ctx.paste_hotkey_registered {
                    unsafe {
                        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PASTE_SHELF);
                    }
                    ctx.paste_hotkey_registered = false;
                }
            }
            unsafe {
                let _ = RevokeDragDrop(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(ptr));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }))
    .unwrap_or(LRESULT(0));

    if msg != WM_DESTROY
        && msg != WM_NCDESTROY
        && ctx_ref.try_borrow().is_ok()
        && PENDING_WAKE.replace(false)
    {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }

    result
}

fn pointer_position(coords: LPARAM, dpi_scale: f64) -> (f32, f32) {
    let scale = dpi_scale.max(0.5) as f32;
    let x = (coords.0 & 0xFFFF) as i16;
    let y = ((coords.0 >> 16) & 0xFFFF) as i16;
    (x as f32 / scale, y as f32 / scale)
}

fn spawn_media_thread(
    input: Receiver<MediaInput>,
    sender: std::sync::Weak<Sender<MediaInput>>,
    tx: Sender<WorkerEvent>,
    wake: SendHwnd,
) {
    std::thread::spawn(move || {
        media::run_media_worker(
            input,
            sender,
            |media| {
                let _ = tx.send(WorkerEvent::MediaUpdate(media));
                wake.wake();
            },
            || {
                let _ = tx.send(WorkerEvent::MediaCommandRejected);
                wake.wake();
            },
        );
    });
}

fn spawn_sysmon_thread(tx: Sender<WorkerEvent>, wake: SendHwnd) {
    std::thread::spawn(move || {
        let mut collector = SysMonCollector::new();
        std::thread::sleep(Duration::from_millis(350));
        loop {
            let stats = collector.sample();
            let _ = tx.send(WorkerEvent::StatsUpdate(stats));
            wake.wake();
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

fn spawn_windows_activity_thread(
    cmd_rx: Receiver<discord::DiscordAudioCommand>,
    tx: Sender<WorkerEvent>,
    wake: SendHwnd,
) {
    std::thread::spawn(move || {
        let com_ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        let mut discord_cache = discord::DiscordScanCache::default();
        let mut apps_cache = windows_activity::ConnectedAppsCache::default();
        let mut bt_watcher = hardware_hud::BluetoothWatcher::default();
        let mut audio_watcher = hardware_hud::AudioOutputWatcher::default();
        let mut notify_watcher = notify_hook::NotifyWatcher::default();
        let mut request_watcher = agent_requests::RequestWatcher::default();
        let _ = audio_watcher.poll_changed();
        let mut prev_notify: Option<notify_hook::NotifyPayload> = None;
        let mut prev_win = None;
        let mut prev_apps = None;
        let mut prev_download = None;
        let mut prev_request: Option<agent_requests::AgentRequest> = None;
        loop {
            let (win_act, apps, next_download, completed_path) =
                windows_activity::scan_connected_apps(
                    prev_download.as_ref(),
                    &mut discord_cache,
                    &mut apps_cache,
                );
            prev_download = next_download;
            let in_call = apps.discord.call.is_some();
            let mut woke = false;
            if Some(&win_act) != prev_win.as_ref()
                || Some(&apps) != prev_apps.as_ref()
                || completed_path.is_some()
            {
                if tx
                    .send(WorkerEvent::ConnectedAppsUpdate(
                        win_act,
                        apps.clone(),
                        completed_path,
                    ))
                    .is_err()
                {
                    break;
                }
                prev_win = Some(win_act);
                prev_apps = Some(apps);
                woke = true;
            }
            if let Some(dev) = audio_watcher.poll_changed() {
                if tx.send(WorkerEvent::AudioOutputChanged(dev)).is_err() {
                    break;
                }
                woke = true;
            }
            for bt_ev in bt_watcher.poll() {
                if tx.send(WorkerEvent::BluetoothEvent(bt_ev)).is_err() {
                    break;
                }
                woke = true;
            }
            let next_notify = notify_watcher.poll();
            if next_notify != prev_notify {
                if tx
                    .send(WorkerEvent::NotifyHookUpdate(next_notify.clone()))
                    .is_err()
                {
                    break;
                }
                prev_notify = next_notify;
                woke = true;
            }
            let next_request = request_watcher.poll();
            if next_request != prev_request {
                if tx
                    .send(WorkerEvent::AgentRequestUpdate(next_request.clone()))
                    .is_err()
                {
                    break;
                }
                prev_request = next_request;
                woke = true;
            }
            if woke {
                wake.wake();
            }
            let wait = if in_call {
                Duration::from_millis(350)
            } else {
                Duration::from_millis(1250)
            };
            match cmd_rx.recv_timeout(wait) {
                Ok(cmd) => {
                    discord::apply_audio_command(cmd, &mut discord_cache);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        if com_ok {
            unsafe {
                CoUninitialize();
            }
        }
    });
}

fn spawn_ai_quota_thread(
    refresh_rx: Receiver<()>,
    tx: Sender<WorkerEvent>,
    wake: SendHwnd,
) {
    std::thread::spawn(move || {
        let mut previous: Option<ai_quota::AiQuotaState> = None;
        let mut forced = true;
        loop {
            let current = ai_quota::collect_all();
            if forced || Some(&current) != previous.as_ref() {
                if tx.send(WorkerEvent::AiQuotaUpdate(current.clone())).is_err() {
                    break;
                }
                previous = Some(current);
                wake.wake();
            }
            match refresh_rx.recv_timeout(Duration::from_secs(20)) {
                Ok(()) => forced = true,
                Err(mpsc::RecvTimeoutError::Timeout) => forced = false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

fn spawn_timer_thread(tx: Sender<WorkerEvent>, wake: SendHwnd) {
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let _ = tx.send(WorkerEvent::TimerTick);
        wake.wake();
    });
}

fn spawn_taskbar_watcher_thread(tx: Sender<WorkerEvent>, wake: SendHwnd) {
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let mut watcher = taskbar::TaskbarUiaWatcher::new();
        let mut sleep_ms = 800u64;
        let mut last_snapshot = None;
        let mut last_publish = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(sleep_ms));
            let gap = watcher.poll_gap();
            sleep_ms = if gap.auto_hide { 180 } else { 800 };
            let fullscreen = taskbar::is_fullscreen_app_active();
            let snapshot = (gap, fullscreen);
            if last_snapshot.as_ref() == Some(&snapshot) && last_publish.elapsed() < Duration::from_secs(5) {
                continue;
            }
            let (gap, fullscreen) = snapshot.clone();
            last_snapshot = Some(snapshot);
            last_publish = Instant::now();
            if tx.send(WorkerEvent::TaskbarCheck(gap, fullscreen)).is_err() {
                break;
            }
            wake.wake();
        }
        drop(watcher);
        unsafe {
            CoUninitialize();
        }
    });
}

fn media_progress_bucket(media: &MediaState) -> Option<(u32, i32)> {
    if !media.active {
        return None;
    }
    let secs = media.position_secs.max(0.0) as u32;
    let px = if media.duration_secs > 0.0 {
        ((media.position_secs / media.duration_secs).clamp(0.0, 1.0) * 360.0).round() as i32
    } else {
        0
    };
    Some((secs, px))
}

#[allow(clippy::too_many_arguments)]
fn resolve_animation_rate(
    dock_hidden: bool,
    has_motion: bool,
    media_active: bool,
    media_playing: bool,
    lyrics_open: bool,
    lyrics_sync: Option<lyrics::Sync>,
    target_expanded: bool,
    active_tab: Tab,
    compact_play_media: bool,
    has_playback_meter: bool,
    animated_media_surface: bool,
) -> AnimationRate {
    if dock_hidden {
        return if has_motion {
            AnimationRate::Full
        } else {
            AnimationRate::Idle
        };
    }
    if has_motion {
        return AnimationRate::Full;
    }
    if media_active && media_playing && lyrics_open {
        if target_expanded && active_tab == Tab::Media {
            return match lyrics_sync {
                Some(lyrics::Sync::Syllable) => AnimationRate::LyricSweep,
                Some(lyrics::Sync::Line) => AnimationRate::Ambient,
                None | Some(lyrics::Sync::Static) => {
                    if has_playback_meter {
                        AnimationRate::Ambient
                    } else {
                        AnimationRate::ProgressOnly
                    }
                }
            };
        }
        if compact_play_media {
            match lyrics_sync {
                Some(lyrics::Sync::Syllable) => return AnimationRate::LyricSweep,
                Some(lyrics::Sync::Line) => return AnimationRate::Ambient,
                None | Some(lyrics::Sync::Static) => {}
            }
        }
    }
    if has_playback_meter {
        AnimationRate::Ambient
    } else if animated_media_surface {
        AnimationRate::ProgressOnly
    } else {
        AnimationRate::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn animation_rate_scales_fps_tiers_cleanly() {
        assert_eq!(AnimationRate::Idle.effective_fps(true, 120, 164), None);
        assert_eq!(AnimationRate::ProgressOnly.effective_fps(true, 120, 164), Some(4));
        assert_eq!(AnimationRate::Ambient.effective_fps(true, 120, 164), Some(30));
        assert_eq!(AnimationRate::LyricSweep.effective_fps(true, 120, 164), Some(60));
        assert_eq!(AnimationRate::Full.effective_fps(true, 120, 164), Some(164));
        assert_eq!(AnimationRate::Full.effective_fps(false, 60, 164), Some(60));
        assert_eq!(AnimationRate::LyricSweep.effective_fps(false, 30, 164), Some(30));

        // Motion springs always get full refresh rate even over lyrics or meter
        assert_eq!(
            resolve_animation_rate(
                false, true, true, true, true, Some(lyrics::Sync::Syllable),
                true, Tab::Media, false, true, true,
            ),
            AnimationRate::Full
        );
        // Word-by-word lyrics get 60 Hz tier; line-synced gets 30 Hz; static/no-meter gets 4 Hz
        assert_eq!(
            resolve_animation_rate(
                false, false, true, true, true, Some(lyrics::Sync::Syllable),
                true, Tab::Media, false, true, true,
            ),
            AnimationRate::LyricSweep
        );
        assert_eq!(
            resolve_animation_rate(
                false, false, true, true, true, Some(lyrics::Sync::Line),
                false, Tab::Media, true, false, true,
            ),
            AnimationRate::Ambient
        );
        // Settled compact equalizer or settled expanded Media tab with equalizer uses 30 Hz
        assert_eq!(
            resolve_animation_rate(
                false, false, true, true, false, None,
                true, Tab::Media, false, true, true,
            ),
            AnimationRate::Ambient
        );
        // Thin-line or media surface without equalizer drops to 4 Hz
        assert_eq!(
            resolve_animation_rate(
                false, false, true, true, false, None,
                false, Tab::Media, false, false, true,
            ),
            AnimationRate::ProgressOnly
        );
        // Settled non-media tab (e.g. Timer) even while music plays goes completely Idle (0 Hz)
        assert_eq!(
            resolve_animation_rate(
                false, false, true, true, false, None,
                true, Tab::Timer, false, false, false,
            ),
            AnimationRate::Idle
        );
    }

    #[test]
    fn media_progress_bucket_quantizes_seconds_and_pixel_steps() {
        let mut media = MediaState::default();
        assert_eq!(media_progress_bucket(&media), None);

        media.active = true;
        media.duration_secs = 180.0;
        media.position_secs = 19.1;
        let b1 = media_progress_bucket(&media);
        media.position_secs = 19.2;
        assert_eq!(media_progress_bucket(&media), b1);
        media.position_secs = 19.8;
        assert_ne!(media_progress_bucket(&media), b1);
    }
}
