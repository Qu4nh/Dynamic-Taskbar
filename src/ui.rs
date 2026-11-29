use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::ai_quota::{self, AiProvider, AiQuotaState};
use crate::config::AppConfig;
use crate::discord;
use crate::lyrics::{self, LookupError, Sync};
use crate::media::MediaState;
use crate::render::{D2dRenderer, LyricPaint, PanelSeamEdge, TextAlign};
use crate::shelf::{self, ShelfItem};
use crate::spring::{
    COLLAPSE_PRESET, CONTENT_PRESET, EXPAND_PRESET, HOVER_PRESET, MORPH_PRESET, POP_PRESET,
    Spring, TAB_PRESET,
};
use crate::sysmon::SystemStats;
use crate::taskbar::{DockWindowBounds, PanelDirection, TaskbarGap};
use crate::theme::{lerp_color, rgba, rgba_f, with_alpha, TaskbarSurface, ThemePalette};
use crate::timer::TimerState;
use crate::windows_activity::{
    ConnectedApps, WindowsActivities, WindowsActivity, ai_provider_icon_sources, local_clock_strings,
};

pub const EXPANDED_W_LOGICAL: i32 = 404;
pub const EXPANDED_H_LOGICAL: i32 = 216;
pub const ALERT_W_LOGICAL: i32 = 344;
pub const ALERT_ACTION_W_LOGICAL: i32 = 404;
pub const ALERT_INFO_H_LOGICAL: i32 = 66;
const COLLAPSED_H: f32 = 36.0;
const COLLAPSED_R: f32 = 11.0;
const EXPANDED_R: f32 = 14.0;
const PANEL_INSET: f32 = 12.0;
const PANEL_HEADER_TOP: f32 = 10.0;
const PANEL_HEADER_HEIGHT: f32 = 26.0;
const PANEL_BODY_TOP: f32 = PANEL_HEADER_TOP + PANEL_HEADER_HEIGHT + 10.0;
const TASKBAR_BLEND_DEPTH: f32 = 10.0;
pub const PANEL_SHOULDER_LOGICAL: f32 = 11.0;
const TASKBAR_ROW_MIN_WIDTH: f32 = 122.0;
const TASKBAR_ROW_HEIGHT: f32 = 34.0;
const FILE_GRID_COLUMNS: usize = 5;
const FILE_GRID_ROW: f32 = 80.0;
const SHELF_ENTER_TIME: Duration = Duration::from_millis(270);
const SHELF_EXIT_TIME: Duration = Duration::from_millis(190);
const SECONDARY_DWELL: Duration = Duration::from_secs(4);
const SECONDARY_TRANSITION: Duration = Duration::from_millis(280);
const SCREENSHOT_NOTICE_TIME: Duration = Duration::from_secs(12);
const MAX_COMPACT_ACTIVITIES: usize = 3 + WindowsActivity::ALL.len() + 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTile {
    pub id: String,
    pub path: String,
}

struct FileTileDrag {
    file: FileTile,
    origin: (f32, f32),
    cursor: (f32, f32),
    grab_offset: (f32, f32),
    card_size: (f32, f32),
    started: bool,
}

struct ShelfArrival {
    id: String,
    start: Instant,
}

struct ShelfDeparture {
    item: ShelfItem,
    card: Rect,
    offset: (f32, f32),
    start: Instant,
}

impl ShelfArrival {
    fn progress(&self, now: Instant) -> f32 {
        (now.saturating_duration_since(self.start).as_secs_f32() / SHELF_ENTER_TIME.as_secs_f32()).min(1.0)
    }
}

impl ShelfDeparture {
    fn progress(&self, now: Instant) -> f32 {
        (now.saturating_duration_since(self.start).as_secs_f32() / SHELF_EXIT_TIME.as_secs_f32()).min(1.0)
    }
}

pub enum FileDragUpdate {
    None,
    Redraw,
    Outside(FileTile),
}

struct DockSurface {
    pill: Rect,
    reveal: Rect,
    panel_x: f32,
    panel_y: f32,
    seam: f32,
    progress: f32,
    attachment: f32,
    radius: f32,
    direction: PanelDirection,
    is_floating: bool,
}

pub struct DockAppearance {
    pub system_light: bool,
    pub taskbar_surface: Option<TaskbarSurface>,
    pub accent: (f32, f32, f32),
    pub thin_line_mode: bool,
}

pub fn panel_horizontal_span_px(bounds: &DockWindowBounds, dpi: f64) -> (i32, i32) {
    let scale = dpi.max(0.5) as f32;
    let win_w = bounds.width as f32 / scale;
    let cx = bounds.pill_center_in_window_x as f32;
    let panel_w = EXPANDED_W_LOGICAL as f32;
    let margin = PANEL_SHOULDER_LOGICAL + 2.0;
    let panel_x = if win_w < panel_w + margin * 2.0 {
        (cx - panel_w * 0.5).clamp(2.0, (win_w - panel_w - 2.0).max(2.0))
    } else {
        (cx - panel_w * 0.5).clamp(margin, (win_w - panel_w - margin).max(margin))
    };
    let left = bounds.x + ((panel_x - PANEL_SHOULDER_LOGICAL) * scale).floor() as i32;
    let right = bounds.x + ((panel_x + panel_w + PANEL_SHOULDER_LOGICAL) * scale).ceil() as i32;
    (left, right)
}

pub fn panel_vertical_span_px(bounds: &DockWindowBounds, dpi: f64) -> (i32, i32) {
    let scale = dpi.max(0.5) as f32;
    let win_h = bounds.height as f32 / scale;
    let cy = bounds.pill_center_in_window_y as f32;
    let panel_h = EXPANDED_H_LOGICAL as f32;
    let margin = PANEL_SHOULDER_LOGICAL + 2.0;
    let panel_y = (cy - panel_h * 0.5).clamp(margin, (win_h - panel_h - margin).max(margin));
    let top = bounds.y + ((panel_y - PANEL_SHOULDER_LOGICAL) * scale).floor() as i32;
    let bottom = bounds.y + ((panel_y + panel_h + PANEL_SHOULDER_LOGICAL) * scale).ceil() as i32;
    (top, bottom)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Media,
    Shelf,
    System,
    Timer,
    AiQuota,
    Apps,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Media,
        Tab::Shelf,
        Tab::System,
        Tab::Timer,
        Tab::AiQuota,
        Tab::Apps,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Media => "Media",
            Tab::Shelf => "Shelf",
            Tab::System => "System",
            Tab::Timer => "Timer",
            Tab::AiQuota => "AI Quota",
            Tab::Apps => "Apps",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Tab::Media => "\u{E8D6}",     // MusicNote
            Tab::Shelf => "\u{E8B7}",     // Folder
            Tab::System => "\u{E9D9}",    // Diagnostics
            Tab::Timer => "\u{E916}",     // Stopwatch
            Tab::AiQuota => "\u{E99A}",   // Robot/AI
            Tab::Apps => "\u{E71D}",      // AllApps
        }
    }

    pub fn config_key(self) -> &'static str {
        match self {
            Tab::Media => "media",
            Tab::Shelf => "shelf",
            Tab::System => "system",
            Tab::Timer => "timer",
            Tab::AiQuota => "ai_quota",
            Tab::Apps => "apps",
        }
    }

    pub fn from_config_key(key: &str) -> Option<Tab> {
        match key {
            "media" => Some(Tab::Media),
            "shelf" => Some(Tab::Shelf),
            "system" => Some(Tab::System),
            "timer" => Some(Tab::Timer),
            "ai_quota" => Some(Tab::AiQuota),
            "apps" => Some(Tab::Apps),
            _ => None,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Tab::Media => "Now playing, playback controls, and word-by-word lyrics",
            Tab::Shelf => "Quick drag-and-drop file shelf and clipboard screenshots",
            Tab::System => "CPU, RAM, battery, and live network throughput",
            Tab::Timer => "Focus countdown timer, presets, and stopwatch",
            Tab::AiQuota => "Detected AI CLI assistants and session quota monitor",
            Tab::Apps => "Discord, live calls, downloads, To Do, Email, and app shortcuts",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HitAction {
    OpenPill(Tab),
    SelectTab(Tab),
    TogglePin,
    OpenSettings,
    ToggleLyrics,
    RetryLyrics,
    OpenLyricsLink(String),
    MediaPrev,
    MediaToggle,
    MediaNext,
    MediaSeek,
    ShelfAdd,
    ShelfCopyAll,
    ShelfClear,
    ShelfPaste,
    ShelfScreenshot,
    ShelfCopyItem(usize),
    ShelfTile(FileTile),
    ShelfRevealItem(usize),
    ShelfRemoveItem(usize),
    TimerPreset(u32, &'static str),
    TimerDelta(i32),
    TimerToggle,
    TimerReset,
    TimerMode(bool),
    StopwatchToggle,
    StopwatchReset,
    StopwatchLap,
    AppLaunch(usize),
    AppRemove(usize),
    AppAddFile,
    AppAddFolder,
    OpenWindowsActivity(WindowsActivity),
    FocusAppWindow(isize),
    OpenDownloads,
    DiscordToggleMute,
    DiscordToggleDeafen,
    OpenDiscord,
    OpenAiProvider(AiProvider),
    RefreshAiQuota,
    AlertAction(AlertCommand),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertTone {
    Info,
    Green,
    Amber,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlertIcon {
    Glyph(&'static str),
    ColorSwatch(u8, u8, u8),
    AiProvider(AiProvider),
    ExePath(Option<String>, &'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlertCommand {
    Dismiss,
    TimerAdd5m,
    OpenDownloads,
    AddFileToShelf(PathBuf),
    RevealFile(PathBuf),
    SaveClipboardToShelf(u32),
    OpenTab(Tab),
    FocusAgent(AiProvider),
    DiscordToggleMute,
    OpenDiscord,
    AgentHookDecision {
        path: PathBuf,
        id: String,
        allow: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertButton {
    pub label: String,
    pub command: AlertCommand,
}

#[derive(Clone, Debug)]
pub struct AlertBanner {
    pub id: String,
    pub icon: AlertIcon,
    pub tone: AlertTone,
    pub title: String,
    pub subtitle: String,
    pub badge: Option<String>,
    pub actions: Vec<AlertButton>,
    pub expires_at: Option<Instant>,
    pub click_command: Option<AlertCommand>,
}

impl AlertBanner {
    pub fn screenshot(sequence: u32) -> Self {
        Self {
            id: format!("clipboard_screenshot_{sequence}"),
            icon: AlertIcon::Glyph("\u{E722}"),
            tone: AlertTone::Info,
            title: "Vừa chụp màn hình".into(),
            subtitle: String::new(),
            badge: None,
            actions: vec![AlertButton {
                label: "Lưu vào Shelf".into(),
                command: AlertCommand::SaveClipboardToShelf(sequence),
            }],
            expires_at: Some(Instant::now() + SCREENSHOT_NOTICE_TIME),
            click_command: None,
        }
    }

    pub fn notice(
        id: impl Into<String>,
        icon: AlertIcon,
        tone: AlertTone,
        title: impl Into<String>,
        subtitle: impl Into<String>,
        duration: Duration,
        command: AlertCommand,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            tone,
            title: title.into(),
            subtitle: subtitle.into(),
            badge: None,
            actions: Vec::new(),
            expires_at: Some(Instant::now() + duration),
            click_command: Some(command),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HitRect {
    pub rect: Rect,
    pub key: String,
    pub action: HitAction,
}

pub enum UiCommand {
    OpenPill(Tab),
    OpenSettings,
    ToggleLyrics,
    RetryLyrics,
    OpenLyricsLink(String),
    SetPinned(bool),
    MediaPrev,
    MediaToggle,
    MediaNext,
    MediaSeek(f64),
    ShelfAddDialog,
    ShelfCopyAll,
    ShelfClear,
    ShelfPaste,
    ShelfScreenshot,
    ShelfCopyItem(usize),
    ShelfOpenItem(String),
    ShelfRevealItem(usize),
    ShelfRemoveItem(usize),
    TimerPreset(u32, String),
    TimerToggle,
    TimerReset,
    TimerMode(bool),
    StopwatchToggle,
    StopwatchReset,
    StopwatchLap,
    AppLaunch(usize),
    AppRemove(usize),
    AppBrowse(bool),
    OpenWindowsActivity(WindowsActivity),
    FocusAppWindow(isize),
    OpenDownloads,
    DiscordToggleMute,
    DiscordToggleDeafen,
    OpenDiscord,
    OpenAiProvider(AiProvider),
    RefreshAiQuota,
    SetTheme(String),
    SetAlignMode(String),
    SetTaskbarSlot(String),
    SetOffset(i32),
    SetPillWidth(i32),
    SetIdleMode(String),
    SetIdleWidget(String),
    SetAiQuotaPrimary(String),
    ToggleAppIntegrations,
    ToggleAlertBanners,
    ToggleClipboardHud,
    SetFullscreenMode(String),
    ToggleHudOverFullscreen,
    ToggleHoverExpand,
    SetAnimationFps(String),
    TogglePanelTab(String),
    MovePanelTab(String, i32),
    ResetPanelTabs,
    ToggleStartup,
    RealignGap,
    AlertAction(AlertCommand),
    QuitApp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompactActivity {
    LiveCall,
    LiveRecording,
    LiveDownload,
    LiveWinProcess,
    LiveAiAgent,
    PlayMedia,
    Countdown,
    Stopwatch,
    TimerFinished,
    Shelf,
    NetTransfer,
    Windows(WindowsActivity),
    AiQuota,
    Clock,
    AppsIdle,
    System,
    Nothing,
}

impl CompactActivity {
    fn tab(self) -> Tab {
        match self {
            Self::PlayMedia | Self::Nothing => Tab::Media,
            Self::Countdown | Self::Stopwatch | Self::TimerFinished | Self::Clock => Tab::Timer,
            Self::Shelf => Tab::Shelf,
            Self::LiveAiAgent | Self::AiQuota => Tab::AiQuota,
            Self::LiveCall
            | Self::LiveRecording
            | Self::LiveDownload
            | Self::LiveWinProcess
            | Self::AppsIdle
            | Self::Windows(_) => Tab::Apps,
            Self::NetTransfer | Self::System => Tab::System,
        }
    }
}

#[derive(Default)]
struct SecondaryCarousel {
    current: Option<CompactActivity>,
    outgoing: Option<(CompactActivity, Instant)>,
    next_at: Option<Instant>,
}

impl SecondaryCarousel {
    fn select(&mut self, activities: &[CompactActivity], now: Instant, paused: bool) -> Option<CompactActivity> {
        let Some(&first) = activities.first() else {
            *self = Self::default();
            return None;
        };
        let current_index = self.current.and_then(|current| activities.iter().position(|&a| a == current));
        if activities.len() == 1 || current_index.is_none() {
            self.current = Some(first);
            self.outgoing = None;
            self.next_at = (activities.len() > 1).then_some(now + SECONDARY_DWELL);
        } else if paused || self.next_at.is_none() {
            self.next_at = Some(now + SECONDARY_DWELL);
        } else if self.next_at.is_some_and(|at| now >= at) {
            let index = current_index.unwrap_or(0);
            self.outgoing = Some((activities[index], now));
            self.current = Some(activities[(index + 1) % activities.len()]);
            self.next_at = Some(now + SECONDARY_DWELL);
        }
        if self.outgoing.is_some_and(|(activity, started)|
            !activities.contains(&activity) || now.saturating_duration_since(started) >= SECONDARY_TRANSITION)
        {
            self.outgoing = None;
        }
        self.current
    }

    fn transition(&self, now: Instant) -> Option<(CompactActivity, f32)> {
        let (activity, started) = self.outgoing?;
        let t = now.saturating_duration_since(started).as_secs_f32() / SECONDARY_TRANSITION.as_secs_f32();
        (t < 1.0).then_some((activity, t * t * (3.0 - 2.0 * t)))
    }
}

fn live_activities(
    playing: bool,
    has_media: bool,
    timer: Option<CompactActivity>,
    has_files: bool,
    dragging: bool,
) -> [Option<CompactActivity>; 3] {
    use CompactActivity::*;
    let media = has_media.then_some(PlayMedia);
    let shelf = (has_files || dragging).then_some(Shelf);
    if dragging {
        [shelf, media, timer]
    } else if timer == Some(TimerFinished) || !playing {
        [timer, media, shelf]
    } else {
        [media, timer, shelf]
    }
}

fn smart_activities(
    playing: bool,
    has_media: bool,
    timer: Option<CompactActivity>,
    stopwatch_active: bool,
    has_files: bool,
    dragging: bool,
    net_busy: bool,
) -> [Option<CompactActivity>; 3] {
    let base_timer = timer.or_else(|| stopwatch_active.then_some(CompactActivity::Stopwatch));
    let mut slots = live_activities(playing, has_media, base_timer, has_files, dragging);
    if net_busy {
        if slots[1].is_none() {
            slots[1] = Some(CompactActivity::NetTransfer);
        } else if slots[2].is_none() {
            slots[2] = Some(CompactActivity::NetTransfer);
        }
    }
    slots
}

fn add_windows_activities(
    slots: &mut [Option<CompactActivity>],
    state: WindowsActivities,
    dragging: bool,
) {
    for activity in WindowsActivity::ALL {
        if !activity.active(state) {
            continue;
        }
        let index = slots.iter().position(Option::is_none).or_else(|| {
            slots.iter().rposition(|slot| matches!(slot, Some(CompactActivity::NetTransfer))
                || (!dragging && matches!(slot, Some(CompactActivity::Shelf))))
        });
        if let Some(index) = index {
            slots[index] = Some(CompactActivity::Windows(activity));
        }
    }
}

fn add_app_integrations(
    slots: &mut [Option<CompactActivity>],
    apps: &ConnectedApps,
    ai: &AiQuotaState,
    dragging: bool,
) {
    let urgent = [
        apps.recording.as_ref().map(|_| CompactActivity::LiveRecording),
        (apps.call.is_some() || apps.discord.call.is_some()).then_some(CompactActivity::LiveCall),
    ];
    for item in urgent.into_iter().flatten() {
        if !dragging && !matches!(slots[0], Some(CompactActivity::TimerFinished)) {
            let position = slots.iter().position(|slot| slot.is_some())
                .filter(|&index| matches!(slots[index],
                    Some(CompactActivity::PlayMedia | CompactActivity::Countdown | CompactActivity::Stopwatch)))
                .map_or(0, |index| index + 1);
            if let Some(end) = (position..slots.len()).rev().find(|&index|
                !matches!(slots[index], Some(CompactActivity::Countdown | CompactActivity::Stopwatch)))
            {
                slots.copy_within(position..end, position + 1);
                slots[position] = Some(item);
            }
        } else if let Some(idx) = slots.iter().position(Option::is_none) {
            slots[idx] = Some(item);
        }
    }

    let secondary = [
        apps.download.as_ref().map(|_| CompactActivity::LiveDownload),
        apps.win_process.as_ref().map(|_| CompactActivity::LiveWinProcess),
        ai.active_provider().map(|_| CompactActivity::LiveAiAgent),
    ];
    for item in secondary.into_iter().flatten() {
        if slots.contains(&Some(item)) {
            continue;
        }
        let idx = slots.iter().position(Option::is_none).or_else(|| {
            slots.iter().rposition(|slot| {
                matches!(slot, Some(CompactActivity::NetTransfer))
                    || (!dragging && matches!(slot, Some(CompactActivity::Shelf)))
            })
        });
        if let Some(idx) = idx {
            slots[idx] = Some(item);
        }
    }
    if apps.discord.call.is_some() {
        for slot in slots.iter_mut() {
            if matches!(slot, Some(CompactActivity::Windows(WindowsActivity::Discord))) {
                *slot = None;
            }
        }
    }
}

fn default_idle_activity(cfg: &AppConfig, _media_active: bool) -> CompactActivity {
    match cfg.idle_widget.as_str() {
        "ai_quota" => CompactActivity::AiQuota,
        "clock" => CompactActivity::Clock,
        "media" => CompactActivity::PlayMedia,
        "apps" => CompactActivity::AppsIdle,
        "nothing" => CompactActivity::Nothing,
        _ => CompactActivity::System,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CoverFlipFrame {
    show_new: bool,
    sx: f32,
    sy: f32,
    skew_y: f32,
    ty: f32,
    shade_alpha: f32,
}

fn compute_cover_flip(progress: f32, dir: f32) -> CoverFlipFrame {
    let t = progress.clamp(0.0, 1.0);
    let eased = if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    };
    let theta = eased * std::f32::consts::PI;
    let cos_t = theta.cos();
    let sin_t = theta.sin().max(0.0);
    let show_new = eased >= 0.5;
    CoverFlipFrame {
        show_new,
        sx: cos_t.abs().max(0.03),
        sy: 1.0 - 0.06 * sin_t,
        skew_y: dir * 0.14 * sin_t * if show_new { -1.0 } else { 1.0 },
        ty: -3.0 * sin_t,
        shade_alpha: 0.34 * sin_t,
    }
}

pub struct UiController {
    pub sp_w: Spring,
    pub sp_h: Spring,
    pub sp_r: Spring,
    pub sp_hover: Spring,
    pub sp_tab_x: Spring,
    pub sp_tab_w: Spring,
    pub sp_tab_slide: Spring,
    pub sp_tab_fade: Spring,
    pub sp_press: Spring,
    pub sp_art_scale: Spring,

    pub expanded: bool,
    pub target_expanded: bool,
    pub pinned: bool,
    pub is_dragging: bool,
    pub active_tab: Tab,
    pub enabled_tabs: Vec<Tab>,
    pub tab_bar_scroll: f32,
    pub tab_bar_max_scroll: f32,
    pub lyrics_open: bool,
    lyrics_scroll: usize,
    lyrics_motion: Spring,
    lyrics_phase: f32,
    lyrics_tint: Option<D2D1_COLOR_F>,
    smooth_accent: Option<(f32, f32, f32)>,
    accent_settling: bool,
    last_track_sig: String,
    art_flip_progress: f32,
    art_flip_dir: f32,
    pending_art_flip_dir: f32,
    last_thumb_id: u64,
    art_flip_start_thumb_id: u64,
    media_seek_bar: Option<Rect>,
    media_scrub_active: bool,
    media_scrub_ratio: Option<f32>,

    pub hovered_key: Option<String>,
    pub pressed_key: Option<String>,
    last_pressed_key: Option<String>,
    pub shelf_scroll: f32,
    shelf_view: Option<Rect>,
    shelf_arrivals: Vec<ShelfArrival>,
    shelf_departures: Vec<ShelfDeparture>,
    shelf_outbound: Option<String>,
    tile_drag: Option<FileTileDrag>,
    tile_trash: Option<Rect>,
    tile_trash_hot: bool,
    panel_reveal: Option<Rect>,
    pub apps_scroll: f32,
    pub ai_scroll: f32,
    pub windows_activities: WindowsActivities,
    pub connected_apps: ConnectedApps,
    pub ai_quota: AiQuotaState,
    apps_view_height: f32,
    ai_view_height: f32,
    apps_tile_count: usize,
    pub pill_rect: Rect,

    toast: Option<(String, Instant)>,
    timer_notice_until: Option<Instant>,
    pub alert: Option<AlertBanner>,
    pub sp_alert: Spring,
    alert_closing: bool,
    alert_hover_paused: bool,
    alert_rect: Option<Rect>,
    #[cfg(test)]
    alert_title_rect: Option<Rect>,
    #[cfg(test)]
    alert_badge_rect: Option<Rect>,
    compact: CompactActivity,
    compact_secondary: Option<(CompactActivity, Rect)>,
    secondary_carousel: SecondaryCarousel,
    hit_rects: Vec<HitRect>,
    last_tick: Instant,
    eq_phase: f32,
}

impl UiController {
    pub fn new(initial_pill_w: f32) -> Self {
        Self {
            sp_w: Spring::new(initial_pill_w, EXPAND_PRESET),
            sp_h: Spring::new(COLLAPSED_H, EXPAND_PRESET),
            sp_r: Spring::new(COLLAPSED_R, MORPH_PRESET),
            sp_hover: Spring::new(0.0, HOVER_PRESET),
            sp_tab_x: Spring::new(0.0, TAB_PRESET),
            sp_tab_w: Spring::new(28.0, TAB_PRESET),
            sp_tab_slide: Spring::new(0.0, CONTENT_PRESET),
            sp_tab_fade: Spring::new(1.0, CONTENT_PRESET),
            sp_press: Spring::new(0.0, POP_PRESET),
            sp_art_scale: Spring::new(1.0, POP_PRESET),
            expanded: false,
            target_expanded: false,
            pinned: false,
            is_dragging: false,
            active_tab: Tab::Media,
            enabled_tabs: Tab::ALL.to_vec(),
            tab_bar_scroll: 0.0,
            tab_bar_max_scroll: 0.0,
            lyrics_open: false,
            lyrics_scroll: 0,
            lyrics_motion: Spring::new(-1.0, HOVER_PRESET),
            lyrics_phase: 0.0,
            lyrics_tint: None,
            smooth_accent: None,
            accent_settling: false,
            last_track_sig: String::new(),
            art_flip_progress: 1.0,
            art_flip_dir: 1.0,
            pending_art_flip_dir: 1.0,
            last_thumb_id: 0,
            art_flip_start_thumb_id: 0,
            media_seek_bar: None,
            media_scrub_active: false,
            media_scrub_ratio: None,
            hovered_key: None,
            pressed_key: None,
            last_pressed_key: None,
            shelf_scroll: 0.0,
            shelf_view: None,
            shelf_arrivals: Vec::new(),
            shelf_departures: Vec::new(),
            shelf_outbound: None,
            tile_drag: None,
            tile_trash: None,
            tile_trash_hot: false,
            panel_reveal: None,
            apps_scroll: 0.0,
            ai_scroll: 0.0,
            windows_activities: WindowsActivities::default(),
            connected_apps: ConnectedApps::default(),
            ai_quota: AiQuotaState::default(),
            apps_view_height: 0.0,
            ai_view_height: 0.0,
            apps_tile_count: 0,
            pill_rect: Rect::new(0.0, 0.0, initial_pill_w, COLLAPSED_H),
            toast: None,
            timer_notice_until: None,
            alert: None,
            sp_alert: Spring::new(0.0, EXPAND_PRESET),
            alert_closing: false,
            alert_hover_paused: false,
            alert_rect: None,
            #[cfg(test)]
            alert_title_rect: None,
            #[cfg(test)]
            alert_badge_rect: None,
            compact: CompactActivity::System,
            compact_secondary: None,
            secondary_carousel: SecondaryCarousel::default(),
            hit_rects: Vec::new(),
            last_tick: Instant::now(),
            eq_phase: 0.0,
        }
    }

    pub fn next_redraw_deadline(&self, visible: bool) -> Option<Instant> {
        let alert = self.alert.as_ref()
            .filter(|_| !self.alert_closing && !self.alert_hover_paused)
            .and_then(|alert| alert.expires_at);
        let carousel = self.secondary_carousel.next_at.filter(|_| {
            visible && !self.expanded && !self.target_expanded
                && self.sp_hover.target <= 0.01 && self.pressed_key.is_none()
        });
        [alert, self.toast.as_ref().map(|(_, until)| *until), carousel]
            .into_iter().flatten().min()
    }

    pub fn has_animated_media_surface(&self, timed_lyrics: bool) -> bool {
        (self.target_expanded && self.active_tab == Tab::Media)
            || (!self.expanded && self.compact == CompactActivity::PlayMedia && self.lyrics_open && timed_lyrics)
    }

    pub fn shows_compact_lyrics_bar(&self) -> bool {
        !self.expanded && self.compact == CompactActivity::PlayMedia
    }

    pub fn has_toast(&self) -> bool {
        self.toast.is_some()
    }

    pub fn meter_phase(&self) -> f32 {
        self.eq_phase
    }

    pub fn cover_accent(&self) -> Option<(f32, f32, f32)> {
        self.smooth_accent
    }

    pub fn shows_clock(&self) -> bool {
        !self.expanded && self.compact == CompactActivity::Clock
    }

    pub fn shows_call_duration(&self) -> bool {
        if self.expanded {
            self.active_tab == Tab::Apps
        } else {
            self.compact == CompactActivity::LiveCall
        }
    }

    pub fn stats_need_redraw(&self, previous: &SystemStats, current: &SystemStats) -> bool {
        if self.expanded && self.active_tab == Tab::System {
            return true;
        }
        let rates = |stats: &SystemStats| stats.net_down_bps.max(stats.net_up_bps);
        let threshold = 4 * 1024 * 1024;
        let crossed_threshold = (rates(previous) >= threshold) != (rates(current) >= threshold);
        if crossed_threshold {
            return true;
        }
        if self.expanded {
            return false;
        }
        match self.compact {
            CompactActivity::System => {
                previous.cpu_percent.round_ties_even() != current.cpu_percent.round_ties_even()
                    || previous.ram_percent.round_ties_even() != current.ram_percent.round_ties_even()
                    || format_rate(previous.net_down_bps) != format_rate(current.net_down_bps)
                    || format_rate(previous.net_up_bps) != format_rate(current.net_up_bps)
            }
            CompactActivity::Clock => previous.battery_percent != current.battery_percent
                || (current.battery_percent.is_none()
                    && previous.cpu_percent.round_ties_even() != current.cpu_percent.round_ties_even()),
            CompactActivity::NetTransfer => {
                format_rate(previous.net_down_bps) != format_rate(current.net_down_bps)
                    || format_rate(previous.net_up_bps) != format_rate(current.net_up_bps)
            }
            _ => self.compact_secondary.is_some_and(|(activity, _)| activity == CompactActivity::NetTransfer)
                && format_rate(rates(previous)) != format_rate(rates(current)),
        }
    }

    pub fn has_motion(&self) -> bool {
        [
            &self.sp_w, &self.sp_h, &self.sp_r, &self.sp_hover,
            &self.sp_tab_x, &self.sp_tab_w, &self.sp_tab_slide, &self.sp_tab_fade,
            &self.sp_press, &self.sp_art_scale, &self.sp_alert,
        ].into_iter().any(|spring| spring.value != spring.target || spring.velocity != 0.0)
            || (self.lyrics_open && (self.lyrics_motion.value != self.lyrics_motion.target
                || self.lyrics_motion.velocity != 0.0))
            || self.art_flip_progress < 1.0
            || self.accent_settling
            || (!self.expanded && self.secondary_carousel.transition(Instant::now()).is_some())
            || !self.shelf_arrivals.is_empty()
            || !self.shelf_departures.is_empty()
            || (self.expanded && !self.target_expanded && !self.pinned && !self.is_dragging)
            || self.alert_closing
    }

    pub fn sync_enabled_tabs(&mut self, keys: &[String]) {
        let mut parsed = Vec::with_capacity(Tab::ALL.len());
        for key in keys {
            if let Some(tab) = Tab::from_config_key(key.trim()) {
                if !parsed.contains(&tab) {
                    parsed.push(tab);
                }
            }
        }
        if parsed.is_empty() {
            parsed = Tab::ALL.to_vec();
        }
        self.enabled_tabs = parsed;
        self.ensure_valid_active_tab();
    }

    pub fn visible_tabs(&self) -> Vec<Tab> {
        let show_ai = self.ai_quota.has_panel_providers();
        let filtered: Vec<Tab> = self
            .enabled_tabs
            .iter()
            .copied()
            .filter(|t| show_ai || *t != Tab::AiQuota)
            .collect();
        if filtered.is_empty() {
            vec![Tab::Media]
        } else {
            filtered
        }
    }

    pub fn ensure_valid_active_tab(&mut self) {
        if self.is_dragging && self.active_tab == Tab::Shelf {
            return;
        }
        let visible = self.visible_tabs();
        if !visible.contains(&self.active_tab) {
            self.active_tab = visible[0];
        }
    }

    fn trigger_tab_transition(&mut self, from: Tab, to: Tab) {
        if from == to {
            return;
        }
        let tabs = self.visible_tabs();
        let pos = |tab: Tab| tabs.iter().position(|t| *t == tab).unwrap_or(0);
        let dir = if pos(to) > pos(from) { 18.0 } else { -18.0 };
        self.sp_tab_slide.value = dir;
        self.sp_tab_slide.velocity = 0.0;
        self.sp_tab_slide.target = 0.0;
        self.sp_tab_fade.value = 0.15;
        self.sp_tab_fade.velocity = 0.0;
        self.sp_tab_fade.target = 1.0;
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_millis(2200)));
    }

    pub fn show_timer_notice(&mut self, duration: Duration) {
        self.timer_notice_until = Some(Instant::now() + duration);
    }

    pub fn clear_timer_notice(&mut self) {
        self.timer_notice_until = None;
    }

    fn has_timer_notice(&self) -> bool {
        self.timer_notice_until.is_some_and(|until| Instant::now() < until)
    }

    pub fn show_alert(&mut self, banner: AlertBanner) {
        self.alert = Some(banner);
        self.alert_closing = false;
        self.alert_hover_paused = false;
        self.sp_alert.set_preset(EXPAND_PRESET);
        self.sp_alert.target = 1.0;
    }

    pub fn dismiss_alert(&mut self) {
        if self.alert.is_none() {
            return;
        }
        self.alert_closing = true;
        self.alert_hover_paused = false;
        self.sp_alert.set_preset(COLLAPSE_PRESET);
        self.sp_alert.target = 0.0;
    }

    pub fn set_alert_hover_paused(&mut self, paused: bool) {
        self.alert_hover_paused = paused;
    }

    pub fn is_alert_visible(&self) -> bool {
        !self.expanded && !self.target_expanded && self.alert.is_some()
    }

    pub fn is_pointer_over_alert(&self, x: f32, y: f32) -> bool {
        self.alert_rect.is_some_and(|r| r.contains(x, y))
    }

    pub fn active_alert_canvas_size(&self) -> Option<(i32, i32)> {
        if self.expanded || self.target_expanded {
            return None;
        }
        let alert = self.alert.as_ref()?;
        if self.alert_closing && self.sp_alert.value <= 0.01 {
            return None;
        }
        let width = if alert.actions.len() > 1 {
            ALERT_ACTION_W_LOGICAL
        } else {
            ALERT_W_LOGICAL
        };
        Some((width, ALERT_INFO_H_LOGICAL))
    }

    pub fn compact_hover_tab(&self, x: f32, y: f32) -> Option<Tab> {
        let activity = self
            .compact_secondary
            .filter(|(_, rect)| rect.contains(x, y))
            .map_or(self.compact, |(activity, _)| self.visible_secondary_activity(activity));
        (activity != CompactActivity::TimerFinished).then_some(activity.tab())
    }

    fn visible_secondary_activity(&self, incoming: CompactActivity) -> CompactActivity {
        self.secondary_carousel.transition(Instant::now())
            .filter(|(_, progress)| *progress < 0.5)
            .map_or(incoming, |(outgoing, _)| outgoing)
    }

    pub fn begin_expand(&mut self, tab: Option<Tab>) {
        let visible = self.visible_tabs();
        if let Some(t) = tab.map(|t| {
            if visible.contains(&t) || (self.is_dragging && t == Tab::Shelf) {
                t
            } else {
                visible[0]
            }
        }) {
            if self.target_expanded {
                let old = self.active_tab;
                self.active_tab = t;
                self.trigger_tab_transition(old, t);
            } else {
                self.active_tab = t;
            }
        }
        self.ensure_valid_active_tab();
        self.alert = None;
        self.alert_closing = false;
        self.alert_hover_paused = false;
        self.alert_rect = None;
        #[cfg(test)]
        {
            self.alert_title_rect = None;
            self.alert_badge_rect = None;
        }
        self.sp_alert.snap(0.0);
        self.target_expanded = true;
        self.expanded = true;
        self.sp_w.set_preset(EXPAND_PRESET);
        self.sp_h.set_preset(EXPAND_PRESET);
        self.sp_r.set_preset(MORPH_PRESET);
        self.sp_w.target = EXPANDED_W_LOGICAL as f32;
        self.sp_h.target = EXPANDED_H_LOGICAL as f32;
        self.sp_r.target = EXPANDED_R;
    }

    pub fn begin_collapse(&mut self, pill_width_logical: f32, pill_height_logical: f32) {
        if self.pinned || self.is_dragging {
            return;
        }
        self.target_expanded = false;
        self.sp_w.set_preset(COLLAPSE_PRESET);
        self.sp_h.set_preset(COLLAPSE_PRESET);
        self.sp_r.set_preset(MORPH_PRESET);
        self.sp_w.target = pill_width_logical;
        self.sp_h.target = pill_height_logical.max(COLLAPSED_H);
        self.sp_r.target = COLLAPSED_R;
    }

    pub fn set_hover(&mut self, hovered: bool) {
        self.sp_hover.target = if hovered { 1.0 } else { 0.0 };
    }

    pub fn sync_collapsed_size(&mut self, pill_width_logical: f32, pill_height_logical: f32) {
        if !self.target_expanded {
            let target_h = pill_height_logical.max(COLLAPSED_H);
            self.sp_w.target = pill_width_logical;
            self.sp_h.target = target_h;
            if self.sp_w.is_settled(0.5, 2.0) && !self.expanded {
                self.sp_w.snap(pill_width_logical);
            }
            if self.sp_h.is_settled(0.5, 2.0) && !self.expanded {
                self.sp_h.snap(target_h);
            }
        }
    }

    pub fn reset_anim_clock(&mut self) {
        self.last_tick = Instant::now();
    }

    pub fn set_media_flip_direction(&mut self, dir: f32) {
        self.pending_art_flip_dir = if dir < 0.0 { -1.0 } else { 1.0 };
    }

    /// Advances spring physics and returns `(needs_more_frames, collapse_just_completed)`.
    pub fn step(&mut self, media_playing: bool) -> (bool, bool) {
        let now = Instant::now();
        let elapsed = (now - self.last_tick).as_secs_f32();
        let dt = elapsed.clamp(0.001, 0.050);
        self.last_tick = now;

        let call_animating = self
            .connected_apps
            .discord
            .call
            .as_ref()
            .is_some_and(|c| c.active && !c.deafened && (!c.mic_muted || c.output_peak_pct > 0));
        if media_playing || call_animating {
            let phase_dt = elapsed.min(1.0);
            self.eq_phase = (self.eq_phase + phase_dt * 5.2) % std::f32::consts::TAU;
            if media_playing && self.lyrics_open {
                self.lyrics_phase = (self.lyrics_phase + phase_dt * 0.46) % std::f32::consts::TAU;
            }
        }

        if let Some((_, until)) = self.toast {
            if now >= until {
                self.toast = None;
            }
        }
        if !self.alert_closing && !self.alert_hover_paused {
            if let Some(until) = self.alert.as_ref().and_then(|a| a.expires_at) {
                if now >= until {
                    self.dismiss_alert();
                }
            }
        }
        if self.art_flip_progress < 1.0 {
            self.art_flip_progress = (self.art_flip_progress + dt / 0.42).min(1.0);
        }
        self.shelf_arrivals.retain(|arrival| arrival.progress(now) < 1.0);
        self.shelf_departures.retain(|departure| departure.progress(now) < 1.0);

        self.sp_w.step(dt);
        self.sp_h.step(dt);
        self.sp_r.step(dt);
        self.sp_hover.step(dt);
        self.sp_tab_x.step(dt);
        self.sp_tab_w.step(dt);
        self.sp_tab_slide.step(dt);
        self.sp_tab_fade.step(dt);
        self.sp_press.step(dt);
        self.sp_art_scale.step(dt);
        self.sp_alert.step(dt);
        self.lyrics_motion.step(dt);

        let settled_w = self.sp_w.settle_if_done(0.35, 1.8);
        let settled_h = self.sp_h.settle_if_done(0.35, 1.8);
        let settled_r = self.sp_r.settle_if_done(0.25, 1.5);
        let settled_hv = self.sp_hover.settle_if_done(0.01, 0.05);
        let settled_tx = self.sp_tab_x.settle_if_done(0.25, 1.5);
        let settled_tw = self.sp_tab_w.settle_if_done(0.25, 1.5);
        let settled_ts = self.sp_tab_slide.settle_if_done(0.2, 1.0);
        let settled_tf = self.sp_tab_fade.settle_if_done(0.01, 0.05);
        let settled_pr = self.sp_press.settle_if_done(0.01, 0.05);
        let settled_art = self.sp_art_scale.settle_if_done(0.005, 0.04);
        let settled_alert = self.sp_alert.settle_if_done(0.01, 0.04);
        self.lyrics_motion.settle_if_done(0.01, 0.05);

        let all_settled = settled_w
            && settled_h
            && settled_r
            && settled_hv
            && settled_tx
            && settled_tw
            && settled_ts
            && settled_tf
            && settled_pr
            && settled_art
            && settled_alert;

        let mut collapse_just_completed = false;
        if all_settled && !self.target_expanded && self.expanded && !self.pinned && !self.is_dragging
        {
            self.expanded = false;
            collapse_just_completed = true;
        }
        if self.alert_closing && settled_alert && self.sp_alert.value <= 0.02 {
            self.alert = None;
            self.alert_closing = false;
            self.alert_hover_paused = false;
            self.alert_rect = None;
            #[cfg(test)]
            {
                self.alert_title_rect = None;
                self.alert_badge_rect = None;
            }
            if !self.expanded && !self.target_expanded {
                collapse_just_completed = true;
            }
        }

        (self.has_motion(), collapse_just_completed)
    }

    pub fn update_hover_at(&mut self, lx: f32, ly: f32) -> bool {
        let old = self.hovered_key.clone();
        let hover_target = self.sp_hover.target;
        self.hovered_key = self
            .hit_rects
            .iter()
            .rev()
            .find(|hit| hit.rect.contains(lx, ly))
            .map(|hit| hit.key.clone());
        self.set_hover(!self.target_expanded && self.pill_rect.contains(lx, ly));
        old != self.hovered_key || hover_target != self.sp_hover.target
    }

    pub fn on_pointer_down(&mut self, lx: f32, ly: f32) {
        let hit = self
            .hit_rects
            .iter()
            .rev()
            .find(|hit| hit.rect.contains(lx, ly));
        self.pressed_key = hit.map(|hit| hit.key.clone());
        self.tile_drag = hit.and_then(|hit| {
            let HitAction::ShelfTile(file) = &hit.action else { return None };
            Some(FileTileDrag {
                file: file.clone(),
                origin: (lx, ly),
                cursor: (lx, ly),
                grab_offset: (
                    (lx - hit.rect.x).clamp(8.0, (hit.rect.w - 8.0).max(8.0)),
                    (ly - hit.rect.y).clamp(8.0, (hit.rect.h - 8.0).max(8.0)),
                ),
                card_size: (hit.rect.w.clamp(56.0, 96.0), hit.rect.h.clamp(60.0, 84.0)),
                started: false,
            })
        });
        if hit.is_some_and(|hr| matches!(hr.action, HitAction::MediaSeek)) {
            if let Some(bar) = self.media_seek_bar {
                self.media_scrub_active = true;
                self.media_scrub_ratio = Some(((lx - bar.x) / bar.w.max(1.0)).clamp(0.0, 1.0));
            }
        }
        if self.pressed_key.is_some() {
            self.last_pressed_key = self.pressed_key.clone();
            self.sp_press.snap(1.0);
        }
    }

    pub fn is_media_scrubbing(&self) -> bool {
        self.media_scrub_active
    }

    pub fn update_media_scrub(&mut self, lx: f32) -> bool {
        if !self.media_scrub_active {
            return false;
        }
        if let Some(bar) = self.media_seek_bar {
            self.media_scrub_ratio = Some(((lx - bar.x) / bar.w.max(1.0)).clamp(0.0, 1.0));
        }
        true
    }

    pub fn finish_media_scrub(&mut self, lx: f32, duration_secs: f64) -> Option<f64> {
        if !self.media_scrub_active {
            return None;
        }
        self.media_scrub_active = false;
        self.pressed_key = None;
        self.sp_press.snap(0.0);
        let ratio = self
            .media_seek_bar
            .map(|bar| ((lx - bar.x) / bar.w.max(1.0)).clamp(0.0, 1.0))
            .or(self.media_scrub_ratio);
        self.media_scrub_ratio = None;
        (duration_secs > 0.0)
            .then_some(ratio)
            .flatten()
            .map(|r| f64::from(r) * duration_secs)
    }

    pub fn cancel_media_scrub(&mut self) -> bool {
        if !self.media_scrub_active {
            return false;
        }
        self.media_scrub_active = false;
        self.media_scrub_ratio = None;
        self.pressed_key = None;
        self.sp_press.snap(0.0);
        true
    }

    pub fn has_tile_drag(&self) -> bool {
        self.tile_drag.is_some()
    }

    pub fn shelf_departure_pending(&self) -> bool {
        !self.shelf_departures.is_empty()
    }

    pub fn animate_shelf_additions(&mut self, items: &[ShelfItem]) {
        let now = Instant::now();
        for (index, item) in items.iter().take(FILE_GRID_COLUMNS * 2).enumerate() {
            self.shelf_departures.retain(|departure| departure.item.id != item.id);
            self.shelf_arrivals.retain(|arrival| arrival.id != item.id);
            self.shelf_arrivals.push(ShelfArrival {
                id: item.id.clone(),
                start: now + Duration::from_millis(index.min(5) as u64 * 24),
            });
        }
        self.shelf_scroll = 0.0;
    }

    pub fn animate_shelf_removal(&mut self, index: usize, item: ShelfItem) {
        if self.shelf_outbound.as_deref() != Some(item.id.as_str()) {
            self.queue_shelf_departure(index, item, None);
        }
    }

    pub fn begin_shelf_outbound(&mut self, index: usize, item: ShelfItem, x: f32, y: f32) {
        self.shelf_outbound = Some(item.id.clone());
        self.queue_shelf_departure(index, item, Some((x, y)));
    }

    pub fn finish_shelf_outbound(&mut self, restore: bool) {
        if let Some(id) = self.shelf_outbound.take() {
            if restore {
                self.shelf_departures.retain(|departure| departure.item.id != id);
                self.shelf_arrivals.push(ShelfArrival { id, start: Instant::now() });
            }
        }
    }

    fn queue_shelf_departure(&mut self, index: usize, item: ShelfItem, pointer: Option<(f32, f32)>) {
        self.shelf_arrivals.retain(|arrival| arrival.id != item.id);
        let Some((card, _)) = self.shelf_view.and_then(|view| file_grid_tile(view, index, self.shelf_scroll)) else {
            return;
        };
        let offset = pointer.map_or((0.0, 13.0), |(x, y)| {
            ((x - card.x - card.w * 0.5).clamp(-24.0, 24.0), (y - card.y - card.h * 0.5).clamp(-20.0, 20.0))
        });
        self.shelf_departures.push(ShelfDeparture { item, card, offset, start: Instant::now() });
    }

    pub fn update_tile_drag(&mut self, x: f32, y: f32) -> FileDragUpdate {
        let Some(drag) = &mut self.tile_drag else { return FileDragUpdate::None };
        if !drag.started && (x - drag.origin.0).abs().max((y - drag.origin.1).abs()) < 6.0 {
            return FileDragUpdate::None;
        }
        drag.started = true;
        drag.cursor = (x, y);
        self.pressed_key = None;
        self.sp_press.snap(0.0);
        if self.panel_reveal.is_some_and(|panel| !panel.contains(x, y)) {
            let file = self.tile_drag.take().unwrap().file;
            self.tile_trash_hot = false;
            return FileDragUpdate::Outside(file);
        }
        self.tile_trash_hot = self.tile_trash.is_some_and(|trash| trash.contains(x, y));
        FileDragUpdate::Redraw
    }

    pub fn finish_tile_drag(&mut self, x: f32, y: f32) -> Option<FileTile> {
        self.tile_trash_hot = false;
        let drag = self.tile_drag.take()?;
        (drag.started && self.tile_trash.is_some_and(|trash| trash.contains(x, y))).then_some(drag.file)
    }

    pub fn cancel_tile_drag(&mut self) -> bool {
        if self.tile_drag.take().is_none() { return false; }
        self.tile_trash_hot = false;
        self.pressed_key = None;
        self.sp_press.snap(0.0);
        true
    }

    pub fn on_pointer_up(&mut self, lx: f32, ly: f32, timer: &TimerState) -> Vec<UiCommand> {
        let mut cmds = Vec::new();
        let pressed = self.pressed_key.take();
        if pressed.is_some() {
            self.last_pressed_key = pressed.clone();
            self.sp_press.value = 1.0;
            self.sp_press.target = 0.0;
        }
        let Some(hit) = self
            .hit_rects
            .iter()
            .rev()
            .find(|hr| hr.rect.contains(lx, ly))
            .cloned()
        else {
            return cmds;
        };

        if pressed.as_deref() != Some(hit.key.as_str()) {
            return cmds;
        }

        match hit.action {
            HitAction::OpenPill(tab) => cmds.push(UiCommand::OpenPill(tab)),
            HitAction::SelectTab(tab) => {
                let old = self.active_tab;
                self.active_tab = tab;
                self.trigger_tab_transition(old, tab);
            }
            HitAction::TogglePin => cmds.push(UiCommand::SetPinned(!self.pinned)),
            HitAction::OpenSettings => cmds.push(UiCommand::OpenSettings),
            HitAction::ToggleLyrics => {
                self.sp_tab_fade.value = 0.25;
                self.sp_tab_fade.target = 1.0;
                cmds.push(UiCommand::ToggleLyrics);
            }
            HitAction::RetryLyrics => cmds.push(UiCommand::RetryLyrics),
            HitAction::OpenLyricsLink(url) => cmds.push(UiCommand::OpenLyricsLink(url)),
            HitAction::MediaPrev => {
                self.set_media_flip_direction(-1.0);
                cmds.push(UiCommand::MediaPrev);
            }
            HitAction::MediaToggle => cmds.push(UiCommand::MediaToggle),
            HitAction::MediaNext => {
                self.set_media_flip_direction(1.0);
                cmds.push(UiCommand::MediaNext);
            }
            HitAction::MediaSeek => {}
            HitAction::ShelfAdd => cmds.push(UiCommand::ShelfAddDialog),
            HitAction::ShelfCopyAll => cmds.push(UiCommand::ShelfCopyAll),
            HitAction::ShelfClear => cmds.push(UiCommand::ShelfClear),
            HitAction::ShelfPaste => cmds.push(UiCommand::ShelfPaste),
            HitAction::ShelfScreenshot => cmds.push(UiCommand::ShelfScreenshot),
            HitAction::ShelfCopyItem(idx) => cmds.push(UiCommand::ShelfCopyItem(idx)),
            HitAction::ShelfTile(file) => cmds.push(UiCommand::ShelfOpenItem(file.path)),
            HitAction::ShelfRevealItem(idx) => cmds.push(UiCommand::ShelfRevealItem(idx)),
            HitAction::ShelfRemoveItem(idx) => cmds.push(UiCommand::ShelfRemoveItem(idx)),
            HitAction::TimerPreset(mins, mode) => {
                cmds.push(UiCommand::TimerPreset(mins, mode.to_string()));
            }
            HitAction::TimerDelta(delta) => {
                let current_mins = ((timer.total_secs as i32) / 60).max(1);
                let next_mins = (current_mins + delta).clamp(1, 240) as u32;
                cmds.push(UiCommand::TimerPreset(next_mins, format!("{next_mins}m Focus")));
            }
            HitAction::TimerToggle => cmds.push(UiCommand::TimerToggle),
            HitAction::TimerReset => cmds.push(UiCommand::TimerReset),
            HitAction::TimerMode(stopwatch) => cmds.push(UiCommand::TimerMode(stopwatch)),
            HitAction::StopwatchToggle => cmds.push(UiCommand::StopwatchToggle),
            HitAction::StopwatchReset => cmds.push(UiCommand::StopwatchReset),
            HitAction::StopwatchLap => cmds.push(UiCommand::StopwatchLap),
            HitAction::AppLaunch(idx) => cmds.push(UiCommand::AppLaunch(idx)),
            HitAction::AppRemove(idx) => cmds.push(UiCommand::AppRemove(idx)),
            HitAction::AppAddFile => cmds.push(UiCommand::AppBrowse(false)),
            HitAction::AppAddFolder => cmds.push(UiCommand::AppBrowse(true)),
            HitAction::OpenWindowsActivity(activity) => cmds.push(UiCommand::OpenWindowsActivity(activity)),
            HitAction::FocusAppWindow(hwnd) => cmds.push(UiCommand::FocusAppWindow(hwnd)),
            HitAction::OpenDownloads => cmds.push(UiCommand::OpenDownloads),
            HitAction::DiscordToggleMute => cmds.push(UiCommand::DiscordToggleMute),
            HitAction::DiscordToggleDeafen => cmds.push(UiCommand::DiscordToggleDeafen),
            HitAction::OpenDiscord => cmds.push(UiCommand::OpenDiscord),
            HitAction::OpenAiProvider(provider) => cmds.push(UiCommand::OpenAiProvider(provider)),
            HitAction::RefreshAiQuota => cmds.push(UiCommand::RefreshAiQuota),
            HitAction::AlertAction(cmd) => cmds.push(UiCommand::AlertAction(cmd)),
        }
        cmds
    }

    pub fn reset_lyrics_scroll(&mut self) {
        self.lyrics_scroll = 0;
        self.lyrics_motion.snap(-1.0);
    }

    pub fn on_wheel(
        &mut self,
        delta: f32,
        shelf_len: usize,
        apps_len: usize,
        static_lines: usize,
    ) {
        if !self.expanded {
            if self.lyrics_open
                && self.compact == CompactActivity::PlayMedia
                && static_lines > 1
                && delta != 0.0
            {
                let lines = ((delta.abs() / 120.0) as usize).max(1);
                self.lyrics_scroll = if delta > 0.0 {
                    self.lyrics_scroll.saturating_sub(lines)
                } else {
                    (self.lyrics_scroll + lines).min(static_lines - 1)
                };
            }
            return;
        }
        if self.expanded
            && self.tab_bar_max_scroll > 0.0
            && delta != 0.0
            && self
                .hovered_key
                .as_deref()
                .is_some_and(|key| key.starts_with("tab_"))
        {
            self.tab_bar_scroll =
                (self.tab_bar_scroll - delta * 0.25).clamp(0.0, self.tab_bar_max_scroll);
            return;
        }
        let step = -delta * 0.25;
        match self.active_tab {
            Tab::Media if self.lyrics_open && static_lines > 1 && delta != 0.0 => {
                let lines = ((delta.abs() / 120.0) as usize).max(1);
                self.lyrics_scroll = if delta > 0.0 {
                    self.lyrics_scroll.saturating_sub(lines)
                } else {
                    (self.lyrics_scroll + lines).min(static_lines - 1)
                };
            }
            Tab::Shelf => {
                let height = self.shelf_view.map_or(0.0, |view| view.h);
                let max_scroll = file_grid_max_scroll(shelf_len, height);
                self.shelf_scroll = (self.shelf_scroll + step).clamp(0.0, max_scroll);
            }
            Tab::AiQuota => {
                let count = self.ai_quota.panel_providers().len();
                if count > 3 {
                    let card_h = 46.0;
                    let gap = 6.0;
                    let total_h = count as f32 * card_h + (count - 1) as f32 * gap;
                    let max_scroll = (total_h - self.ai_view_height).max(0.0);
                    self.ai_scroll = (self.ai_scroll + step).clamp(0.0, max_scroll);
                } else {
                    self.ai_scroll = 0.0;
                }
            }
            Tab::Apps => {
                let total_tiles = apps_len + self.apps_tile_count;
                let rows = total_tiles.div_ceil(4);
                let max_scroll = (rows as f32 * 63.0 - self.apps_view_height).max(0.0);
                self.apps_scroll = (self.apps_scroll + step).clamp(0.0, max_scroll);
            }
            _ => {}
        }
    }

    // ==================== RENDER FRAME ====================

    fn surface_geometry(&self, bounds: &DockWindowBounds, dpi: f64) -> DockSurface {
        let scale = dpi.max(0.5) as f32;
        let win_w = bounds.width as f32 / scale;
        let win_h = bounds.height as f32 / scale;
        let cx = bounds.pill_center_in_window_x as f32;
        let cy = bounds.pill_center_in_window_y as f32;
        let pill_w = bounds.pill_width_logical as f32;
        let pill_h = (bounds.pill_height_logical as f32).max(COLLAPSED_H);
        let direction = bounds.direction;
        let is_floating = direction.is_floating();
        let is_vertical = direction.is_vertical_taskbar();

        let panel_w = EXPANDED_W_LOGICAL as f32;
        let panel_h = EXPANDED_H_LOGICAL as f32;
        let radius = self.sp_r.value.clamp(COLLAPSED_R, EXPANDED_R);
        let taskbar_size = bounds.taskbar_height_logical as f32;

        if is_vertical {
            let width = self.sp_w.value.clamp(pill_w.min(panel_w), panel_w + 8.0);
            let height = self
                .sp_h
                .value
                .clamp(pill_h.min(panel_h), panel_h.max(pill_h) + 8.0);
            let progress = ((width - pill_w) / (panel_w - pill_w).max(1.0)).clamp(0.0, 1.0);
            let blend = ((progress - 0.08) / 0.58).clamp(0.0, 1.0);
            let attachment = blend * blend * (3.0 - 2.0 * blend);
            let margin_y = PANEL_SHOULDER_LOGICAL + 2.0;
            let panel_y = (cy - panel_h * 0.5)
                .clamp(margin_y, (win_h - panel_h - margin_y).max(margin_y));
            let center_y = cy + (panel_y + panel_h * 0.5 - cy) * progress;

            return match direction {
                PanelDirection::RightFromLeft => {
                    let pill_right = taskbar_size - bounds.bottom_inset_logical as f32;
                    let pill = Rect::new(
                        (pill_right - pill_w).max(2.0),
                        cy - pill_h * 0.5,
                        pill_w,
                        pill_h,
                    );
                    let seam = pill_right + (taskbar_size - pill_right) * attachment;
                    let tail = seam.min(TASKBAR_BLEND_DEPTH) * attachment;
                    let reveal = Rect::new(seam - tail, center_y - height * 0.5, width + tail, height);
                    DockSurface {
                        pill,
                        reveal,
                        panel_x: seam,
                        panel_y,
                        seam,
                        progress,
                        attachment,
                        radius,
                        direction,
                        is_floating: false,
                    }
                }
                PanelDirection::LeftFromRight => {
                    let pill_left = win_w - taskbar_size + bounds.bottom_inset_logical as f32;
                    let pill = Rect::new(pill_left, cy - pill_h * 0.5, pill_w, pill_h);
                    let taskbar_left = (win_w - taskbar_size).max(0.0);
                    let seam = pill_left + (taskbar_left - pill_left) * attachment;
                    let tail = (win_w - seam).min(TASKBAR_BLEND_DEPTH) * attachment;
                    let reveal = Rect::new(seam - width, center_y - height * 0.5, width + tail, height);
                    DockSurface {
                        pill,
                        reveal,
                        panel_x: seam - panel_w,
                        panel_y,
                        seam,
                        progress,
                        attachment,
                        radius,
                        direction,
                        is_floating: false,
                    }
                }
                _ => unreachable!(),
            };
        }

        let height = self.sp_h.value.clamp(COLLAPSED_H, panel_h + 8.0);
        let progress = ((height - COLLAPSED_H) / (panel_h - COLLAPSED_H)).clamp(0.0, 1.0);
        let blend = ((progress - 0.08) / 0.58).clamp(0.0, 1.0);
        let attachment = if is_floating {
            0.0
        } else {
            blend * blend * (3.0 - 2.0 * blend)
        };

        let margin_x = PANEL_SHOULDER_LOGICAL + 2.0;
        let panel_x = if is_floating || win_w < panel_w + margin_x * 2.0 {
            (cx - panel_w * 0.5).clamp(2.0, (win_w - panel_w - 2.0).max(2.0))
        } else {
            (cx - panel_w * 0.5).clamp(margin_x, (win_w - panel_w - margin_x).max(margin_x))
        };
        let center = cx + (panel_x + panel_w * 0.5 - cx) * progress;
        let width = self.sp_w.value.max(pill_w.min(panel_w));

        match direction {
            PanelDirection::DownFromTop => {
                let pill_top = bounds.bottom_inset_logical as f32;
                let pill = Rect::new(cx - pill_w * 0.5, pill_top, pill_w, COLLAPSED_H);
                let seam = pill_top + (taskbar_size - pill_top) * attachment;
                let tail = seam.min(TASKBAR_BLEND_DEPTH) * attachment;
                let reveal = Rect::new(center - width * 0.5, seam - tail, width, height + tail);
                DockSurface {
                    pill,
                    reveal,
                    panel_x,
                    panel_y: seam,
                    seam,
                    progress,
                    attachment,
                    radius,
                    direction,
                    is_floating: false,
                }
            }
            PanelDirection::FloatingDown => {
                let pill_top = bounds.bottom_inset_logical as f32;
                let pill = Rect::new(cx - pill_w * 0.5, pill_top, pill_w, COLLAPSED_H);
                let reveal = Rect::new(center - width * 0.5, pill_top, width, height);
                DockSurface {
                    pill,
                    reveal,
                    panel_x,
                    panel_y: pill_top,
                    seam: pill_top,
                    progress,
                    attachment: 0.0,
                    radius,
                    direction,
                    is_floating: true,
                }
            }
            PanelDirection::FloatingUp => {
                let pill_bottom = win_h - bounds.bottom_inset_logical as f32;
                let pill = Rect::new(cx - pill_w * 0.5, pill_bottom - COLLAPSED_H, pill_w, COLLAPSED_H);
                let reveal = Rect::new(center - width * 0.5, pill_bottom - height, width, height);
                DockSurface {
                    pill,
                    reveal,
                    panel_x,
                    panel_y: pill_bottom - panel_h,
                    seam: pill_bottom,
                    progress,
                    attachment: 0.0,
                    radius,
                    direction,
                    is_floating: true,
                }
            }
            PanelDirection::UpFromBottom => {
                let pill_bottom = win_h - bounds.bottom_inset_logical as f32;
                let pill = Rect::new(cx - pill_w * 0.5, pill_bottom - COLLAPSED_H, pill_w, COLLAPSED_H);
                let taskbar_top = (win_h - taskbar_size).max(0.0);
                let seam = pill_bottom + (taskbar_top - pill_bottom) * attachment;
                let tail = (win_h - seam).min(TASKBAR_BLEND_DEPTH) * attachment;
                let reveal = Rect::new(center - width * 0.5, seam - height, width, height + tail);
                DockSurface {
                    pill,
                    reveal,
                    panel_x,
                    panel_y: seam - panel_h,
                    seam,
                    progress,
                    attachment,
                    radius,
                    direction,
                    is_floating: false,
                }
            }
            PanelDirection::RightFromLeft | PanelDirection::LeftFromRight => unreachable!(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        r: &mut D2dRenderer,
        bounds: &DockWindowBounds,
        cfg: &AppConfig,
        media: &MediaState,
        lyrics_result: Option<&lyrics::Result>,
        stats: &SystemStats,
        timer: &TimerState,
        gap: &TaskbarGap,
        appearance: DockAppearance,
    ) {
        self.hit_rects.clear();
        self.panel_reveal = None;
        self.tile_trash = None;
        self.shelf_view = None;
        self.alert_rect = None;
        #[cfg(test)]
        {
            self.alert_title_rect = None;
            self.alert_badge_rect = None;
        }
        self.media_seek_bar = None;
        if !media.active || media.duration_secs <= 0.0 {
            self.media_scrub_active = false;
            self.media_scrub_ratio = None;
        }
        self.sync_enabled_tabs(&cfg.enabled_tabs);

        let (album_bmp, album_accent) =
            r.update_album_art(media.thumbnail_id, media.thumbnail_bytes.as_deref());
        let prev_album_bmp = r.prev_album_art();
        let active_album_accent = album_accent.filter(|_| media.active);
        let track_sig = if media.active {
            format!("{}|{}", media.title, media.artist)
        } else {
            String::new()
        };
        if track_sig != self.last_track_sig {
            if !track_sig.is_empty() {
                if !self.last_track_sig.is_empty() {
                    self.art_flip_progress = 0.0;
                    self.art_flip_dir = self.pending_art_flip_dir;
                    self.pending_art_flip_dir = 1.0;
                    self.art_flip_start_thumb_id = self.last_thumb_id;
                    self.sp_art_scale.value = 0.94;
                } else {
                    self.sp_art_scale.value = 0.86;
                }
                self.sp_art_scale.velocity = 0.0;
                self.sp_art_scale.target = 1.0;
            }
            self.last_track_sig = track_sig;
        } else if media.active
            && media.thumbnail_id != self.last_thumb_id
            && self.last_thumb_id != 0
            && self.art_flip_progress >= 1.0
        {
            self.art_flip_progress = 0.0;
            self.art_flip_dir = self.pending_art_flip_dir;
            self.pending_art_flip_dir = 1.0;
            self.art_flip_start_thumb_id = self.last_thumb_id;
        }
        self.last_thumb_id = media.thumbnail_id;
        self.accent_settling = false;
        self.smooth_accent = match active_album_accent {
            Some(target) => Some(self.smooth_accent.map_or(target, |cur| {
                let delta = (cur.0 - target.0).abs().max((cur.1 - target.1).abs()).max((cur.2 - target.2).abs());
                if delta < 1.0 / 1024.0 {
                    return target;
                }
                self.accent_settling = true;
                (
                    cur.0 + (target.0 - cur.0) * 0.14,
                    cur.1 + (target.1 - cur.1) * 0.14,
                    cur.2 + (target.2 - cur.2) * 0.14,
                )
            })),
            None => None,
        };

        // Keep the dock and expanded panel surface synchronized with the live Windows 11 Taskbar;
        // adapt accent controls/icons across all tabs from active cover art when available.
        let pal = ThemePalette::resolve_with_surface(
            &cfg.theme_mode,
            appearance.system_light,
            appearance.accent,
            self.smooth_accent,
            appearance.taskbar_surface,
        );
        let lyrics_mode = self.lyrics_open && media.active;
        let data = lyrics_result.and_then(|res| res.as_ref().ok()).map(|arc| &**arc);
        if self.lyrics_open {
            let tint = self.smooth_accent.map_or(pal.accent, |(r, g, b)| rgba_f(r, g, b, 1.0));
            self.lyrics_tint = Some(self.lyrics_tint.map_or(tint, |current| {
                let delta = (current.r - tint.r).abs().max((current.g - tint.g).abs())
                    .max((current.b - tint.b).abs());
                if delta < 1.0 / 1024.0 { tint } else { lerp_color(current, tint, 0.10) }
            }));
            if let Some(data) = data {
                let index = active_lyric_index(data, media.position_secs, self.lyrics_scroll) as f32;
                if self.lyrics_motion.target < 0.0 || (index - self.lyrics_motion.value).abs() > 3.0
                {
                    self.lyrics_motion.snap(index);
                } else {
                    self.lyrics_motion.target = index;
                }
            }
        } else {
            self.lyrics_tint = None;
        }

        let DockSurface {
            pill,
            reveal,
            panel_x,
            panel_y,
            seam,
            progress,
            attachment,
            radius,
            direction,
            is_floating,
        } = self.surface_geometry(bounds, gap.dpi_scale);
        let Rect {
            x: pill_x,
            y: pill_y,
            w: pill_w,
            ..
        } = pill;

        let timer_activity = if timer.finished && self.has_timer_notice() {
            Some(CompactActivity::TimerFinished)
        } else {
            timer.is_in_progress().then_some(CompactActivity::Countdown)
        };
        let stopwatch_active =
            timer.stopwatch_running || (timer.stopwatch_mode && timer.stopwatch_secs > 0);
        let net_busy =
            stats.net_down_bps >= 4 * 1024 * 1024 || stats.net_up_bps >= 4 * 1024 * 1024;
        let base_activities = smart_activities(
            media.is_playing || lyrics_mode,
            media.active,
            timer_activity,
            stopwatch_active,
            !cfg.shelf_items.is_empty(),
            self.is_dragging,
            net_busy,
        );
        let mut activities = [None; MAX_COMPACT_ACTIVITIES];
        activities[..base_activities.len()].copy_from_slice(&base_activities);
        add_windows_activities(&mut activities, self.windows_activities, self.is_dragging);
        if cfg.app_integrations {
            add_app_integrations(&mut activities, &self.connected_apps, &self.ai_quota, self.is_dragging);
        }
        let mut live = activities.into_iter().flatten();
        let mut idle_default = default_idle_activity(cfg, media.active);
        if idle_default == CompactActivity::AiQuota && !self.ai_quota.has_panel_providers() {
            idle_default = CompactActivity::System;
        }
        self.compact = if cfg.idle_mode == "smart"
            || lyrics_mode
            || timer_activity == Some(CompactActivity::TimerFinished)
            || self.is_dragging
        {
            live.next().unwrap_or(idle_default)
        } else {
            idle_default
        };

        let is_vertical = direction.is_vertical_taskbar();
        let seam_edge = match direction {
            PanelDirection::UpFromBottom | PanelDirection::FloatingUp => PanelSeamEdge::Bottom,
            PanelDirection::DownFromTop | PanelDirection::FloatingDown => PanelSeamEdge::Top,
            PanelDirection::RightFromLeft => PanelSeamEdge::Left,
            PanelDirection::LeftFromRight => PanelSeamEdge::Right,
        };
        let has_compact_lyrics = !is_vertical
            && self.compact == CompactActivity::PlayMedia
            && lyrics_mode
            && data.is_some();
        let scale = gap.dpi_scale.max(0.5) as f32;
        let win_w = bounds.width as f32 / scale;
        let win_h = bounds.height as f32 / scale;
        let tb_h = bounds.taskbar_height_logical as f32;
        let tb_strip_y = match direction {
            PanelDirection::DownFromTop | PanelDirection::FloatingDown => 0.0,
            PanelDirection::UpFromBottom | PanelDirection::FloatingUp => (win_h - tb_h).max(0.0),
            PanelDirection::RightFromLeft | PanelDirection::LeftFromRight => pill_y,
        };
        self.pill_rect = if has_compact_lyrics {
            let lh = (tb_h - 2.0).clamp(COLLAPSED_H, 46.0);
            Rect::new(pill_x, tb_strip_y + (tb_h - lh) * 0.5, pill_w, lh)
        } else {
            pill
        };

        let now = Instant::now();
        let is_nothing_idle = self.compact == CompactActivity::Nothing
            && !lyrics_mode
            && !self.is_dragging;

        let mut extra_live: Vec<CompactActivity> =
            live.filter(|next| *next != self.compact).collect();
        let has_discord = self.connected_apps.discord.call.is_some() && extra_live.contains(&CompactActivity::LiveCall);
        if is_nothing_idle
            || is_vertical
            || (cfg.idle_mode != "smart" && !self.is_dragging
                && !(self.compact == CompactActivity::PlayMedia && has_discord))
            || pill_w < 112.0
        {
            extra_live.clear();
        }
        let carousel_paused = self.expanded || self.sp_hover.target > 0.01 || self.pressed_key.is_some();
        self.compact_secondary = self.secondary_carousel.select(&extra_live, now, carousel_paused)
            .map(|activity| {
                let width = if pill_w < 155.0 {
                    28.0
                } else if has_discord {
                    (pill_w * 0.35).clamp(64.0, 105.0)
                } else {
                    64.0
                };
                (
                    activity,
                    Rect::new(
                        pill_x + pill_w - width - 5.0,
                        self.pill_rect.y + (self.pill_rect.h - 24.0) * 0.5,
                        width,
                        24.0,
                    ),
                )
            });

        let panel_w = EXPANDED_W_LOGICAL as f32;
        let panel_h = EXPANDED_H_LOGICAL as f32;
        let controls_in_taskbar = !is_floating && !is_vertical && pill.w >= TASKBAR_ROW_MIN_WIDTH;
        let dock_palette = ThemePalette::resolve_with_surface(
            "auto",
            appearance.system_light,
            appearance.accent,
            self.smooth_accent,
            appearance.taskbar_surface,
        );
        let pill_palette = if is_floating { &pal } else { &dock_palette };
        let hover = self.sp_hover.value.clamp(0.0, 1.0);
        let pill_rest = if is_floating {
            with_alpha(pal.panel_stops[2], 0.94)
        } else {
            dock_palette.pill_rest_fill
        };
        let pill_fill = if is_nothing_idle && !is_floating {
            lerp_color(dock_palette.pill_rest_fill, pill_palette.pill_hover_fill, hover * 0.65)
        } else {
            lerp_color(
                pill_rest,
                pill_palette.pill_hover_fill,
                hover,
            )
        };

        let breath_w = if progress <= 0.01 && (!is_nothing_idle || hover > 0.02) && !is_vertical {
            hover * 6.0
        } else {
            0.0
        };
        let breath_h = if progress <= 0.01 && (!is_nothing_idle || hover > 0.02) {
            if is_vertical {
                hover * 4.0
            } else {
                hover * 1.5
            }
        } else {
            0.0
        };
        let vis_x = (self.pill_rect.x - breath_w * 0.5).max(1.0);
        let vis_w = (self.pill_rect.w + breath_w).min((win_w - vis_x - 1.0).max(self.pill_rect.w));
        let (vis_y, vis_h) = if is_vertical {
            let y = (self.pill_rect.y - breath_h * 0.5).max(1.0);
            let h = (self.pill_rect.h + breath_h).min((win_h - y - 1.0).max(self.pill_rect.h));
            (y, h)
        } else {
            let h = (self.pill_rect.h + breath_h).min(tb_h);
            let y = self.pill_rect.y + (self.pill_rect.h - h) * 0.5;
            (y, h)
        };
        let draw_pill = Rect::new(vis_x, vis_y, vis_w, vis_h);

        if appearance.thin_line_mode
            && progress <= 0.01
            && self.alert.is_none()
        {
            self.render_fullscreen_thin_line(r, draw_pill, win_w, win_h, direction, is_floating, &pal, media, timer);
            return;
        }

        let alert_active = !self.expanded && !self.target_expanded && self.sp_alert.value > 0.01;
        let alert_size = if alert_active {
            self.active_alert_canvas_size()
        } else {
            None
        };
        let mut alert_overlay: Option<(Rect, f32, AlertBanner, Rect)> = None;
        if progress <= 0.01 {
            if let (Some((alert_w, alert_h)), Some(alert)) = (alert_size, self.alert.clone()) {
                let alert_p = self.sp_alert.value.clamp(0.0, 1.0);
                let cx = bounds.pill_center_in_window_x as f32;
                let cy = bounds.pill_center_in_window_y as f32;
                let aw = alert_w as f32;
                let ah = alert_h as f32;
                let margin = PANEL_SHOULDER_LOGICAL + 2.0;
                let alert_x = if is_floating || win_w < aw + margin * 2.0 {
                    (cx - aw * 0.5).clamp(2.0, (win_w - aw - 2.0).max(2.0))
                } else {
                    (cx - aw * 0.5).clamp(margin, (win_w - aw - margin).max(margin))
                };
                let alert_y = (cy - ah * 0.5).clamp(margin, (win_h - ah - margin).max(margin));
                let center = cx + (alert_x + aw * 0.5 - cx) * alert_p;
                let center_y = cy + (alert_y + ah * 0.5 - cy) * alert_p;
                let cur_w = pill.w + (aw - pill.w) * alert_p;
                let cur_h = if is_vertical {
                    pill.h + (ah - pill.h) * alert_p
                } else {
                    COLLAPSED_H + (ah - COLLAPSED_H) * alert_p
                };
                let alert_radius = COLLAPSED_R + (14.0 - COLLAPSED_R) * alert_p;
                let blend = ((alert_p - 0.06) / 0.54).clamp(0.0, 1.0);
                let alert_attach = if is_floating {
                    0.0
                } else {
                    blend * blend * (3.0 - 2.0 * blend)
                };

                let (alert_reveal, alert_seam, alert_card_rect, card_rect, span_0, span_1, alert_seam_edge) = match direction {
                    PanelDirection::UpFromBottom => {
                        let pill_bottom = win_h - bounds.bottom_inset_logical as f32;
                        let alert_seam = pill_bottom + (tb_strip_y - pill_bottom) * alert_attach;
                        let tail = (win_h - alert_seam).min(TASKBAR_BLEND_DEPTH) * alert_attach;
                        let reveal_rect = Rect::new(center - cur_w * 0.5, alert_seam - cur_h, cur_w, cur_h + tail);
                        let anchor_top = alert_seam.min(self.pill_rect.y);
                        let anchor_bottom = (self.pill_rect.y + self.pill_rect.h).max(alert_seam);
                        r.fill_rounded_rect(
                            self.pill_rect.x,
                            anchor_top,
                            self.pill_rect.w,
                            (anchor_bottom - anchor_top).max(1.0),
                            0.0,
                            dock_palette.pill_rest_fill,
                        );
                        let clip_h = (alert_seam - reveal_rect.y).max(0.0);
                        let card_clip = Rect::new(reveal_rect.x, reveal_rect.y, reveal_rect.w, clip_h);
                        let card_full = Rect::new(alert_x, alert_seam - ah, aw, ah);
                        (
                            reveal_rect,
                            alert_seam,
                            card_clip,
                            card_full,
                            alert_x - PANEL_SHOULDER_LOGICAL,
                            alert_x + aw + PANEL_SHOULDER_LOGICAL,
                            PanelSeamEdge::Bottom,
                        )
                    }
                    PanelDirection::DownFromTop => {
                        let pill_top = bounds.bottom_inset_logical as f32;
                        let alert_seam = pill_top + (tb_h - pill_top) * alert_attach;
                        let tail = alert_seam.min(TASKBAR_BLEND_DEPTH) * alert_attach;
                        let reveal_rect = Rect::new(center - cur_w * 0.5, alert_seam - tail, cur_w, cur_h + tail);
                        let anchor_top = alert_seam.min(self.pill_rect.y);
                        let anchor_bottom = (self.pill_rect.y + self.pill_rect.h).max(alert_seam);
                        r.fill_rounded_rect(
                            self.pill_rect.x,
                            anchor_top,
                            self.pill_rect.w,
                            (anchor_bottom - anchor_top).max(1.0),
                            0.0,
                            dock_palette.pill_rest_fill,
                        );
                        let clip_h = (reveal_rect.y + reveal_rect.h - alert_seam).max(0.0);
                        let card_clip = Rect::new(reveal_rect.x, alert_seam, reveal_rect.w, clip_h);
                        let card_full = Rect::new(alert_x, alert_seam, aw, ah);
                        (
                            reveal_rect,
                            alert_seam,
                            card_clip,
                            card_full,
                            alert_x - PANEL_SHOULDER_LOGICAL,
                            alert_x + aw + PANEL_SHOULDER_LOGICAL,
                            PanelSeamEdge::Top,
                        )
                    }
                    PanelDirection::RightFromLeft => {
                        let pill_right = tb_h - bounds.bottom_inset_logical as f32;
                        let alert_seam = pill_right + (tb_h - pill_right) * alert_attach;
                        let tail = alert_seam.min(TASKBAR_BLEND_DEPTH) * alert_attach;
                        let reveal_rect = Rect::new(alert_seam - tail, center_y - cur_h * 0.5, cur_w + tail, cur_h);
                        let anchor_left = alert_seam.min(self.pill_rect.x);
                        let anchor_right = (self.pill_rect.x + self.pill_rect.w).max(alert_seam);
                        r.fill_rounded_rect(
                            anchor_left,
                            self.pill_rect.y,
                            (anchor_right - anchor_left).max(1.0),
                            self.pill_rect.h,
                            0.0,
                            dock_palette.pill_rest_fill,
                        );
                        let clip_w = (reveal_rect.x + reveal_rect.w - alert_seam).max(0.0);
                        let card_clip = Rect::new(alert_seam, reveal_rect.y, clip_w, reveal_rect.h);
                        let card_full = Rect::new(alert_seam, alert_y, aw, ah);
                        (
                            reveal_rect,
                            alert_seam,
                            card_clip,
                            card_full,
                            alert_y - PANEL_SHOULDER_LOGICAL,
                            alert_y + ah + PANEL_SHOULDER_LOGICAL,
                            PanelSeamEdge::Left,
                        )
                    }
                    PanelDirection::LeftFromRight => {
                        let pill_left = win_w - tb_h + bounds.bottom_inset_logical as f32;
                        let taskbar_left = (win_w - tb_h).max(0.0);
                        let alert_seam = pill_left + (taskbar_left - pill_left) * alert_attach;
                        let tail = (win_w - alert_seam).min(TASKBAR_BLEND_DEPTH) * alert_attach;
                        let reveal_rect = Rect::new(alert_seam - cur_w, center_y - cur_h * 0.5, cur_w + tail, cur_h);
                        let anchor_left = alert_seam.min(self.pill_rect.x);
                        let anchor_right = (self.pill_rect.x + self.pill_rect.w).max(alert_seam);
                        r.fill_rounded_rect(
                            anchor_left,
                            self.pill_rect.y,
                            (anchor_right - anchor_left).max(1.0),
                            self.pill_rect.h,
                            0.0,
                            dock_palette.pill_rest_fill,
                        );
                        let clip_w = (alert_seam - reveal_rect.x).max(0.0);
                        let card_clip = Rect::new(reveal_rect.x, reveal_rect.y, clip_w, reveal_rect.h);
                        let card_full = Rect::new(alert_seam - aw, alert_y, aw, ah);
                        (
                            reveal_rect,
                            alert_seam,
                            card_clip,
                            card_full,
                            alert_y - PANEL_SHOULDER_LOGICAL,
                            alert_y + ah + PANEL_SHOULDER_LOGICAL,
                            PanelSeamEdge::Right,
                        )
                    }
                    PanelDirection::FloatingUp => {
                        let alert_bottom = (self.pill_rect.y - 8.0).max(cur_h + 2.0);
                        let reveal_rect = Rect::new(center - cur_w * 0.5, alert_bottom - cur_h, cur_w, cur_h);
                        let card_full = Rect::new(alert_x, alert_bottom - ah, aw, ah);
                        (
                            reveal_rect,
                            alert_bottom,
                            reveal_rect,
                            card_full,
                            alert_x - PANEL_SHOULDER_LOGICAL,
                            alert_x + aw + PANEL_SHOULDER_LOGICAL,
                            PanelSeamEdge::Bottom,
                        )
                    }
                    PanelDirection::FloatingDown => {
                        let alert_top = self.pill_rect.y + self.pill_rect.h + 8.0;
                        let reveal_rect = Rect::new(center - cur_w * 0.5, alert_top, cur_w, cur_h);
                        let card_full = Rect::new(alert_x, alert_top, aw, ah);
                        (
                            reveal_rect,
                            alert_top,
                            reveal_rect,
                            card_full,
                            alert_x - PANEL_SHOULDER_LOGICAL,
                            alert_x + aw + PANEL_SHOULDER_LOGICAL,
                            PanelSeamEdge::Top,
                        )
                    }
                };

                r.fill_taskbar_panel(
                    alert_reveal,
                    alert_radius,
                    alert_seam,
                    alert_attach,
                    span_0,
                    span_1,
                    pill_palette.panel_stops,
                    pill_palette.panel_border,
                    (alert_p * 1.5).min(1.0),
                    pill_palette.is_light(),
                    alert_seam_edge,
                );
                self.alert_rect = Some(alert_card_rect);
                let content_alpha = ((alert_p - 0.20) / 0.65).clamp(0.0, 1.0);
                if content_alpha > 0.0 && alert_card_rect.h > 0.5 && alert_card_rect.w > 0.5 {
                    alert_overlay = Some((card_rect, content_alpha, alert, alert_card_rect));
                }
            }
            r.fill_rounded_rect(
                draw_pill.x,
                draw_pill.y,
                draw_pill.w,
                draw_pill.h,
                COLLAPSED_R,
                pill_fill,
            );
            if is_floating {
                r.stroke_rounded_rect(
                    draw_pill.x + 0.5,
                    draw_pill.y + 0.5,
                    (draw_pill.w - 1.0).max(1.0),
                    (draw_pill.h - 1.0).max(1.0),
                    (COLLAPSED_R - 0.5).max(1.0),
                    pal.panel_border,
                    1.0,
                );
            }
        } else {
            if !is_floating {
                if is_vertical {
                    let anchor_left = seam.min(self.pill_rect.x);
                    let anchor_right = (self.pill_rect.x + self.pill_rect.w).max(seam);
                    r.fill_rounded_rect(
                        anchor_left,
                        self.pill_rect.y,
                        (anchor_right - anchor_left).max(1.0),
                        self.pill_rect.h,
                        0.0,
                        dock_palette.pill_rest_fill,
                    );
                } else {
                    let anchor_top = seam.min(self.pill_rect.y);
                    let anchor_bottom = (self.pill_rect.y + self.pill_rect.h).max(seam);
                    r.fill_rounded_rect(
                        self.pill_rect.x,
                        anchor_top,
                        self.pill_rect.w,
                        (anchor_bottom - anchor_top).max(1.0),
                        0.0,
                        dock_palette.pill_rest_fill,
                    );
                }
            }
            let surface_alpha = (progress * 1.5).min(1.0);
            let (span_0, span_1) = if is_vertical {
                (
                    panel_y - PANEL_SHOULDER_LOGICAL,
                    panel_y + panel_h + PANEL_SHOULDER_LOGICAL,
                )
            } else {
                (
                    panel_x - PANEL_SHOULDER_LOGICAL,
                    panel_x + panel_w + PANEL_SHOULDER_LOGICAL,
                )
            };
            r.fill_taskbar_panel(
                reveal,
                radius,
                seam,
                attachment,
                span_0,
                span_1,
                pal.panel_stops,
                pal.panel_border,
                surface_alpha,
                pal.is_light(),
                seam_edge,
            );
        }

        if !self.target_expanded {
            self.hit_rects.push(HitRect {
                rect: draw_pill,
                key: "pill".into(),
                action: HitAction::OpenPill(self.compact.tab()),
            });
            if let Some((activity, rect)) = self.compact_secondary {
                let activity = self.visible_secondary_activity(activity);
                self.hit_rects.push(HitRect {
                    rect,
                    key: format!("pill_{}", activity.tab().label()),
                    action: HitAction::OpenPill(activity.tab()),
                });
            }
        }

        let pill_alpha = if progress <= 0.01 {
            1.0
        } else {
            (1.0 - progress * 5.0).clamp(0.0, 1.0)
        };
        if pill_alpha > 0.0 && (!is_nothing_idle || hover > 0.02 || progress > 0.01) {
            let (cx, cy, cw, ch) = if progress <= 0.01 {
                (draw_pill.x, draw_pill.y, draw_pill.w, draw_pill.h)
            } else {
                let left = draw_pill.x.max(reveal.x);
                let top = draw_pill.y.max(reveal.y);
                let right = (draw_pill.x + draw_pill.w).min(reveal.x + reveal.w);
                let bot = (draw_pill.y + draw_pill.h).min(reveal.y + reveal.h);
                (left, top, (right - left).max(0.0), (bot - top).max(0.0))
            };
            if cw > 0.5 && ch > 0.5 {
                r.push_clip(cx, cy, cw, ch);
                if is_nothing_idle {
                    let cue_alpha = pill_alpha * hover * 0.72;
                    if cue_alpha > 0.01 {
                        r.draw_text(
                            self.active_tab.icon(),
                            &r.formats.icon_13,
                            draw_pill.x,
                            draw_pill.y,
                            draw_pill.w,
                            draw_pill.h,
                            with_alpha(pill_palette.pill_text_secondary, cue_alpha),
                            TextAlign::Center,
                        );
                    }
                } else if is_vertical {
                    self.render_vertical_taskbar_pill(
                        r,
                        draw_pill,
                        pill_alpha,
                        pill_palette,
                        cfg,
                        media,
                        stats,
                        timer,
                        album_bmp.as_ref(),
                        prev_album_bmp.as_ref(),
                    );
                } else {
                    self.render_taskbar_pill(
                        r,
                        draw_pill,
                        pill_alpha,
                        pill_palette,
                        cfg,
                        media,
                        stats,
                        timer,
                        album_bmp.as_ref(),
                        prev_album_bmp.as_ref(),
                        lyrics_mode,
                        data,
                        lyrics_result.is_none(),
                    );
                }
                r.pop_clip();
            }
        }

        if let Some((card_rect, content_alpha, alert, alert_card_rect)) = alert_overlay {
            r.push_clip(
                alert_card_rect.x,
                alert_card_rect.y,
                alert_card_rect.w,
                alert_card_rect.h,
            );
            self.render_compact_alert(r, card_rect, content_alpha, pill_palette, &alert);
            r.pop_clip();
        }

        let panel_alpha = ((progress - 0.22) / 0.65).clamp(0.0, 1.0);
        if panel_alpha <= 0.0 {
            return;
        }
        self.panel_reveal = Some(reveal);

        let first_panel_hit = self.hit_rects.len();
        let unfold_sx = (0.94 + 0.06 * panel_alpha).clamp(0.90, 1.04);
        let unfold_sy = (0.92 + 0.08 * panel_alpha).clamp(0.88, 1.04);
        let (unfold_tx, unfold_ty, pivot_x, pivot_y) = match direction {
            PanelDirection::RightFromLeft => {
                (-(1.0 - panel_alpha) * 10.0, 0.0, seam, reveal.y + reveal.h * 0.5)
            }
            PanelDirection::LeftFromRight => {
                ((1.0 - panel_alpha) * 10.0, 0.0, seam, reveal.y + reveal.h * 0.5)
            }
            PanelDirection::DownFromTop | PanelDirection::FloatingDown => {
                (0.0, -(1.0 - panel_alpha) * 10.0, reveal.x + reveal.w * 0.5, seam)
            }
            PanelDirection::UpFromBottom | PanelDirection::FloatingUp => {
                (0.0, (1.0 - panel_alpha) * 10.0, reveal.x + reveal.w * 0.5, seam)
            }
        };
        r.push_clip(reveal.x, reveal.y, reveal.w, reveal.h);
        r.with_transform(
            unfold_sx,
            unfold_sy,
            unfold_tx,
            unfold_ty,
            pivot_x,
            pivot_y,
            |r| {
                self.render_expanded_panel(
                    r,
                    panel_x,
                    panel_y,
                    panel_w,
                    panel_h,
                    panel_alpha,
                    controls_in_taskbar,
                    &pal,
                    cfg,
                    media,
                    lyrics_result,
                    stats,
                    timer,
                    &activities,
                    album_bmp.as_ref(),
                    prev_album_bmp.as_ref(),
                );
            },
        );
        r.pop_clip();

        for hit in &mut self.hit_rects[first_panel_hit..] {
            let left = hit.rect.x.max(reveal.x);
            let top = hit.rect.y.max(reveal.y);
            let right = (hit.rect.x + hit.rect.w).min(reveal.x + reveal.w);
            let bot = (hit.rect.y + hit.rect.h).min(reveal.y + reveal.h);
            hit.rect = Rect::new(left, top, right - left, bot - top);
        }

        let row = Rect::new(
            pill.x,
            tb_strip_y + (tb_h - TASKBAR_ROW_HEIGHT) * 0.5,
            pill.w,
            TASKBAR_ROW_HEIGHT,
        );
        let alpha = panel_alpha * attachment * self.sp_tab_fade.value.clamp(0.0, 1.0);
        let empty_alpha = if is_floating {
            panel_alpha * self.sp_tab_fade.value.clamp(0.0, 1.0)
        } else {
            alpha
        };
        let empty_shelf = self.active_tab == Tab::Shelf && cfg.shelf_items.is_empty();
        if empty_shelf && self.shelf_departures.is_empty() && empty_alpha > 0.04 {
            let left = (panel_x + PANEL_INSET).max(reveal.x);
            let right = (panel_x + panel_w - PANEL_INSET).min(reveal.x + reveal.w);
            let top = (panel_y + PANEL_BODY_TOP).max(reveal.y);
            let end = if direction == PanelDirection::UpFromBottom && controls_in_taskbar {
                row.y + row.h * 0.5
            } else {
                (panel_y + panel_h - PANEL_INSET).min(reveal.y + reveal.h)
            };
            self.draw_empty_shelf(r, Rect::new(left, top, right - left, end - top), empty_alpha, &pal);
        }
        if !is_floating {
            if is_vertical {
                if alpha > 0.04 {
                    r.draw_text(
                        self.active_tab.icon(),
                        &r.formats.icon_16,
                        pill.x,
                        pill.y,
                        pill.w,
                        pill.h,
                        with_alpha(dock_palette.pill_text_primary, alpha),
                        TextAlign::Center,
                    );
                }
            } else if !controls_in_taskbar {
                let (text, font) = if row.w >= 47.0 {
                    (self.active_tab.label(), &r.formats.semibold_10_5)
                } else {
                    (self.active_tab.icon(), &r.formats.icon_13)
                };
                r.draw_text(
                    text,
                    font,
                    row.x,
                    row.y,
                    row.w,
                    row.h,
                    with_alpha(dock_palette.pill_text_primary, alpha),
                    TextAlign::Center,
                );
            } else if alpha > 0.04 {
                match self.active_tab {
                    Tab::Media => self.render_transport_row(r, row, alpha, &dock_palette, media),
                    Tab::Shelf if empty_shelf => {}
                    Tab::Shelf => self.render_shelf_toolbar(r, row, alpha, &dock_palette, cfg.shelf_items.len()),
                    Tab::System => self.render_network_rates(r, row, alpha, &dock_palette, stats),
                    Tab::Timer => self.render_timer_controls(r, row, alpha, &dock_palette, timer),
                    Tab::AiQuota => self.render_ai_quota_taskbar_row(r, row, alpha, &dock_palette, cfg),
                    Tab::Apps => self.render_shortcut_actions(r, row, alpha, &dock_palette),
                }
            }
        }
    }

    fn render_compact_alert(
        &mut self,
        r: &D2dRenderer,
        card: Rect,
        alpha: f32,
        pal: &ThemePalette,
        alert: &AlertBanner,
    ) {
        let tone = alert_tone_color(alert.tone, pal);
        let pad_x = 12.0;
        let ix = card.x + pad_x;
        let iy = card.y + (card.h - 32.0) * 0.5;
        let iw = (card.w - pad_x * 2.0).max(40.0);

        if alert.actions.is_empty() {
            let cmd = alert.click_command.clone().unwrap_or(AlertCommand::Dismiss);
            self.hit_rects.push(HitRect {
                rect: card,
                key: format!("alert_body_{}", alert.id),
                action: HitAction::AlertAction(cmd),
            });
        }

        let ic_rect = Rect::new(ix, iy, 30.0, 30.0);
        let drew_icon = match alert.icon {
            AlertIcon::AiProvider(provider) => {
                let sources = ai_provider_icon_sources(provider, &self.connected_apps);
                let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                if r.draw_app_icon_any(&refs, ic_rect, alpha) {
                    r.fill_rounded_rect(
                        ic_rect.x + ic_rect.w - 6.0,
                        ic_rect.y + ic_rect.h - 6.0,
                        6.0,
                        6.0,
                        3.0,
                        with_alpha(tone, alpha),
                    );
                    true
                } else {
                    false
                }
            }
            AlertIcon::ExePath(ref path_opt, _) => {
                let mut drawn = path_opt
                    .as_deref()
                    .is_some_and(|p| r.draw_app_icon(p, ic_rect, alpha));
                if !drawn && self.connected_apps.discord.call.is_some() {
                    let sources = self.connected_apps.discord.icon_sources();
                    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                    drawn = r.draw_app_icon_any(&refs, ic_rect, alpha);
                }
                if drawn {
                    r.fill_rounded_rect(
                        ic_rect.x + ic_rect.w - 6.0,
                        ic_rect.y + ic_rect.h - 6.0,
                        6.0,
                        6.0,
                        3.0,
                        with_alpha(tone, alpha),
                    );
                    true
                } else {
                    false
                }
            }
            AlertIcon::ColorSwatch(red, green, blue) => {
                r.fill_rounded_rect(ic_rect.x + 5.0, ic_rect.y + 5.0, 20.0, 20.0, 10.0, rgba(red, green, blue, alpha));
                true
            }
            AlertIcon::Glyph(_) => false,
        };
        if !drew_icon {
            let glyph = match alert.icon {
                AlertIcon::Glyph(g) | AlertIcon::ExePath(_, g) => g,
                AlertIcon::ColorSwatch(..) => "\u{E790}",
                AlertIcon::AiProvider(_) => Tab::AiQuota.icon(),
            };
            r.draw_text(
                glyph,
                &r.formats.icon_22,
                ic_rect.x,
                ic_rect.y,
                ic_rect.w,
                ic_rect.h,
                with_alpha(tone, alpha),
                TextAlign::Center,
            );
        }

        let close_r = Rect::new(ix + iw - 18.0, iy + 6.0, 18.0, 18.0);
        let close_key = format!("alert_close_{}", alert.id);
        let close_hovered = self.hovered_key.as_deref() == Some(close_key.as_str());
        let close_bg = if close_hovered { pal.card_hover_fill } else { rgba(0, 0, 0, 0.0) };
        let close_fg = if close_hovered { pal.text_primary } else { pal.text_muted };
        self.draw_pill_button(r, close_r, "\u{E711}", &close_key, alpha, close_bg, close_fg);
        self.hit_rects.push(HitRect {
            rect: close_r,
            key: close_key,
            action: HitAction::AlertAction(AlertCommand::Dismiss),
        });

        let mut right_bound = close_r.x - 6.0;
        for (index, button) in alert.actions.iter().enumerate().rev() {
            let width = (r.measure_text_width(&button.label, &r.formats.semibold_10_5) + 16.0).clamp(52.0, 96.0);
            let rect = Rect::new(right_bound - width, iy + 4.0, width, 22.0);
            let key = format!("alert_btn_{}_{index}", alert.id);
            self.draw_quiet_pill(r, rect, &button.label, &key, false, alpha, pal);
            self.hit_rects.push(HitRect {
                rect,
                key,
                action: HitAction::AlertAction(button.command.clone()),
            });
            right_bound = rect.x - 6.0;
        }

        let tx = ic_rect.x + ic_rect.w + 10.0;
        let tw = (right_bound - tx).max(40.0);
        let title_y = if alert.subtitle.is_empty() { iy + (ic_rect.h - 17.0) * 0.5 } else { iy - 1.0 };

        let title_w = if let Some(ref badge) = alert.badge {
            let bw = (r.measure_text_width(badge, &r.formats.semibold_9_5) + 12.0).clamp(28.0, 68.0);
            let badge_gap = 6.0;
            let title_max_w = (tw - bw - badge_gap).max(36.0);
            let title_used_w = r.measure_text_width(&alert.title, &r.formats.semibold_11_5).min(title_max_w);
            let badge_x = (tx + title_used_w + badge_gap).min((right_bound - bw).max(tx));
            let badge_y = title_y + (17.0 - 16.0) * 0.5;
            let badge_r = Rect::new(badge_x, badge_y, bw, 16.0);
            r.fill_rounded_rect(badge_r.x, badge_r.y, badge_r.w, badge_r.h, 4.0, with_alpha(tone, alpha * 0.13));
            r.stroke_rounded_rect(
                badge_r.x + 0.5,
                badge_r.y + 0.5,
                badge_r.w - 1.0,
                badge_r.h - 1.0,
                3.5,
                with_alpha(tone, alpha * 0.22),
                1.0,
            );
            r.draw_text(
                badge,
                &r.formats.semibold_9_5,
                badge_r.x + 2.0,
                badge_r.y,
                badge_r.w - 4.0,
                badge_r.h,
                with_alpha(tone, alpha),
                TextAlign::Center,
            );
            #[cfg(test)]
            {
                self.alert_badge_rect = Some(badge_r);
            }
            title_max_w
        } else {
            tw
        };

        #[cfg(test)]
        {
            let title_used_w = r.measure_text_width(&alert.title, &r.formats.semibold_11_5).min(title_w);
            self.alert_title_rect = Some(Rect::new(tx, title_y, title_used_w, 17.0));
        }
        r.draw_text(
            &alert.title,
            &r.formats.semibold_11_5,
            tx,
            title_y,
            title_w,
            17.0,
            with_alpha(pal.text_primary, alpha),
            TextAlign::Left,
        );
        if !alert.subtitle.is_empty() {
            r.draw_text(
                &alert.subtitle,
                &r.formats.regular_10_5,
                tx,
                iy + 17.0,
                tw,
                16.0,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Left,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_taskbar_pill(
        &self,
        r: &D2dRenderer,
        pill: Rect,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        media: &MediaState,
        stats: &SystemStats,
        timer: &TimerState,
        album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        lyrics_mode: bool,
        lyrics_data: Option<&lyrics::Lyrics>,
        lyrics_loading: bool,
    ) {
        if pill.w < 24.0 {
            return;
        }
        let icon_w = 22.0;
        let icon_x = pill.x + ((pill.w - icon_w) * 0.5).min(8.0);
        let icon_y = pill.y + (pill.h - icon_w) * 0.5;
        let text_x = icon_x + icon_w + 8.0;

        let mut text_right = pill.x + pill.w - 8.0;

        let (title, mut subtitle) = match self.compact {
            CompactActivity::TimerFinished => ("Timer finished".into(), timer.mode.clone()),
            CompactActivity::LiveCall => {
                if let Some(ref dcall) = self.connected_apps.discord.call {
                    let now_unix = discord::now_unix_secs();
                    let head = if dcall.deafened {
                        "Discord · Deafened".into()
                    } else if dcall.mic_muted {
                        "Discord · Muted".into()
                    } else {
                        format!("Discord · {}", dcall.duration_label(now_unix))
                    };
                    (dcall.voice_name().to_owned(), head)
                } else {
                    match self.connected_apps.call {
                        Some(ref call) => (format!("{} · In call", call.app_name), call.title.clone()),
                        None => ("Call active".into(), "Click to return to call".into()),
                    }
                }
            }
            CompactActivity::LiveRecording => match self.connected_apps.recording {
                Some(ref rec) => (format!("Rec · {}", rec.app_name), "Screen recording active".into()),
                None => ("Recording".into(), "Screen capture active".into()),
            },
            CompactActivity::LiveDownload => match self.connected_apps.download {
                Some(ref dl) => {
                    let sub = if dl.bytes_per_sec > 0 {
                        format!("{} · {}", shelf::format_size(dl.bytes), format_rate(dl.bytes_per_sec))
                    } else {
                        format!("Downloading · {}", shelf::format_size(dl.bytes))
                    };
                    (dl.file_name.clone(), sub)
                }
                None => ("Download active".into(), "Click to view".into()),
            },
            CompactActivity::LiveWinProcess => match self.connected_apps.win_process {
                Some(ref proc) => {
                    let title = match proc.progress_pct {
                        Some(pct) => format!("{} · {pct}%", proc.label),
                        None => proc.label.clone(),
                    };
                    (title, proc.detail.clone())
                }
                None => ("Windows task".into(), "Click to view".into()),
            },
            CompactActivity::LiveAiAgent => match self.ai_quota.active_pill_summary() {
                Some(pair) => pair,
                None => self.ai_quota.compact_pill_summary(&cfg.ai_quota_primary, ai_quota::now_unix_secs()),
            },
            CompactActivity::AiQuota => {
                self.ai_quota.compact_pill_summary(&cfg.ai_quota_primary, ai_quota::now_unix_secs())
            }
            CompactActivity::Clock => {
                let (time, date) = local_clock_strings();
                let sub = match stats.battery_percent {
                    Some(pct) => format!("{date}  ·  Battery {pct}%"),
                    None => format!("{date}  ·  CPU {:.0}%", stats.cpu_percent),
                };
                (time, sub)
            }
            CompactActivity::AppsIdle => {
                if let Some(ref call) = self.connected_apps.call {
                    (call.app_name.clone(), "Live call".into())
                } else if let Some(ref proc) = self.connected_apps.win_process {
                    (proc.label.clone(), proc.detail.clone())
                } else {
                    ("Connected Apps".into(), self.ai_quota.source_summary())
                }
            }
            CompactActivity::PlayMedia => {
                if media.active || !media.title.is_empty() {
                    (
                        media.title.clone(),
                        if media.artist.is_empty() {
                            media.app_name.clone()
                        } else {
                            media.artist.clone()
                        },
                    )
                } else {
                    ("No media playing".into(), "Click to open Media".into())
                }
            }
            CompactActivity::Countdown => (
                format_mm_ss(timer.remaining_secs),
                if timer.running {
                    timer.mode.clone()
                } else {
                    "Timer paused".into()
                },
            ),
            CompactActivity::Stopwatch => (
                format_mm_ss(timer.stopwatch_secs),
                if timer.stopwatch_running {
                    "Stopwatch".into()
                } else {
                    "Stopwatch paused".into()
                },
            ),
            CompactActivity::Shelf => (
                format!("{} on Shelf", file_count(cfg.shelf_items.len())),
                "Drop or click to open".into(),
            ),
            CompactActivity::NetTransfer => (
                format!(
                    "↓ {}   ↑ {}",
                    format_rate(stats.net_down_bps),
                    format_rate(stats.net_up_bps)
                ),
                "Active transfer".into(),
            ),
            CompactActivity::Windows(activity) => {
                let sub = if activity == WindowsActivity::Discord
                    && !self.windows_activities.discord_in_call
                    && self.windows_activities.discord_unread.is_none()
                    && !self.windows_activities.discord_has_unread
                {
                    self.connected_apps
                        .discord
                        .channel_summary()
                        .unwrap_or_else(|| activity.status(self.windows_activities))
                } else {
                    activity.status(self.windows_activities)
                };
                (activity.title().into(), sub)
            }
            CompactActivity::System => (
                format!("CPU {:.0}%  ·  RAM {:.0}%", stats.cpu_percent, stats.ram_percent),
                format!(
                    "↓ {}   ↑ {}",
                    format_rate(stats.net_down_bps),
                    format_rate(stats.net_up_bps)
                ),
            ),
            CompactActivity::Nothing => (String::new(), String::new()),
        };

        let icon_rect = Rect::new(icon_x, icon_y, icon_w, icon_w);
        self.draw_clean_activity_icon(
            r,
            self.compact,
            icon_rect,
            alpha,
            pal,
            cfg,
            album_bmp,
            prev_album_bmp,
            media.thumbnail_id,
        );

        if let Some((activity, rect)) = self.compact_secondary {
            let badge_r = rect;
            let visible = self.visible_secondary_activity(activity);
            let key = format!("pill_{}", visible.tab().label());
            let hovered = self.hovered_key.as_deref() == Some(&key);
            let fill = if hovered { pal.track_bg } else { pal.tab_bar_bg };
            r.fill_rounded_rect(badge_r.x, badge_r.y, badge_r.w, badge_r.h, 5.0, with_alpha(fill, alpha));
            if hovered {
                r.stroke_rounded_rect(
                    badge_r.x + 0.5,
                    badge_r.y + 0.5,
                    badge_r.w - 1.0,
                    badge_r.h - 1.0,
                    4.5,
                    with_alpha(pal.card_border, alpha),
                    1.0,
                );
            }
            let draw_content = |activity, offset_y, opacity| {
                let alpha = alpha * opacity;
                let badge_r = Rect::new(badge_r.x, badge_r.y + offset_y, badge_r.w, badge_r.h);
                let ic_sz = if badge_r.w <= 30.0 { 22.0 } else { 18.0 };
                let ic_rect = Rect::new(badge_r.x + 3.0, badge_r.y + (badge_r.h - ic_sz) * 0.5, ic_sz, ic_sz);
                let speaker = self.connected_apps.discord.call.as_ref()
                    .filter(|_| activity == CompactActivity::LiveCall)
                    .and_then(|call| call.speakers.first());
                if let Some(speaker) = speaker {
                    draw_voice_avatar(r, speaker, ic_rect, alpha, pal);
                } else {
                    self.draw_clean_activity_icon(
                        r,
                        activity,
                        ic_rect,
                        alpha,
                        pal,
                        cfg,
                        album_bmp.filter(|_| badge_r.w <= 30.0),
                        prev_album_bmp.filter(|_| badge_r.w <= 30.0),
                        media.thumbnail_id,
                    );
                }
                if badge_r.w > 30.0 {
                    let label = match activity {
                        CompactActivity::LiveCall => {
                            if let Some(ref dcall) = self.connected_apps.discord.call {
                                dcall.channel_label.clone().unwrap_or_else(|| "Discord".into())
                            } else {
                                self.connected_apps
                                    .call
                                    .as_ref()
                                    .map_or_else(|| "Call".into(), |c| c.app_name.clone())
                            }
                        }
                        CompactActivity::LiveRecording => "Rec".into(),
                        CompactActivity::LiveDownload => self
                            .connected_apps
                            .download
                            .as_ref()
                            .filter(|d| d.bytes_per_sec > 0)
                            .map_or_else(|| "Down".into(), |d| format_rate(d.bytes_per_sec)),
                        CompactActivity::LiveWinProcess => self
                            .connected_apps
                            .win_process
                            .as_ref()
                            .map_or_else(|| "Task".into(), |p| match p.progress_pct {
                                Some(pct) => format!("{pct}%"),
                                None => p.kind.short_label().into(),
                            }),
                        CompactActivity::LiveAiAgent => {
                            let total = self.ai_quota.total_active_agents();
                            if total >= 2 {
                                format!("{total} AI")
                            } else {
                                let p = self.ai_quota.preferred(&cfg.ai_quota_primary);
                                p.preferred_window().map_or_else(
                                    || p.provider.short_label().into(),
                                    |w| format!("{:.0}%", w.remaining_percent()),
                                )
                            }
                        }
                        CompactActivity::AiQuota => {
                            let p = self.ai_quota.preferred(&cfg.ai_quota_primary);
                            p.preferred_window().map_or_else(
                                || p.provider.short_label().into(),
                                |w| format!("{:.0}%", w.remaining_percent()),
                            )
                        }
                        CompactActivity::Clock => local_clock_strings().0,
                        CompactActivity::AppsIdle => "Apps".into(),
                        CompactActivity::Countdown => format_mm_ss(timer.remaining_secs),
                        CompactActivity::Stopwatch => format_mm_ss(timer.stopwatch_secs),
                        CompactActivity::TimerFinished => "Done".into(),
                        CompactActivity::Shelf => format!("{}", cfg.shelf_items.len()),
                        CompactActivity::NetTransfer => {
                            format_rate(stats.net_down_bps.max(stats.net_up_bps))
                        }
                        CompactActivity::PlayMedia => {
                            if media.is_playing { "Playing" } else { "Paused" }.into()
                        }
                        CompactActivity::Windows(activity) => match activity {
                            WindowsActivity::Todo => "To Do".into(),
                            WindowsActivity::Email => match self.windows_activities.email_unread {
                                Some(n) if n > 0 => format!("{n} mail"),
                                _ => "Email".into(),
                            },
                            WindowsActivity::Discord => match self.windows_activities.discord_unread {
                                Some(n) if n > 0 => format!("{n} ping"),
                                _ if self.windows_activities.discord_in_call => "In call".into(),
                                _ => "Discord".into(),
                            },
                        },
                        CompactActivity::System | CompactActivity::Nothing => String::new(),
                    };
                    r.draw_text(
                        &label,
                        &r.formats.semibold_10_5,
                        badge_r.x + 23.0,
                        badge_r.y,
                        badge_r.w - 26.0,
                        badge_r.h,
                        with_alpha(pal.pill_text_primary, alpha),
                        TextAlign::Center,
                    );
                }
            };
            r.push_clip(badge_r.x, badge_r.y, badge_r.w, badge_r.h);
            if let Some((previous, progress)) = self.secondary_carousel.transition(Instant::now()) {
                draw_content(previous, -8.0 * progress, 1.0 - progress);
                draw_content(activity, 8.0 * (1.0 - progress), progress);
            } else {
                draw_content(activity, 0.0, 1.0);
            }
            r.pop_clip();
            text_right = badge_r.x - 7.0;
        } else {
            if self.compact == CompactActivity::PlayMedia
                && !(lyrics_mode && lyrics_data.is_some())
                && media.is_playing
                && text_right - text_x >= 110.0
            {
                draw_equalizer(
                    r,
                    text_right - 17.0,
                    pill.y + (pill.h - 12.0) * 0.5,
                    12.0,
                    self.eq_phase,
                    with_alpha(pal.accent_text, alpha),
                );
                text_right -= 24.0;
            } else if self.compact == CompactActivity::LiveCall && text_right - text_x >= 110.0 {
                if let Some(ref dcall) = self.connected_apps.discord.call {
                    if !dcall.speakers.is_empty() {
                        for speaker in dcall.speakers.iter().take(2) {
                            let area = Rect::new(text_right - 19.0, pill.y + (pill.h - 18.0) * 0.5, 18.0, 18.0);
                            draw_voice_avatar(r, speaker, area, alpha, pal);
                            text_right -= 21.0;
                        }
                        text_right -= 4.0;
                    } else if dcall.deafened || dcall.mic_muted {
                        r.draw_text(
                            "\u{E74F}",
                            &r.formats.icon_11,
                            text_right - 16.0,
                            pill.y,
                            14.0,
                            pill.h,
                            with_alpha(pal.danger, alpha),
                            TextAlign::Center,
                        );
                        text_right -= 20.0;
                    } else {
                        let level = dcall.mic_peak().max(dcall.output_peak()).max(0.35);
                        draw_voice_waveform(
                            r,
                            text_right - 17.0,
                            pill.y + (pill.h - 13.0) * 0.5,
                            13.0,
                            self.eq_phase,
                            level,
                            with_alpha(pal.success, alpha),
                        );
                        text_right -= 24.0;
                    }
                }
            } else if matches!(
                self.compact,
                CompactActivity::AiQuota | CompactActivity::LiveAiAgent
            ) && text_right - text_x >= 110.0
            {
                if let Some(p) = self.ai_quota.preferred_panel(&cfg.ai_quota_primary) {
                    let outer_win = p.preferred_window().or(p.primary.as_ref());
                    if let Some(ow) = outer_win {
                        let inner_win = p
                            .secondary
                            .as_ref()
                            .filter(|w| Some(*w) != outer_win)
                            .or_else(|| p.primary.as_ref().filter(|w| Some(*w) != outer_win));
                        let ring_cx = text_right - 11.0;
                        let ring_cy = pill.y + pill.h * 0.5;
                        let ow_rem = ow.remaining_percent();
                        let outer_col = if ow_rem < 15.0 {
                            pal.danger
                        } else if ow_rem < 35.0 {
                            pal.amber
                        } else {
                            pal.accent
                        };
                        r.draw_arc(
                            ring_cx,
                            ring_cy,
                            8.5,
                            (ow_rem / 100.0).clamp(0.0, 1.0),
                            2.2,
                            with_alpha(pal.track_bg, alpha),
                            with_alpha(outer_col, alpha),
                        );
                        if let Some(iw) = inner_win {
                            let iw_rem = iw.remaining_percent();
                            let inner_col = if iw_rem < 15.0 {
                                pal.danger
                            } else if iw_rem < 35.0 {
                                pal.amber
                            } else {
                                with_alpha(pal.accent_text, 0.55)
                            };
                            r.draw_arc(
                                ring_cx,
                                ring_cy,
                                4.6,
                                (iw_rem / 100.0).clamp(0.0, 1.0),
                                1.6,
                                with_alpha(pal.track_bg, alpha),
                                with_alpha(inner_col, alpha),
                            );
                        }
                        text_right -= 24.0;
                    }
                }
            }
        }

        let text_w = text_right - text_x;
        if self.compact == CompactActivity::PlayMedia && lyrics_mode {
            if let Some(data) = lyrics_data.filter(|_| text_w >= 48.0) {
                let anchor = active_lyric_index(data, media.position_secs, self.lyrics_scroll);
                let (_, curr_opt, _) = lyric_triplet_indices(data.lines.len(), anchor);
                let curr = curr_opt.unwrap_or(0);
                let active_synced = data.current_line(media.position_secs);
                let focus = if self.lyrics_motion.target < 0.0 {
                    curr as f32
                } else {
                    self.lyrics_motion.value.max(0.0)
                };
                let cy = pill.y + pill.h * 0.5;
                let step_y = 14.5;
                let first = (focus.floor() as usize).saturating_sub(2);
                r.push_clip(text_x, pill.y + 0.5, text_w, (pill.h - 1.0).max(1.0));
                if curr == 0 && focus < 0.85 {
                    let top_a = alpha * 0.42 * (1.0 - focus).clamp(0.0, 1.0);
                    r.draw_text(
                        "♪",
                        &r.formats.regular_9_5,
                        text_x,
                        cy - step_y - 7.0,
                        text_w,
                        14.0,
                        with_alpha(pal.pill_text_secondary, top_a),
                        TextAlign::Left,
                    );
                }
                for (i, line) in data.lines.iter().enumerate().skip(first).take(5) {
                    let distance = i as f32 - focus;
                    let fade = if distance.abs() <= 1.05 {
                        1.0
                    } else {
                        ((1.75 - distance.abs()) / 0.70).clamp(0.0, 1.0)
                    };
                    if fade <= 0.01 {
                        continue;
                    }
                    let row_cy = cy + distance * step_y;
                    if i == curr {
                        let area = Rect::new(text_x, row_cy - 8.5, text_w, 17.0);
                        let ink_boost = if data.sync == Sync::Static || active_synced == Some(i) {
                            1.0
                        } else {
                            0.88
                        };
                        r.draw_lyric_line(
                            &line.text,
                            area,
                            &r.formats.semibold_11_5,
                            LyricPaint {
                                sweep: if data.sync == Sync::Syllable {
                                    line.sweep(media.position_secs)
                                } else {
                                    None
                                },
                                pan: if data.sync == Sync::Static {
                                    0.0
                                } else {
                                    lyric_pan(line.progress(media.position_secs))
                                },
                                ink: with_alpha(pal.pill_text_primary, alpha * fade * ink_boost),
                                pending: with_alpha(pal.pill_text_secondary, alpha * fade * 0.80),
                                glow: rgba(0, 0, 0, 0.0),
                            },
                        );
                    } else {
                        let area = Rect::new(text_x, row_cy - 7.0, text_w, 14.0);
                        let tone = if i < curr { 0.62 } else { 0.78 };
                        r.draw_text(
                            &line.text,
                            &r.formats.regular_9_5,
                            area.x,
                            area.y,
                            area.w,
                            area.h,
                            with_alpha(pal.pill_text_secondary, alpha * fade * tone),
                            TextAlign::Left,
                        );
                    }
                }
                r.pop_clip();
                return;
            } else if lyrics_loading {
                subtitle = "Finding lyrics…".into();
            }
        }

        let win_pct = if self.compact == CompactActivity::LiveWinProcess && text_w >= 48.0 {
            self.connected_apps.win_process.as_ref().and_then(|p| p.progress_pct)
        } else {
            None
        };
        let title_y = if text_w < 66.0 || subtitle.is_empty() {
            pill.y + (pill.h - 16.0) * 0.5
        } else if win_pct.is_some() {
            pill.y + 2.0
        } else {
            pill.y + 3.0
        };
        r.draw_text(
            &title,
            &r.formats.semibold_11_5,
            text_x,
            title_y,
            text_w,
            16.0,
            with_alpha(pal.pill_text_primary, alpha),
            TextAlign::Left,
        );
        if text_w >= 66.0 && !subtitle.is_empty() {
            let sub_y = if win_pct.is_some() { pill.y + 16.5 } else { pill.y + 18.0 };
            let sub_h = if win_pct.is_some() { 12.5 } else { 14.0 };
            r.draw_text(
                &subtitle,
                &r.formats.regular_10_5,
                text_x,
                sub_y,
                text_w,
                sub_h,
                with_alpha(pal.pill_text_secondary, alpha),
                TextAlign::Left,
            );
        }
        if let Some(pct) = win_pct {
            let ratio = (f32::from(pct) / 100.0).clamp(0.0, 1.0);
            let bar_y = pill.y + pill.h - 4.5;
            r.fill_rounded_rect(text_x, bar_y, text_w, 2.5, 1.25, with_alpha(pal.track_bg, alpha));
            if ratio > 0.01 {
                r.fill_rounded_rect(
                    text_x,
                    bar_y,
                    (text_w * ratio).max(4.0),
                    2.5,
                    1.25,
                    with_alpha(pal.accent, alpha),
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_vertical_taskbar_pill(
        &self,
        r: &D2dRenderer,
        pill: Rect,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        media: &MediaState,
        stats: &SystemStats,
        timer: &TimerState,
        album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
    ) {
        if pill.w < 24.0 || pill.h < 32.0 {
            return;
        }
        let icon_sz = 22.0_f32.min((pill.w - 8.0).max(16.0));
        let cx = pill.x + pill.w * 0.5;
        let pad_x = 3.0;
        let text_w = (pill.w - pad_x * 2.0).max(16.0);

        let (primary_lbl, secondary_lbl) = match self.compact {
            CompactActivity::TimerFinished => ("Done".into(), timer.mode.clone()),
            CompactActivity::LiveCall => {
                if let Some(ref dcall) = self.connected_apps.discord.call {
                    let sub = if dcall.deafened {
                        "Deaf"
                    } else if dcall.mic_muted {
                        "Muted"
                    } else {
                        "Live"
                    };
                    (dcall.duration_label(discord::now_unix_secs()), sub.into())
                } else {
                    ("Call".into(), "Live".into())
                }
            }
            CompactActivity::LiveRecording => ("REC".into(), "Live".into()),
            CompactActivity::LiveDownload => (
                "Down".into(),
                self.connected_apps
                    .download
                    .as_ref()
                    .filter(|d| d.bytes_per_sec > 0)
                    .map_or_else(|| "File".into(), |d| format_rate(d.bytes_per_sec)),
            ),
            CompactActivity::LiveWinProcess => (
                self.connected_apps
                    .win_process
                    .as_ref()
                    .map_or_else(|| "Task".into(), |p| match p.progress_pct {
                        Some(pct) => format!("{pct}%"),
                        None => p.kind.short_label().into(),
                    }),
                "Win".into(),
            ),
            CompactActivity::LiveAiAgent => {
                let total = self.ai_quota.total_active_agents();
                if total >= 2 {
                    (format!("{total} AI"), "Live".into())
                } else {
                    let p = self.ai_quota.preferred(&cfg.ai_quota_primary);
                    let pct = p.preferred_window().map_or_else(
                        || "Live".into(),
                        |w| format!("{:.0}%", w.remaining_percent()),
                    );
                    (p.provider.short_label().into(), pct)
                }
            }
            CompactActivity::AiQuota => {
                if let Some(p) = self.ai_quota.preferred_panel(&cfg.ai_quota_primary) {
                    if let Some(win) = p.preferred_window() {
                        (format!("{:.0}%", win.remaining_percent()), win.label.clone())
                    } else if let Some(fill) = p.effective_quota_fill() {
                        (format!("{:.0}%", (fill * 100.0).clamp(0.0, 100.0)), p.provider.short_label().into())
                    } else {
                        (p.provider.short_label().into(), p.usage_headline.clone())
                    }
                } else {
                    ("AI".into(), "Agent".into())
                }
            }
            CompactActivity::Clock => local_clock_strings(),
            CompactActivity::AppsIdle => ("Apps".into(), "Open".into()),
            CompactActivity::PlayMedia => (
                if media.is_playing { "Play" } else { "Pause" }.into(),
                if media.title.is_empty() {
                    media.app_name.clone()
                } else {
                    media.title.clone()
                },
            ),
            CompactActivity::Countdown => (format_mm_ss(timer.remaining_secs), "Timer".into()),
            CompactActivity::Stopwatch => (format_mm_ss(timer.stopwatch_secs), "Watch".into()),
            CompactActivity::Shelf => (format!("{}", cfg.shelf_items.len()), "Shelf".into()),
            CompactActivity::NetTransfer => ("Net".into(), format_rate(stats.net_down_bps)),
            CompactActivity::Windows(a) => (a.title().into(), "Open".into()),
            CompactActivity::System => (
                format!("{:.0}%", stats.cpu_percent),
                format!("RAM {:.0}%", stats.ram_percent),
            ),
            CompactActivity::Nothing => (String::new(), String::new()),
        };

        let ic_y = if pill.h >= 72.0 {
            pill.y + 10.0
        } else {
            pill.y + (pill.h - icon_sz) * 0.5
        };
        let icon_rect = Rect::new(cx - icon_sz * 0.5, ic_y, icon_sz, icon_sz);
        self.draw_clean_activity_icon(
            r,
            self.compact,
            icon_rect,
            alpha,
            pal,
            cfg,
            album_bmp,
            prev_album_bmp,
            media.thumbnail_id,
        );

        if pill.h < 68.0 {
            return;
        }
        let val_y = ic_y + icon_sz + 7.0;
        r.draw_text(
            &primary_lbl,
            &r.formats.semibold_10_5,
            pill.x + pad_x,
            val_y,
            text_w,
            15.0,
            with_alpha(pal.pill_text_primary, alpha),
            TextAlign::Center,
        );
        if pill.h >= 94.0 {
            if self.compact == CompactActivity::PlayMedia && media.is_playing && text_w >= 24.0 {
                draw_equalizer(
                    r,
                    cx - 8.5,
                    val_y + 20.0,
                    11.0,
                    self.eq_phase,
                    with_alpha(pal.accent_text, alpha),
                );
            } else if !secondary_lbl.is_empty() {
                r.draw_text(
                    &secondary_lbl,
                    &r.formats.regular_9_5,
                    pill.x + pad_x,
                    val_y + 18.0,
                    text_w,
                    14.0,
                    with_alpha(pal.pill_text_secondary, alpha),
                    TextAlign::Center,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_expanded_panel(
        &mut self,
        r: &D2dRenderer,
        px: f32,
        py: f32,
        pw: f32,
        ph: f32,
        alpha: f32,
        controls_in_taskbar: bool,
        pal: &ThemePalette,
        cfg: &AppConfig,
        media: &MediaState,
        lyrics_result: Option<&lyrics::Result>,
        stats: &SystemStats,
        timer: &TimerState,
        activities: &[Option<CompactActivity>],
        album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
    ) {
        let pad = PANEL_INSET;
        let header_h = PANEL_HEADER_HEIGHT;
        let header_y = py + PANEL_HEADER_TOP;
        let body_x = px + pad;
        let body_w = pw - pad * 2.0;

        // Top-right borderless Pin & Settings icon buttons
        let action_btn_sz = 26.0;
        let pin_x = px + pw - pad - action_btn_sz * 2.0 - 4.0;

        // Top-left icon-only scrollable sliding tab bar
        let visible_tabs = self.visible_tabs();
        let tab_w = 26.0;
        let bar_pad = 2.0;
        let content_bar_w = tab_w * visible_tabs.len() as f32 + bar_pad * 2.0;
        let max_bar_w = (pin_x - body_x - 8.0).max(tab_w + bar_pad * 2.0);
        let bar_w = content_bar_w.min(max_bar_w);
        self.tab_bar_max_scroll = (content_bar_w - bar_w).max(0.0);
        let active_idx = visible_tabs
            .iter()
            .position(|t| *t == self.active_tab)
            .unwrap_or(0);
        let target_tab_x = bar_pad + active_idx as f32 * tab_w;
        if target_tab_x < self.tab_bar_scroll + bar_pad {
            self.tab_bar_scroll = (target_tab_x - bar_pad).max(0.0);
        } else if target_tab_x + tab_w > self.tab_bar_scroll + bar_w - bar_pad {
            self.tab_bar_scroll =
                (target_tab_x + tab_w + bar_pad - bar_w).min(self.tab_bar_max_scroll);
        }
        self.tab_bar_scroll = self.tab_bar_scroll.clamp(0.0, self.tab_bar_max_scroll);

        r.fill_rounded_rect(
            body_x,
            header_y,
            bar_w,
            header_h,
            9.0,
            with_alpha(pal.tab_bar_bg, alpha),
        );

        if self.sp_tab_x.value <= 1.0 {
            self.sp_tab_x.snap(target_tab_x);
            self.sp_tab_w.snap(tab_w);
        } else {
            self.sp_tab_x.target = target_tab_x;
            self.sp_tab_w.target = tab_w;
        }
        r.push_clip(
            body_x + bar_pad * 0.5,
            header_y,
            (bar_w - bar_pad).max(1.0),
            header_h,
        );
        r.fill_rounded_rect(
            body_x + self.sp_tab_x.value - self.tab_bar_scroll,
            header_y + bar_pad,
            self.sp_tab_w.value,
            header_h - bar_pad * 2.0,
            7.0,
            with_alpha(pal.tab_active_bg, alpha),
        );

        for (i, tab) in visible_tabs.iter().enumerate() {
            let tr = Rect::new(
                body_x + bar_pad + i as f32 * tab_w - self.tab_bar_scroll,
                header_y + bar_pad,
                tab_w,
                header_h - bar_pad * 2.0,
            );
            let vis_l = tr.x.max(body_x + 1.0);
            let vis_r = (tr.x + tr.w).min(body_x + bar_w - 1.0);
            if vis_r <= vis_l + 2.0 {
                continue;
            }
            let key = format!("tab_{i}");
            let active = *tab == self.active_tab;
            let hovered = self.hovered_key.as_deref() == Some(&key);
            let fg = if active || hovered {
                pal.text_primary
            } else {
                pal.text_secondary
            };
            r.draw_text(
                tab.icon(),
                &r.formats.icon_13,
                tr.x,
                tr.y,
                tr.w,
                tr.h,
                with_alpha(fg, alpha),
                TextAlign::Center,
            );
            let dot_color = match *tab {
                Tab::Shelf if !cfg.shelf_items.is_empty() => Some(pal.accent),
                Tab::AiQuota if self.ai_quota.active_provider().is_some() => Some(pal.success),
                Tab::Apps if self.connected_apps.recording.is_some() => Some(pal.danger),
                Tab::Apps if self.connected_apps.call.is_some()
                    || self.connected_apps.download.is_some()
                    || self.connected_apps.win_process.is_some() =>
                {
                    Some(pal.success)
                }
                _ => None,
            };
            if let Some(dot) = dot_color {
                r.fill_rounded_rect(
                    tr.x + tr.w - 6.0,
                    tr.y + 3.0,
                    4.0,
                    4.0,
                    2.0,
                    with_alpha(dot, alpha),
                );
            }
            self.hit_rects.push(HitRect {
                rect: Rect::new(vis_l, tr.y, vis_r - vis_l, tr.h),
                key,
                action: HitAction::SelectTab(*tab),
            });
        }
        r.pop_clip();

        for (i, (glyph, key, active, action)) in [
            ("\u{E718}", "btn_pin", self.pinned, HitAction::TogglePin),
            ("\u{E713}", "btn_settings", false, HitAction::OpenSettings),
        ]
        .into_iter()
        .enumerate()
        {
            let rect = Rect::new(
                pin_x + i as f32 * (action_btn_sz + 4.0),
                header_y,
                action_btn_sz,
                action_btn_sz,
            );
            self.draw_borderless_icon_btn(r, rect, glyph, key, active, alpha, pal);
            self.hit_rects.push(HitRect {
                rect,
                key: key.into(),
                action,
            });
        }

        let cap_right = pin_x - 6.0;

        // Optional Live Capsule in header center if another enabled tab has a live activity
        let cap_x = body_x + bar_w + 6.0;
        let cap_max_w = cap_right - cap_x;
        if cap_max_w >= 84.0 {
            if let Some(&bg_act) = activities
                .iter()
                .flatten()
                .find(|a| a.tab() != self.active_tab && visible_tabs.contains(&a.tab()))
            {
                let cap_rect = Rect::new(cap_x, header_y + 1.0, cap_max_w, 24.0);
                self.render_header_live_capsule(
                    r,
                    cap_rect,
                    bg_act,
                    alpha,
                    pal,
                    cfg,
                    media,
                    stats,
                    timer,
                    album_bmp,
                    prev_album_bmp,
                );
            }
        }

        // Body content area (380 x 158) with directional Apple spring slide + fade
        let body_y = py + PANEL_BODY_TOP;
        let body_h = (py + ph - PANEL_INSET - body_y).max(60.0);
        let body_alpha = alpha * self.sp_tab_fade.value.clamp(0.0, 1.0);
        let slide_x = self.sp_tab_slide.value;
        r.push_clip(body_x - 2.0, body_y - 2.0, body_w + 4.0, body_h + 4.0);
        r.with_transform(
            1.0,
            1.0,
            slide_x,
            0.0,
            body_x + body_w * 0.5,
            body_y + body_h * 0.5,
            |r| match self.active_tab {
                Tab::Media => self.render_media_tab(
                    r,
                    body_x,
                    body_y,
                    body_w,
                    body_h,
                    body_alpha,
                    controls_in_taskbar,
                    pal,
                    media,
                    lyrics_result,
                    album_bmp,
                    prev_album_bmp,
                ),
                Tab::Shelf => self.render_shelf_tab(
                    r, body_x, body_y, body_w, body_h, body_alpha, pal, cfg, controls_in_taskbar,
                ),
                Tab::System => self.render_system_tab(
                    r, body_x, body_y, body_w, body_h, body_alpha, pal, stats, controls_in_taskbar,
                ),
                Tab::Timer => self.render_timer_tab(
                    r, body_x, body_y, body_w, body_h, body_alpha, pal, timer, controls_in_taskbar,
                ),
                Tab::AiQuota => self.render_ai_quota_tab(
                    r, body_x, body_y, body_w, body_h, body_alpha, pal, cfg, controls_in_taskbar,
                ),
                Tab::Apps => self.render_apps_tab(
                    r, body_x, body_y, body_w, body_h, body_alpha, pal, cfg, controls_in_taskbar,
                ),
            },
        );
        r.pop_clip();

        // Toast overlay
        if let Some((ref msg, _)) = self.toast {
            let tw = (msg.len() as f32 * 6.4 + 26.0).clamp(120.0, pw - 36.0);
            let tx = px + (pw - tw) * 0.5;
            let ty = py + ph - 32.0;
            r.fill_rounded_rect(tx, ty, tw, 24.0, 12.0, with_alpha(pal.panel_bottom, alpha));
            r.stroke_rounded_rect(
                tx,
                ty,
                tw,
                24.0,
                12.0,
                with_alpha(pal.accent, alpha * 0.7),
                1.0,
            );
            r.draw_text(
                msg,
                &r.formats.semibold_10_5,
                tx + 8.0,
                ty,
                tw - 16.0,
                24.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Center,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_header_live_capsule(
        &mut self,
        r: &D2dRenderer,
        rect: Rect,
        activity: CompactActivity,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        media: &MediaState,
        stats: &SystemStats,
        timer: &TimerState,
        album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
    ) {
        let (text, toggle) = match activity {
            CompactActivity::LiveCall => {
                if let Some(ref dcall) = self.connected_apps.discord.call {
                    let label = dcall.channel_label.clone().unwrap_or_else(|| "Discord".into());
                    let tog = dcall.can_control_audio.then_some((
                        if dcall.mic_muted || dcall.deafened {
                            "\u{E74F}"
                        } else {
                            "\u{E720}"
                        },
                        HitAction::DiscordToggleMute,
                    ));
                    (label, tog)
                } else {
                    (
                        self.connected_apps
                            .call
                            .as_ref()
                            .map_or_else(|| "Call active".into(), |c| c.app_name.clone()),
                        None,
                    )
                }
            }
            CompactActivity::LiveRecording => (
                self.connected_apps
                    .recording
                    .as_ref()
                    .map_or_else(|| "Recording".into(), |rec| format!("Rec · {}", rec.app_name)),
                None,
            ),
            CompactActivity::LiveDownload => (
                self.connected_apps
                    .download
                    .as_ref()
                    .map_or_else(|| "Downloading".into(), |dl| dl.file_name.clone()),
                None,
            ),
            CompactActivity::LiveWinProcess => (
                self.connected_apps
                    .win_process
                    .as_ref()
                    .map_or_else(|| "Windows".into(), |p| match p.progress_pct {
                        Some(pct) => format!("{} · {pct}%", p.label),
                        None => p.label.clone(),
                    }),
                None,
            ),
            CompactActivity::LiveAiAgent => {
                let active = self.ai_quota.active_providers();
                let total = self.ai_quota.total_active_agents();
                let label = if active.len() >= 2 {
                    format!("{total} AI active")
                } else if let Some(p) = active.first() {
                    if total >= 2 {
                        format!("{} · {total}", p.provider.short_label())
                    } else {
                        format!("{} · {}", p.provider.short_label(), p.usage_headline)
                    }
                } else {
                    "AI Active".into()
                };
                (label, None)
            }
            CompactActivity::PlayMedia => (
                if media.title.is_empty() {
                    media.app_name.clone()
                } else {
                    media.title.clone()
                },
                (media.can_toggle || media.active)
                    .then_some((playback_glyph(media.is_playing), HitAction::MediaToggle)),
            ),
            CompactActivity::Countdown => (
                format_mm_ss(timer.remaining_secs),
                Some((playback_glyph(timer.running), HitAction::TimerToggle)),
            ),
            CompactActivity::Stopwatch => (
                format_mm_ss(timer.stopwatch_secs),
                Some((playback_glyph(timer.stopwatch_running), HitAction::StopwatchToggle)),
            ),
            CompactActivity::TimerFinished => ("Done!".into(), None),
            CompactActivity::Shelf => (file_count(cfg.shelf_items.len()), None),
            CompactActivity::NetTransfer => (format!("↓ {}", format_rate(stats.net_down_bps)), None),
            CompactActivity::Windows(activity) => (activity.title().into(), None),
            CompactActivity::AiQuota
            | CompactActivity::Clock
            | CompactActivity::AppsIdle
            | CompactActivity::System
            | CompactActivity::Nothing => return,
        };

        let key = format!("hdr_cap_{}", activity.tab().label());
        let hovered = self.hovered_key.as_deref() == Some(&key);
        let fill = if hovered {
            pal.card_hover_fill
        } else {
            pal.tab_bar_bg
        };
        r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 12.0, with_alpha(fill, alpha));

        let ic = Rect::new(rect.x + 4.0, rect.y + 3.0, 18.0, 18.0);
        let speaker = self.connected_apps.discord.call.as_ref()
            .filter(|_| activity == CompactActivity::LiveCall)
            .and_then(|call| call.speakers.first());
        if let Some(speaker) = speaker {
            draw_voice_avatar(r, speaker, ic, alpha, pal);
        } else {
            self.draw_clean_activity_icon(
                r,
                activity,
                ic,
                alpha,
                pal,
                cfg,
                album_bmp,
                prev_album_bmp,
                media.thumbnail_id,
            );
        }

        let right_reserve = if toggle.is_some() { 24.0 } else { 8.0 };
        r.draw_text(
            &text,
            &r.formats.semibold_10_5,
            rect.x + 26.0,
            rect.y,
            (rect.w - 26.0 - right_reserve).max(16.0),
            rect.h,
            with_alpha(pal.text_primary, alpha),
            TextAlign::Left,
        );
        self.hit_rects.push(HitRect {
            rect,
            key,
            action: HitAction::SelectTab(activity.tab()),
        });

        if let Some((glyph, action)) = toggle {
            let btn = Rect::new(rect.x + rect.w - 22.0, rect.y + 2.0, 20.0, 20.0);
            let t_key = format!("hdr_cap_tog_{}", activity.tab().label());
            let t_hov = self.hovered_key.as_deref() == Some(&t_key);
            if t_hov {
                r.fill_rounded_rect(btn.x, btn.y, btn.w, btn.h, 10.0, with_alpha(pal.track_bg, alpha));
            }
            let tog_color = if glyph == "\u{E74F}" {
                pal.danger
            } else if action == HitAction::DiscordToggleMute {
                pal.success
            } else {
                pal.accent_text
            };
            r.draw_text(
                glyph,
                &r.formats.icon_11,
                btn.x,
                btn.y,
                btn.w,
                btn.h,
                with_alpha(tog_color, alpha),
                TextAlign::Center,
            );
            self.hit_rects.push(HitRect {
                rect: btn,
                key: t_key,
                action,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_media_tab(
        &mut self,
        r: &D2dRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        transport_in_taskbar: bool,
        pal: &ThemePalette,
        media: &MediaState,
        lyrics_result: Option<&lyrics::Result>,
        album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
    ) {
        let content_h = if transport_in_taskbar { h } else { h - 42.0 };
        if self.lyrics_open {
            let card_h = content_h;
            let card = Rect::new(x, y, w, card_h);
            let tint = self.lyrics_tint.unwrap_or(pal.accent);
            r.draw_lyric_background(card, tint, self.lyrics_phase, alpha);
            self.render_lyrics(r, card, alpha, tint, media, lyrics_result);

            let btn = Rect::new(x + w - 58.0, y + 7.0, 50.0, 21.0);
            self.draw_lyrics_button(r, btn, "Player", "media_lyrics", alpha);
            self.hit_rects.push(HitRect {
                rect: btn,
                key: "media_lyrics".into(),
                action: HitAction::ToggleLyrics,
            });

            if !transport_in_taskbar {
                let row = Rect::new(x, y + card_h + 6.0, w, TASKBAR_ROW_HEIGHT);
                self.render_transport_row(r, row, alpha, pal, media);
            }
            return;
        }

        // Borderless Apple-minimal media layout directly on the frosted canvas
        let art_sz = if transport_in_taskbar { 92.0 } else { 68.0 };
        let art_x = x + 2.0;
        let art_y = y + 2.0;
        let art_scale = self.sp_art_scale.value.clamp(0.75, 1.12);
        self.draw_flipping_album_art(
            r,
            Rect::new(art_x, art_y, art_sz, art_sz),
            10.0,
            alpha,
            pal,
            media.active,
            album_bmp,
            prev_album_bmp,
            media.thumbnail_id,
            art_scale,
        );

        let info_x = art_x + art_sz + 14.0;
        let info_w = x + w - info_x;

        if media.active {
            let lyr_r = Rect::new(x + w - 56.0, art_y, 56.0, 22.0);
            self.draw_quiet_pill(r, lyr_r, "Lyrics", "media_lyrics", false, alpha, pal);
            self.hit_rects.push(HitRect {
                rect: lyr_r,
                key: "media_lyrics".into(),
                action: HitAction::ToggleLyrics,
            });
        }

        let title = if media.active {
            if media.title.is_empty() { "Unknown Title" } else { &media.title }
        } else {
            "Nothing Playing"
        };
        let artist = if media.active {
            if media.artist.is_empty() { &media.app_name } else { &media.artist }
        } else {
            "Play music in Spotify, Edge, or Chrome"
        };
        let source = if !media.active {
            String::new()
        } else {
            let state = if media.is_playing { "Playing" } else { "Paused" };
            if media.app_name.is_empty() {
                state.into()
            } else {
                format!("{}  ·  {state}", media.app_name)
            }
        };

        let title_w = if media.active { (info_w - 64.0).max(60.0) } else { info_w };
        r.draw_text(
            title,
            &r.formats.bold_15,
            info_x,
            art_y + 2.0,
            title_w,
            21.0,
            with_alpha(pal.text_primary, alpha),
            TextAlign::Left,
        );
        r.draw_text(
            artist,
            &r.formats.body_11_5,
            info_x,
            art_y + 26.0,
            info_w,
            18.0,
            with_alpha(pal.text_secondary, alpha),
            TextAlign::Left,
        );
        if !source.is_empty() {
            r.draw_text(
                &source,
                &r.formats.regular_9_5,
                info_x,
                art_y + 47.0,
                info_w,
                14.0,
                with_alpha(pal.text_muted, alpha),
                TextAlign::Left,
            );
        }

        // Full-width sleek interactive progress bar
        let bar_y = y + if transport_in_taskbar { content_h - 34.0 } else { 83.0 };
        let can_scrub = media.active && media.duration_secs > 0.0;
        let seek_hot = can_scrub
            && (self.media_scrub_active || self.hovered_key.as_deref() == Some("media_seek"));
        let bar_h = if seek_hot { 5.5 } else { 3.5 };
        let draw_bar_y = bar_y + (3.5 - bar_h) * 0.5;
        let bar_r = bar_h * 0.5;
        r.fill_rounded_rect(x, draw_bar_y, w, bar_h, bar_r, with_alpha(pal.track_bg, alpha));
        let ratio = if can_scrub {
            self.media_scrub_ratio
                .filter(|_| self.media_scrub_active)
                .unwrap_or_else(|| {
                    (media.position_secs / media.duration_secs).clamp(0.0, 1.0) as f32
                })
        } else {
            0.0
        };
        if ratio > 0.005 || seek_hot {
            let fill_w = (w * ratio).max(if ratio > 0.005 { 4.0 } else { 0.0 });
            if fill_w > 0.0 {
                r.fill_rounded_rect(
                    x,
                    draw_bar_y,
                    fill_w,
                    bar_h,
                    bar_r,
                    with_alpha(pal.accent, alpha),
                );
            }
        }
        if can_scrub {
            self.media_seek_bar = Some(Rect::new(x, bar_y, w, 5.5));
            self.hit_rects.push(HitRect {
                rect: Rect::new(x, bar_y - 7.0, w, 18.0),
                key: "media_seek".into(),
                action: HitAction::MediaSeek,
            });
            if seek_hot {
                let knob_d = 10.0;
                let knob_r = knob_d * 0.5;
                let knob_cx = (x + w * ratio).clamp(x + knob_r, x + w - knob_r);
                let knob_cy = bar_y + 1.75;
                let knob_alpha = if media.can_seek || self.media_scrub_active {
                    alpha
                } else {
                    alpha * 0.92
                };
                r.fill_rounded_rect(
                    knob_cx - knob_r,
                    knob_cy - knob_r,
                    knob_d,
                    knob_d,
                    knob_r,
                    with_alpha(pal.text_primary, knob_alpha),
                );
                r.stroke_rounded_rect(
                    knob_cx - knob_r + 0.5,
                    knob_cy - knob_r + 0.5,
                    knob_d - 1.0,
                    knob_d - 1.0,
                    knob_r - 0.5,
                    with_alpha(pal.accent, knob_alpha * 0.85),
                    1.2,
                );
            }
        }
        let pos_secs_display = if can_scrub && self.media_scrub_active {
            ((f64::from(ratio)) * media.duration_secs).round().max(0.0) as u32
        } else if media.active {
            media.position_secs.max(0.0) as u32
        } else {
            0
        };
        let pos_s = format_mm_ss(pos_secs_display);
        let dur_s = if media.active {
            format_mm_ss(media.duration_secs as u32)
        } else {
            "0:00".into()
        };
        r.draw_text(
            &pos_s,
            &r.formats.regular_9_5,
            x,
            bar_y + 6.0,
            50.0,
            13.0,
            with_alpha(pal.text_muted, alpha),
            TextAlign::Left,
        );
        r.draw_text(
            &dur_s,
            &r.formats.regular_9_5,
            x + w - 50.0,
            bar_y + 6.0,
            50.0,
            13.0,
            with_alpha(pal.text_muted, alpha),
            TextAlign::Right,
        );

        if !transport_in_taskbar {
            let row = Rect::new(x, y + content_h + 2.0, w, 38.0);
            self.render_transport_row(r, row, alpha, pal, media);
        }
    }

    fn render_transport_row(
        &mut self,
        r: &D2dRenderer,
        row: Rect,
        alpha: f32,
        pal: &ThemePalette,
        media: &MediaState,
    ) {
        if alpha <= 0.04 {
            return;
        }
        let Rect { x, y, w, h } = row;
        let play_sz = (h - 2.0).clamp(30.0, 38.0);
        let side_sz = (play_sz - 6.0).max(26.0);
        let cx = x + w * 0.5;
        let prev_r = Rect::new(cx - play_sz * 0.5 - 14.0 - side_sz, y + (h - side_sz) * 0.5, side_sz, side_sz);
        let play_r = Rect::new(cx - play_sz * 0.5, y + (h - play_sz) * 0.5, play_sz, play_sz);
        let next_r = Rect::new(cx + play_sz * 0.5 + 14.0, y + (h - side_sz) * 0.5, side_sz, side_sz);

        let prev_enabled = media.active || media.can_previous;
        let toggle_enabled = media.active || media.can_toggle;
        let next_enabled = media.active || media.can_next;

        for (rect, icon, key, enabled, action) in [
            (prev_r, "\u{E892}", "media_prev", prev_enabled, HitAction::MediaPrev),
            (
                play_r,
                if media.is_playing { "\u{E769}" } else { "\u{E768}" },
                "media_toggle",
                toggle_enabled,
                HitAction::MediaToggle,
            ),
            (next_r, "\u{E893}", "media_next", next_enabled, HitAction::MediaNext),
        ] {
            let opacity = if enabled { alpha } else { alpha * 0.35 };
            if enabled {
                // A minimal alpha keeps the full button clickable where the panel fades out.
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, rect.w * 0.5, pal.pill_rest_fill);
            }
            self.draw_borderless_circle_btn(
                r,
                rect,
                icon,
                key,
                key == "media_toggle",
                opacity,
                pal,
            );
            if enabled {
                self.hit_rects.push(HitRect {
                    rect,
                    key: key.into(),
                    action,
                });
            }
        }

        if media.is_playing && w >= 160.0 {
            draw_equalizer(
                r,
                x + w - 20.0,
                y + (h - 12.0) * 0.5,
                12.0,
                self.eq_phase,
                with_alpha(pal.accent_text, alpha),
            );
        }
    }

    fn render_lyrics(
        &mut self,
        r: &D2dRenderer,
        card: Rect,
        alpha: f32,
        tint: D2D1_COLOR_F,
        media: &MediaState,
        result: Option<&lyrics::Result>,
    ) {
        let Rect { x, y, w, h } = card;
        let white = rgba(255, 250, 254, 1.0);
        let title = if media.active { &media.title } else { "Lyrics" };
        r.draw_text(
            title,
            &r.formats.semibold_10_5,
            x + 14.0,
            y + 6.0,
            (w - 92.0).max(90.0),
            16.0,
            with_alpha(white, alpha * 0.82),
            TextAlign::Left,
        );

        let data = match result {
            Some(Ok(data)) => data,
            state => {
                let mut button = None;
                let message = if !media.active {
                    "Play a song to see lyrics."
                } else if media.title.trim().is_empty() {
                    "Song title is needed to find lyrics."
                } else if let Some(Err(error)) = state {
                    button = match error {
                        LookupError::RateLimited | LookupError::Unavailable => {
                            Some(("Retry", HitAction::RetryLyrics))
                        }
                        LookupError::NotConfigured | LookupError::AccessDenied => Some((
                            "API setup",
                            HitAction::OpenLyricsLink("https://developers.spicylyrics.org/docs/keys".into()),
                        )),
                        LookupError::NotFound => None,
                    };
                    error.message()
                } else {
                    "Finding lyrics…"
                };
                let label_y = y + h * 0.5 - if button.is_some() { 16.0 } else { 9.0 };
                r.draw_text(
                    message,
                    &r.formats.body_11_5,
                    x + 14.0,
                    label_y,
                    w - 28.0,
                    20.0,
                    with_alpha(white, alpha * 0.88),
                    TextAlign::Center,
                );
                if let Some((label, action)) = button {
                    let rect = Rect::new(x + w * 0.5 - 34.0, label_y + 23.0, 68.0, 21.0);
                    self.draw_lyrics_button(r, rect, label, "lyrics_status_action", alpha);
                    self.hit_rects.push(HitRect {
                        rect,
                        key: "lyrics_status_action".into(),
                        action,
                    });
                }
                return;
            }
        };

        let hint = if data.video_text_only {
            Some("MV lyrics · Scroll to read")
        } else if data.sync == Sync::Static && data.lines.len() > 1 {
            Some("Scroll to read")
        } else {
            None
        };
        let has_footer = hint.is_some() || data.uploader.is_some() || data.maker.is_some();
        let footer_h = if has_footer { 19.0 } else { 7.0 };
        let content = Rect::new(x + 14.0, y + 26.0, w - 28.0, h - 26.0 - footer_h);
        let position = media.position_secs;
        let anchor = active_lyric_index(data, position, self.lyrics_scroll);
        let active = if data.sync == Sync::Static {
            Some(anchor)
        } else {
            data.current_line(position)
        };
        let focus = if self.lyrics_motion.target < 0.0 {
            anchor as f32
        } else {
            self.lyrics_motion.value.clamp(0.0, data.lines.len().saturating_sub(1) as f32)
        };
        let row_h = 22.0;
        let (center, visible) = lyric_window(content, data.lines.len(), focus, row_h);
        r.push_clip(content.x - 4.0, content.y, content.w + 8.0, content.h);
        for i in visible {
            let line = &data.lines[i];
            let distance = i as f32 - focus;
            let baseline = center + distance * row_h;
            let edge = (baseline - content.y).min(content.y + content.h - baseline);
            let edge_alpha = (edge / 10.0).clamp(0.0, 1.0);
            let fade = edge_alpha * (1.0 - ((distance.abs() - 1.0) * 0.21).clamp(0.0, 0.55));
            if fade <= 0.005 {
                continue;
            }
            if i == anchor {
                let area = Rect::new(content.x, baseline - 11.5, content.w, 23.0);
                let lift = (1.0 - distance.abs()).clamp(0.0, 1.0);
                let glow = lerp_color(tint, white, 0.55);
                let ink_alpha = if data.sync == Sync::Static || active == Some(i) {
                    0.91 + lift * 0.09
                } else {
                    0.78
                };
                r.draw_lyric_line(
                    &line.text,
                    area,
                    &r.formats.bold_15,
                    LyricPaint {
                        sweep: if data.sync == Sync::Syllable {
                            line.sweep(position)
                        } else {
                            None
                        },
                        pan: if data.sync == Sync::Static {
                            0.0
                        } else {
                            lyric_pan(line.progress(position))
                        },
                        ink: with_alpha(white, alpha * fade * ink_alpha),
                        pending: with_alpha(white, alpha * fade * 0.57),
                        glow: with_alpha(glow, alpha * fade * (0.09 + lift * 0.12)),
                    },
                );
            } else {
                let area = Rect::new(content.x, baseline - 10.0, content.w, 20.0);
                let muted = if i < anchor { 0.54 } else { 0.68 };
                r.draw_text(
                    &line.text,
                    &r.formats.semibold_13,
                    area.x,
                    area.y,
                    area.w,
                    area.h,
                    with_alpha(white, alpha * fade * muted),
                    TextAlign::Left,
                );
            }
        }
        r.pop_clip();

        let credits_y = y + h - 17.0;
        if let Some(hint) = hint {
            r.draw_text(hint, &r.formats.regular_9_5, x + 14.0, credits_y, 150.0, 15.0,
                with_alpha(white, alpha * 0.70), TextAlign::Left);
        }
        for (i, (role, credit)) in [("Uploader", data.uploader.as_ref()), ("Sync", data.maker.as_ref())]
            .into_iter()
            .enumerate()
        {
            if let Some(credit) = credit {
                let rect = Rect::new(x + w - 232.0 + i as f32 * 112.0, credits_y, 108.0, 16.0);
                let key = format!("lyrics_credit_{i}");
                let fg = if self.hovered_key.as_deref() == Some(&key) {
                    white
                } else {
                    with_alpha(white, 0.78)
                };
                r.draw_text(
                    &format!("{role} · {}", credit.username),
                    &r.formats.semibold_9_5,
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    with_alpha(fg, alpha),
                    TextAlign::Right,
                );
                if let Some(url) = credit.profile_url() {
                    self.hit_rects.push(HitRect {
                        rect,
                        key,
                        action: HitAction::OpenLyricsLink(url.into()),
                    });
                }
            }
        }
    }

    fn draw_lyrics_button(&self, r: &D2dRenderer, rect: Rect, label: &str, key: &str, alpha: f32) {
        let hovered = self.hovered_key.as_deref() == Some(key);
        let pressed = self.pressed_key.as_deref() == Some(key);
        let opacity = if pressed {
            0.25
        } else if hovered {
            0.21
        } else {
            0.13
        };
        self.draw_pill_button(
            r, rect, label, key, alpha,
            rgba(255, 250, 254, opacity), rgba(255, 250, 254, 1.0),
        );
    }

    fn render_shelf_tab(
        &mut self,
        r: &D2dRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        controls_in_taskbar: bool,
    ) {
        if cfg.shelf_items.is_empty() && self.shelf_departures.is_empty() {
            return;
        }

        let header = if controls_in_taskbar { 0.0 } else { 28.0 };
        if !controls_in_taskbar && !cfg.shelf_items.is_empty() {
            self.render_shelf_toolbar(r, Rect::new(x, y, w, 24.0), alpha, pal, cfg.shelf_items.len());
        }
        let view = Rect::new(x, y + header, w, (h - header).max(1.0));
        self.shelf_view = Some(view);
        let max_scroll = file_grid_max_scroll(cfg.shelf_items.len(), view.h);
        self.shelf_scroll = self.shelf_scroll.clamp(0.0, max_scroll);
        let now = Instant::now();
        r.push_clip(view.x, view.y, view.w, view.h);
        for (index, item) in cfg.shelf_items.iter().enumerate() {
            if self.shelf_outbound.as_deref() == Some(item.id.as_str()) {
                continue;
            }
            let Some((card, hit)) = file_grid_tile(view, index, self.shelf_scroll) else { continue };
            let prefix = format!("shelf_tile_{}_", item.id);
            let hovered = self.hovered_key.as_deref().is_some_and(|key| key.starts_with(&prefix));
            let dragging = self.tile_drag.as_ref().is_some_and(|drag| drag.started && drag.file.id == item.id);
            let slot_alpha = if dragging { alpha * 0.25 } else { alpha };
            let enter = self.shelf_arrivals.iter().find(|arrival| arrival.id == item.id);
            if let Some(arrival) = enter {
                let progress = arrival.progress(now);
                let remaining = 1.0 - progress;
                let spring = 1.0 - 2.4 * remaining.powi(3) + 1.4 * remaining.powi(2);
                let scale = 0.76 + 0.24 * spring;
                let rise = 12.0 * remaining.powi(2);
                let opacity = slot_alpha * (progress * 2.2).min(1.0);
                r.with_transform(scale, scale, 0.0, rise, card.x + card.w * 0.5, card.y + card.h * 0.5,
                    |r| draw_shelf_tile(r, card, item, hovered && !dragging, false, opacity, pal));
            } else {
                draw_shelf_tile(r, card, item, hovered && !dragging, false, slot_alpha, pal);
            }
            self.hit_rects.push(HitRect {
                rect: hit,
                key: prefix.clone(),
                action: HitAction::ShelfTile(FileTile { id: item.id.clone(), path: item.path.clone() }),
            });
            if hovered && !self.tile_drag.as_ref().is_some_and(|drag| drag.started)
                && enter.is_none() && card.y >= view.y && card.y + 21.0 <= hit.y + hit.h
            {
                self.draw_file_grid_actions(r, card, &prefix, [
                    ("\u{E711}", HitAction::ShelfRemoveItem(index)),
                    ("\u{E8B7}", HitAction::ShelfRevealItem(index)),
                    ("\u{E8C8}", HitAction::ShelfCopyItem(index)),
                ], alpha, pal);
            }
        }
        for departure in &self.shelf_departures {
            let progress = departure.progress(now);
            let travel = 1.0 - (1.0 - progress).powi(2);
            let scale = 1.0 - 0.30 * travel;
            let card = departure.card;
            let (dx, dy) = departure.offset;
            r.with_transform(scale, scale, dx * travel, dy * travel, card.x + card.w * 0.5, card.y + card.h * 0.5,
                |r| draw_shelf_tile(r, card, &departure.item, false, false, alpha * (1.0 - travel), pal));
        }
        r.pop_clip();
        if self.tile_drag.as_ref().is_some_and(|drag| drag.started) {
            self.draw_file_grid_trash(r, Rect::new(x, y, w, h), alpha, pal);
            if let Some(drag) = self.tile_drag.as_ref() {
                if let Some(item) = cfg.shelf_items.iter().find(|item| item.id == drag.file.id) {
                    let (cw, ch) = drag.card_size;
                    let floating = Rect::new(
                        drag.cursor.0 - drag.grab_offset.0,
                        drag.cursor.1 - drag.grab_offset.1,
                        cw,
                        ch,
                    );
                    let scale = if self.tile_trash_hot { 0.86 } else { 1.04 };
                    let cx = floating.x + floating.w * 0.5;
                    let cy = floating.y + floating.h * 0.5;
                    r.with_transform(scale, scale, 0.0, 0.0, cx, cy, |r| {
                        r.fill_rounded_rect(
                            floating.x + 1.0,
                            floating.y + 3.0,
                            floating.w,
                            floating.h,
                            9.0,
                            rgba(0, 0, 0, 0.22 * alpha),
                        );
                        let card_bg = lerp_color(pal.panel_bottom, pal.card_hover_fill, 0.45);
                        r.fill_rounded_rect(
                            floating.x,
                            floating.y,
                            floating.w,
                            floating.h,
                            9.0,
                            with_alpha(card_bg, alpha * 0.96),
                        );
                        let border = if self.tile_trash_hot { pal.danger } else { pal.accent };
                        r.stroke_rounded_rect(
                            floating.x + 0.5,
                            floating.y + 0.5,
                            floating.w - 1.0,
                            floating.h - 1.0,
                            9.0,
                            with_alpha(border, alpha),
                            1.5,
                        );
                        draw_file_grid_preview(r, file_grid_icon(floating), &item.path, alpha, pal);
                        let name_height = if item.exists { 29.0 } else { 14.0 };
                        r.draw_text(
                            &item.name,
                            &r.formats.file_name,
                            floating.x + 3.0,
                            floating.y + 45.0,
                            floating.w - 6.0,
                            name_height,
                            with_alpha(pal.text_primary, alpha),
                            TextAlign::Center,
                        );
                    });
                }
            }
        }
    }

    fn draw_empty_shelf(&mut self, r: &D2dRenderer, area: Rect, alpha: f32, pal: &ThemePalette) {
        let hovered = self.hovered_key.as_deref() == Some("shelf_add");
        let fill = if self.is_dragging {
            pal.accent_soft
        } else if hovered {
            pal.card_hover_fill
        } else {
            pal.card_fill
        };
        r.fill_rounded_rect(area.x, area.y, area.w, area.h, 9.0, with_alpha(fill, alpha));
        if self.is_dragging {
            r.stroke_rounded_rect(area.x + 0.5, area.y + 0.5, area.w - 1.0, area.h - 1.0,
                9.0, with_alpha(pal.accent, alpha), 1.0);
        }
        let icon_h = 26.0;
        let gap = 4.0;
        let label_h = 18.0;
        let prompt_y = area.y + (area.h - icon_h - gap - label_h) * 0.5;
        r.draw_text("\u{E896}", &r.formats.icon_22, area.x, prompt_y, area.w, icon_h,
            with_alpha(pal.accent_text, alpha), TextAlign::Center);
        let label = if self.is_dragging { "Drop files here" } else { "Drop files, Ctrl+V screenshot, or browse…" };
        r.draw_text(label, &r.formats.semibold_11_5, area.x + 4.0, prompt_y + icon_h + gap, area.w - 8.0, label_h,
            with_alpha(pal.text_primary, alpha), TextAlign::Center);
        self.hit_rects.push(HitRect { rect: area, key: "shelf_add".into(), action: HitAction::ShelfAdd });
        if !self.is_dragging && area.w >= 140.0 && area.h >= 64.0 {
            let snip = Rect::new(area.x + area.w - 66.0, area.y + area.h - 30.0, 58.0, 22.0);
            self.draw_action_pill(
                r,
                snip,
                ("Snip", "shelf_empty_snip", HitAction::ShelfScreenshot),
                false,
                alpha,
                pal,
            );
        }
    }

    fn render_shelf_toolbar(&mut self, r: &D2dRenderer, row: Rect, alpha: f32, pal: &ThemePalette, count: usize) {
        let height = row.h.min(26.0);
        let y = row.y + (row.h - height) * 0.5;
        let show_count = row.w >= 264.0;
        let buttons: &[(&str, &str, HitAction, bool, f32)] = if row.w >= 210.0 {
            &[
                ("\u{E722}", "shelf_snip", HitAction::ShelfScreenshot, false, 24.0),
                ("Paste", "shelf_paste", HitAction::ShelfPaste, false, 40.0),
                ("+", "shelf_add", HitAction::ShelfAdd, true, 24.0),
                ("Copy All", "shelf_copy_all", HitAction::ShelfCopyAll, false, 52.0),
                ("Clear", "shelf_clear", HitAction::ShelfClear, false, 38.0),
            ]
        } else if row.w >= 164.0 {
            &[
                ("\u{E722}", "shelf_snip", HitAction::ShelfScreenshot, false, 24.0),
                ("\u{E77F}", "shelf_paste", HitAction::ShelfPaste, false, 24.0),
                ("+", "shelf_add", HitAction::ShelfAdd, true, 22.0),
                ("Copy", "shelf_copy_all", HitAction::ShelfCopyAll, false, 38.0),
                ("Clear", "shelf_clear", HitAction::ShelfClear, false, 36.0),
            ]
        } else {
            &[
                ("\u{E722}", "shelf_snip", HitAction::ShelfScreenshot, false, 26.0),
                ("\u{E77F}", "shelf_paste", HitAction::ShelfPaste, false, 26.0),
                ("+", "shelf_add", HitAction::ShelfAdd, true, 24.0),
                ("Copy", "shelf_copy_all", HitAction::ShelfCopyAll, false, 38.0),
            ]
        };
        let gap = 4.0;
        let buttons_w: f32 = buttons.iter().map(|b| b.4).sum::<f32>()
            + gap * (buttons.len().saturating_sub(1) as f32);
        let count_w = if show_count { 46.0 } else { 0.0 };
        let total_w = buttons_w + count_w;
        let mut cursor_x = row.x + (row.w - total_w) * 0.5;
        if show_count {
            r.draw_text(
                &file_count(count),
                &r.formats.regular_10_5,
                cursor_x,
                y,
                42.0,
                height,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Left,
            );
            cursor_x += count_w;
        }
        for &(label, key, ref action, primary, width) in buttons {
            self.draw_action_pill(
                r,
                Rect::new(cursor_x, y, width, height),
                (label, key, action.clone()),
                primary,
                alpha,
                pal,
            );
            cursor_x += width + gap;
        }
    }

    fn draw_file_grid_actions(
        &mut self,
        r: &D2dRenderer,
        card: Rect,
        prefix: &str,
        actions: impl IntoIterator<Item = (&'static str, HitAction)>,
        alpha: f32,
        pal: &ThemePalette,
    ) {
        for (slot, (glyph, action)) in actions.into_iter().enumerate() {
            let button = Rect::new(card.x + card.w - 21.0 - slot as f32 * 21.0,
                card.y + 2.0, 19.0, 19.0);
            let key = format!("{prefix}{slot}");
            let hovered = self.hovered_key.as_deref() == Some(key.as_str());
            let fill = if hovered { pal.tab_active_bg } else { pal.card_hover_fill };
            r.fill_rounded_rect(button.x, button.y, button.w, button.h, 5.0, with_alpha(fill, alpha));
            r.draw_text(glyph, &r.formats.icon_11, button.x, button.y, button.w, button.h,
                with_alpha(pal.text_secondary, alpha), TextAlign::Center);
            self.hit_rects.push(HitRect { rect: button, key, action });
        }
    }

    fn draw_file_grid_trash(&mut self, r: &D2dRenderer, body: Rect, alpha: f32, pal: &ThemePalette) {
        let trash = Rect::new(body.x, body.y + body.h - 32.0, body.w, 31.0);
        let tint = if self.tile_trash_hot { pal.danger } else { pal.text_secondary };
        r.fill_rounded_rect(trash.x, trash.y, trash.w, trash.h, 9.0, with_alpha(pal.panel_bottom, alpha));
        if self.tile_trash_hot {
            r.fill_rounded_rect(trash.x, trash.y, trash.w, trash.h, 9.0, with_alpha(pal.danger_bg, alpha));
        }
        r.stroke_rounded_rect(trash.x + 0.5, trash.y + 0.5, trash.w - 1.0, trash.h - 1.0,
            9.0, with_alpha(if self.tile_trash_hot { tint } else { pal.card_border }, alpha), 1.0);
        r.draw_text("\u{E74D}", &r.formats.icon_16, trash.x, trash.y, trash.w, trash.h,
            with_alpha(tint, alpha), TextAlign::Center);
        self.tile_trash = Some(trash);
    }



    fn render_system_tab(
        &self,
        r: &D2dRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        pal: &ThemePalette,
        stats: &SystemStats,
        controls_in_taskbar: bool,
    ) {
        let gap = 8.0;
        let col_w = (w - gap) * 0.5;
        let top_h = (h - gap) * 0.54;
        let bot_h = h - gap - top_h;
        let rx = x + col_w + gap;
        let by = y + top_h + gap;

        // CPU Sparkline tile (borderless tonal fill)
        r.fill_rounded_rect(x, y, col_w, top_h, 10.0, with_alpha(pal.card_fill, alpha));
        r.draw_text("CPU", &r.formats.semibold_10_5, x + 12.0, y + 8.0, 60.0, 16.0, with_alpha(pal.text_secondary, alpha), TextAlign::Left);
        r.draw_text(&format!("{:.0}%", stats.cpu_percent), &r.formats.bold_15, x + col_w - 72.0, y + 7.0, 60.0, 18.0, with_alpha(pal.text_primary, alpha), TextAlign::Right);
        r.draw_sparkline(
            x + 12.0,
            y + 29.0,
            col_w - 24.0,
            top_h - 36.0,
            &stats.cpu_history,
            with_alpha(pal.accent, alpha),
            with_alpha(pal.accent_soft, alpha),
        );

        // Memory tile
        r.fill_rounded_rect(rx, y, col_w, top_h, 10.0, with_alpha(pal.card_fill, alpha));
        r.draw_text("Memory", &r.formats.semibold_10_5, rx + 12.0, y + 8.0, 70.0, 16.0, with_alpha(pal.text_secondary, alpha), TextAlign::Left);
        r.draw_text(&format!("{:.0}%", stats.ram_percent), &r.formats.bold_15, rx + col_w - 64.0, y + 7.0, 52.0, 18.0, with_alpha(pal.text_primary, alpha), TextAlign::Right);
        r.draw_text(
            &format!("{:.1} / {:.1} GB", stats.ram_used_gb, stats.ram_total_gb),
            &r.formats.regular_10_5,
            rx + 12.0,
            y + 33.0,
            col_w - 24.0,
            16.0,
            with_alpha(pal.text_muted, alpha),
            TextAlign::Left,
        );
        let mem_bar_w = col_w - 24.0;
        let mem_ratio = (stats.ram_percent / 100.0).clamp(0.0, 1.0);
        r.fill_rounded_rect(rx + 12.0, y + 56.0, mem_bar_w, 5.0, 2.5, with_alpha(pal.track_bg, alpha));
        if mem_ratio > 0.01 {
            r.fill_rounded_rect(rx + 12.0, y + 56.0, (mem_bar_w * mem_ratio).max(5.0), 5.0, 2.5, with_alpha(pal.accent, alpha));
        }

        // Network tile + live sparkline
        let net_w = w;
        r.fill_rounded_rect(x, by, net_w, bot_h, 10.0, with_alpha(pal.card_fill, alpha));
        r.draw_text("Network", &r.formats.semibold_10_5, x + 12.0, by + 6.0, 80.0, 14.0, with_alpha(pal.text_secondary, alpha), TextAlign::Left);
        if !controls_in_taskbar {
            self.render_network_rates(r, Rect::new(x + 96.0, by + 4.0, net_w - 112.0, 20.0), alpha, pal, stats);
        }
        r.draw_sparkline(
            x + 12.0,
            by + 28.0,
            net_w - 24.0,
            (bot_h - 37.0).max(12.0),
            &stats.net_history,
            with_alpha(pal.accent, alpha),
            with_alpha(pal.accent_soft, alpha),
        );

    }

    fn render_network_rates(&self, r: &D2dRenderer, row: Rect, alpha: f32, pal: &ThemePalette, stats: &SystemStats) {
        let width = row.w.min(174.0);
        let x = row.x + (row.w - width) * 0.5;
        for (i, (arrow, rate)) in [("↓", stats.net_down_bps), ("↑", stats.net_up_bps)].into_iter().enumerate() {
            let color = if i == 0 { pal.accent_text } else { pal.text_primary };
            r.draw_text(&format!("{arrow} {}", format_rate(rate)), &r.formats.semibold_10_5,
                x + i as f32 * width * 0.5, row.y, width * 0.5, row.h,
                with_alpha(color, alpha), TextAlign::Center);
        }
    }

    fn render_timer_tab(
        &mut self,
        r: &D2dRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        pal: &ThemePalette,
        timer: &TimerState,
        controls_in_taskbar: bool,
    ) {
        let ring_cx = x + 68.0;
        let ring_cy = y + h * 0.5;
        if timer.stopwatch_mode {
            let ratio = (timer.stopwatch_secs % 60) as f32 / 60.0;
            r.draw_arc(
                ring_cx,
                ring_cy,
                46.0,
                ratio,
                5.0,
                with_alpha(pal.track_bg, alpha),
                with_alpha(pal.accent, alpha),
            );
            r.draw_text(
                &format_mm_ss(timer.stopwatch_secs),
                &r.formats.bold_21,
                ring_cx - 42.0,
                ring_cy - 18.0,
                84.0,
                24.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Center,
            );
            let sub = if let Some(lap) = timer.last_lap_secs {
                format!("Lap {}", format_mm_ss(lap))
            } else if timer.stopwatch_running {
                "Running".into()
            } else {
                "Stopwatch".into()
            };
            r.draw_text(
                &sub,
                &r.formats.regular_9_5,
                ring_cx - 40.0,
                ring_cy + 8.0,
                80.0,
                14.0,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Center,
            );
        } else {
            let ratio = if timer.total_secs > 0 {
                timer.remaining_secs as f32 / timer.total_secs as f32
            } else {
                0.0
            };
            r.draw_arc(
                ring_cx,
                ring_cy,
                46.0,
                ratio,
                5.0,
                with_alpha(pal.track_bg, alpha),
                with_alpha(pal.amber, alpha),
            );
            r.draw_text(
                &format_mm_ss(timer.remaining_secs),
                &r.formats.bold_21,
                ring_cx - 42.0,
                ring_cy - 18.0,
                84.0,
                24.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Center,
            );
            let t_mode = if timer.finished { "Done!" } else { &timer.mode };
            r.draw_text(
                t_mode,
                &r.formats.regular_9_5,
                ring_cx - 40.0,
                ring_cy + 8.0,
                80.0,
                14.0,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Center,
            );
        }

        // Right controls column with Focus | Stopwatch mode switcher
        let rx = x + 144.0;
        let rw = w - 144.0;
        let r_focus = Rect::new(rx + rw - 116.0, y + 6.0, 48.0, 22.0);
        let r_watch = Rect::new(rx + rw - 64.0, y + 6.0, 64.0, 22.0);
        self.draw_quiet_pill(r, r_focus, "Focus", "tm_m_foc", !timer.stopwatch_mode, alpha, pal);
        self.draw_quiet_pill(r, r_watch, "Stopwatch", "tm_m_sw", timer.stopwatch_mode, alpha, pal);
        self.hit_rects.push(HitRect {
            rect: r_focus,
            key: "tm_m_foc".into(),
            action: HitAction::TimerMode(false),
        });
        self.hit_rects.push(HitRect {
            rect: r_watch,
            key: "tm_m_sw".into(),
            action: HitAction::TimerMode(true),
        });

        if timer.stopwatch_mode {
            let lap_info = match timer.last_lap_secs {
                Some(lap) => format!("Last recorded lap  ·  {}", format_mm_ss(lap)),
                None => "Count up freely or mark split laps".into(),
            };
            r.draw_text(
                &lap_info,
                &r.formats.regular_10_5,
                rx,
                y + 44.0,
                rw,
                18.0,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Left,
            );

            if !controls_in_taskbar {
                self.render_timer_controls(r, Rect::new(rx, y + 78.0, rw, 28.0), alpha, pal, timer);
            }
            return;
        }

        let presets: [(u32, &str); 4] = [
            (5, "Break"),
            (15, "Sprint"),
            (25, "Pomodoro"),
            (45, "Deep Work"),
        ];
        let p_gap = 6.0;
        let pw = (rw - p_gap * 3.0) / 4.0;
        let py_presets = y + 40.0;
        for (i, (mins, mode)) in presets.iter().enumerate() {
            let pr = Rect::new(rx + i as f32 * (pw + p_gap), py_presets, pw, 26.0);
            let k = format!("tm_p_{i}");
            let active = timer.total_secs == mins * 60;
            self.draw_quiet_pill(r, pr, &format!("{mins}m"), &k, active, alpha, pal);
            self.hit_rects.push(HitRect {
                rect: pr,
                key: k,
                action: HitAction::TimerPreset(*mins, mode),
            });
        }

        let py_ctrls = y + 78.0;
        let r_m5 = Rect::new(rx, py_ctrls, 42.0, 28.0);
        let r_p5 = Rect::new(r_m5.x + 48.0, py_ctrls, 42.0, 28.0);
        self.draw_action_pill(r, r_m5, ("-5m", "tm_m5", HitAction::TimerDelta(-5)), false, alpha, pal);
        self.draw_action_pill(r, r_p5, ("+5m", "tm_p5", HitAction::TimerDelta(5)), false, alpha, pal);
        if !controls_in_taskbar {
            self.render_timer_controls(r, Rect::new(rx + 96.0, y + 78.0, rw - 96.0, 28.0), alpha, pal, timer);
        }
    }

    fn render_timer_controls(
        &mut self, r: &D2dRenderer, row: Rect, alpha: f32, pal: &ThemePalette, timer: &TimerState,
    ) {
        let h = row.h.min(27.0);
        let y = row.y + (row.h - h) * 0.5;
        let width = if timer.stopwatch_mode { 118.0 } else { 96.0 };
        let x = row.x + (row.w - width) * 0.5;
        let (start, reset, toggle_w) = if timer.stopwatch_mode {
            self.draw_action_pill(r, Rect::new(x + 53.0, y, 33.0, h),
                ("Lap", "sw_lap", HitAction::StopwatchLap), false, alpha, pal);
            ((if timer.stopwatch_running { "Pause" } else { "Start" }, "sw_toggle", HitAction::StopwatchToggle),
                ("tm_reset", HitAction::StopwatchReset), 49.0)
        } else {
            let label = if timer.running { "Pause" } else if timer.finished { "Restart" } else { "Start" };
            ((label, "tm_toggle", HitAction::TimerToggle), ("tm_reset", HitAction::TimerReset), 66.0)
        };
        self.draw_action_pill(r, Rect::new(x, y, toggle_w, h), start, true, alpha, pal);
        let reset_rect = Rect::new(x + width - 26.0, y, 26.0, h);
        r.fill_rounded_rect(reset_rect.x, y, reset_rect.w, h, 7.0, with_alpha(pal.card_fill, alpha));
        self.draw_borderless_icon_btn(r, reset_rect, "\u{E72C}", reset.0, false, alpha, pal);
        self.hit_rects.push(HitRect { rect: reset_rect, key: reset.0.into(), action: reset.1 });
    }

    fn render_shortcut_actions(&mut self, r: &D2dRenderer, row: Rect, alpha: f32, pal: &ThemePalette) {
        if let Some(dcall) = self.connected_apps.discord.call.clone() {
            let is_web = self.connected_apps.discord.is_web;
            let btns: Vec<(&str, &str, HitAction, bool, bool)> = if is_web {
                vec![
                    (
                        if dcall.mic_muted { "Muted" } else { "Mute" },
                        "tb_discord_mute",
                        HitAction::DiscordToggleMute,
                        dcall.mic_muted,
                        dcall.can_control_audio,
                    ),
                    ("Discord", "tb_discord_open", HitAction::OpenDiscord, false, true),
                ]
            } else {
                vec![
                    (
                        if dcall.mic_muted { "Muted" } else { "Mute" },
                        "tb_discord_mute",
                        HitAction::DiscordToggleMute,
                        dcall.mic_muted,
                        dcall.can_control_audio,
                    ),
                    (
                        if dcall.deafened { "Deaf" } else { "Deafen" },
                        "tb_discord_deaf",
                        HitAction::DiscordToggleDeafen,
                        dcall.deafened,
                        dcall.can_control_audio,
                    ),
                    ("Discord", "tb_discord_open", HitAction::OpenDiscord, false, true),
                ]
            };
            let n = btns.len() as f32;
            let gap = 4.0;
            let width = (row.w - 4.0).min(if is_web { 164.0 } else { 228.0 });
            let button_w = ((width - gap * (n - 1.0)) / n).max(34.0);
            let height = row.h.min(26.0);
            let x = row.x + (row.w - width) * 0.5;
            let y = row.y + (row.h - height) * 0.5;
            for (i, (label, key, action, danger_active, enabled)) in btns.into_iter().enumerate() {
                let rect = Rect::new(x + i as f32 * (button_w + gap), y, button_w, height);
                if danger_active {
                    let hov = self.hovered_key.as_deref() == Some(key);
                    let fill = if hov { pal.danger } else { pal.danger_bg };
                    let fg = if hov { pal.play_btn_fg } else { pal.danger };
                    r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 7.0, with_alpha(fill, alpha));
                    r.draw_text(
                        label,
                        &r.formats.semibold_10_5,
                        rect.x + 2.0,
                        rect.y,
                        rect.w - 4.0,
                        rect.h,
                        with_alpha(fg, alpha),
                        TextAlign::Center,
                    );
                    if enabled {
                        self.hit_rects.push(HitRect {
                            rect,
                            key: key.into(),
                            action,
                        });
                    }
                } else {
                    self.draw_quiet_pill(r, rect, label, key, false, if enabled { alpha } else { alpha * 0.55 }, pal);
                    if enabled {
                        self.hit_rects.push(HitRect {
                            rect,
                            key: key.into(),
                            action,
                        });
                    }
                }
            }
            return;
        }
        let width = (row.w - 4.0).min(162.0);
        let button_w = (width - 4.0) * 0.5;
        let height = row.h.min(26.0);
        let x = row.x + (row.w - width) * 0.5;
        let y = row.y + (row.h - height) * 0.5;
        for (i, (label, key, action)) in [
            ("Add App", "app_add_f", HitAction::AppAddFile),
            ("Add Folder", "app_add_d", HitAction::AppAddFolder),
        ].into_iter().enumerate() {
            let rect = Rect::new(x + i as f32 * (button_w + 4.0), y, button_w, height);
            self.draw_action_pill(r, rect, (label, key, action), false, alpha, pal);
        }
    }

    fn render_ai_quota_taskbar_row(
        &mut self,
        r: &D2dRenderer,
        row: Rect,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
    ) {
        let panel_list = self.ai_quota.panel_providers();
        if panel_list.is_empty() {
            return;
        }
        let refresh_w = 58.0;
        let summary_w = (row.w - refresh_w - 6.0).max(0.0);
        if summary_w >= 48.0 {
            let total = self.ai_quota.total_active_agents();
            let active = self.ai_quota.active_providers();
            let label = if total >= 2 {
                let names: Vec<&str> = active.iter().map(|p| p.provider.short_label()).collect();
                format!("{total} agents · {}", names.join("+"))
            } else if let Some(focus) = self.ai_quota.preferred_panel(&cfg.ai_quota_primary) {
                let head = focus.preferred_window().map_or_else(
                    || focus.usage_headline.clone(),
                    |w| format!("{:.0}% left · {}", w.remaining_percent(), w.label),
                );
                if panel_list.len() > 1 {
                    format!("{} · {head} · {} AI", focus.provider.short_label(), panel_list.len())
                } else {
                    format!("{} · {head}", focus.provider.short_label())
                }
            } else {
                String::new()
            };
            r.draw_text(
                &label,
                &r.formats.semibold_10_5,
                row.x,
                row.y,
                summary_w,
                row.h,
                with_alpha(pal.pill_text_primary, alpha),
                TextAlign::Left,
            );
        }
        let btn_h = row.h.min(24.0);
        let btn_y = row.y + (row.h - btn_h) * 0.5;
        let btn_x = if summary_w >= 48.0 {
            row.x + row.w - refresh_w
        } else {
            row.x + (row.w - refresh_w) * 0.5
        };
        let rect = Rect::new(btn_x, btn_y, refresh_w.min(row.w), btn_h);
        self.draw_action_pill(r, rect, ("Refresh", "ai_refresh", HitAction::RefreshAiQuota), false, alpha, pal);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ai_quota_tab(
        &mut self,
        r: &D2dRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        controls_in_taskbar: bool,
    ) {
        let detected = self.ai_quota.panel_providers();
        if detected.is_empty() {
            return;
        }
        let count = detected.len();
        let gap = 6.0;
        let footer_h = if controls_in_taskbar { 0.0 } else { 26.0 };
        let cards_h = (h - if footer_h > 0.0 { footer_h + 6.0 } else { 0.0 }).max(48.0);
        let card_h = match count {
            1 => cards_h.min(72.0),
            2 => ((cards_h - gap) / 2.0).min(64.0),
            3 => ((cards_h - gap * 2.0) / 3.0).min(49.0),
            _ => 46.0,
        };
        let total_h = count as f32 * card_h + (count - 1) as f32 * gap;
        self.ai_view_height = cards_h;
        let max_scroll = (total_h - cards_h).max(0.0);
        self.ai_scroll = if max_scroll > 0.5 {
            self.ai_scroll.clamp(0.0, max_scroll)
        } else {
            0.0
        };
        let list_w = if max_scroll > 0.5 { (w - 6.0).max(40.0) } else { w };

        r.push_clip(x, y, w, cards_h);
        for (i, item) in detected.into_iter().enumerate() {
            let cy = y + i as f32 * (card_h + gap) - self.ai_scroll;
            if cy + card_h < y || cy > y + cards_h {
                continue;
            }
            let card = Rect::new(x, cy, list_w, card_h);
            let key = format!("ai_card_{}", item.provider.config_key());
            let hovered = self.hovered_key.as_deref() == Some(key.as_str());
            let focused = cfg.ai_quota_primary == item.provider.config_key();
            let fill = if hovered {
                pal.card_hover_fill
            } else if focused {
                pal.accent_soft
            } else {
                pal.card_fill
            };
            r.fill_rounded_rect(card.x, card.y, card.w, card.h, 9.0, with_alpha(fill, alpha));
            if hovered || focused {
                r.stroke_rounded_rect(
                    card.x + 0.5,
                    card.y + 0.5,
                    card.w - 1.0,
                    card.h - 1.0,
                    8.5,
                    with_alpha(if focused { pal.accent } else { pal.card_border }, alpha * 0.7),
                    1.0,
                );
            }

            let (glyph, icon_tint) = match item.provider {
                AiProvider::Codex => ("\u{E756}", pal.accent_text),
                AiProvider::Antigravity => ("\u{E99A}", pal.accent_text),
                AiProvider::Claude => ("\u{E8BD}", pal.accent_text),
                AiProvider::ChatGpt => ("\u{E8F2}", pal.accent_text),
                AiProvider::Gemini => ("\u{E734}", pal.accent_text),
                AiProvider::Grok => ("\u{E945}", pal.accent_text),
                AiProvider::DeepSeek => ("\u{E721}", pal.accent_text),
                AiProvider::Cursor => ("\u{E70F}", pal.accent_text),
                AiProvider::Copilot => ("\u{E943}", pal.accent_text),
            };
            let ic_box = Rect::new(card.x + 8.0, card.y + (card_h - 24.0) * 0.5, 24.0, 24.0);
            let sources = ai_provider_icon_sources(item.provider, &self.connected_apps);
            let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
            if !r.draw_app_icon_any(&refs, ic_box, alpha) {
                r.fill_rounded_rect(ic_box.x, ic_box.y, ic_box.w, ic_box.h, 7.0, with_alpha(pal.accent_soft, alpha));
                r.draw_text(
                    glyph,
                    &r.formats.icon_13,
                    ic_box.x,
                    ic_box.y,
                    ic_box.w,
                    ic_box.h,
                    with_alpha(if item.active { pal.success } else { icon_tint }, alpha),
                    TextAlign::Center,
                );
            }

            let tx = ic_box.x + ic_box.w + 9.0;
            let right_w = 112.0;
            let title_w = (card.x + card.w - right_w - tx - 14.0).max(60.0);
            let name_w = (item.provider.label().chars().count() as f32 * 6.8 + 6.0).clamp(42.0, 84.0);
            let top_pad = ((card_h - 42.0) * 0.4).clamp(5.0, 14.0);
            r.draw_text(
                item.provider.label(),
                &r.formats.semibold_11_5,
                tx,
                card.y + top_pad,
                name_w,
                16.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Left,
            );

            let badge_owned;
            let badge = if item.active_sessions >= 2 {
                badge_owned = format!("{} agents", item.active_sessions);
                Some((badge_owned.as_str(), pal.success))
            } else if item.active {
                Some(("Active", pal.success))
            } else if item.window_open {
                Some(("Open", pal.success))
            } else if let Some(ref plan) = item.plan {
                Some((plan.as_str(), pal.text_secondary))
            } else {
                None
            };
            if let Some((badge_text, badge_color)) = badge {
                let bx = tx + name_w + 4.0;
                let bw = (title_w - name_w - 4.0).min(68.0);
                if bw >= 28.0 {
                    r.fill_rounded_rect(bx, card.y + top_pad + 1.5, bw, 13.0, 4.0, with_alpha(pal.tab_bar_bg, alpha));
                    r.draw_text(
                        badge_text,
                        &r.formats.regular_9_5,
                        bx + 2.0,
                        card.y + top_pad + 1.5,
                        bw - 4.0,
                        13.0,
                        with_alpha(badge_color, alpha),
                        TextAlign::Center,
                    );
                }
            }

            let fill_val = item.effective_quota_fill();
            let val_color = match fill_val {
                Some(f) if f <= 0.10 => pal.danger,
                Some(f) if f <= 0.25 => pal.amber,
                _ if item.active || item.window_open => pal.success,
                _ => pal.text_primary,
            };
            let headline = item.preferred_window().map_or_else(
                || item.usage_headline.clone(),
                |w| format!("{:.0}% left · {}", w.remaining_percent(), w.label),
            );
            r.draw_text(
                &headline,
                &r.formats.semibold_11_5,
                card.x + card.w - right_w - 10.0,
                card.y + top_pad,
                right_w,
                16.0,
                with_alpha(val_color, alpha),
                TextAlign::Right,
            );

            r.draw_text(
                &item.detail,
                &r.formats.regular_9_5,
                tx,
                card.y + top_pad + 17.0,
                (card.x + card.w - tx - 10.0).max(40.0),
                14.0,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Left,
            );

            let bar_y = card.y + card_h - 7.5;
            let bar_w = (card.x + card.w - tx - 10.0).max(20.0);
            r.fill_rounded_rect(tx, bar_y, bar_w, 3.5, 1.75, with_alpha(pal.track_bg, alpha));
            if let Some(fill_ratio) = fill_val {
                if fill_ratio > 0.005 {
                    let bar_color = if fill_ratio <= 0.10 {
                        pal.danger
                    } else if fill_ratio <= 0.25 {
                        pal.amber
                    } else {
                        pal.accent
                    };
                    r.fill_rounded_rect(
                        tx,
                        bar_y,
                        (bar_w * fill_ratio.clamp(0.0, 1.0)).max(5.0),
                        3.5,
                        1.75,
                        with_alpha(bar_color, alpha),
                    );
                }
            } else if item.active {
                r.fill_rounded_rect(
                    tx,
                    bar_y,
                    bar_w * 0.38,
                    3.5,
                    1.75,
                    with_alpha(pal.success, alpha),
                );
            } else if item.window_open {
                r.fill_rounded_rect(
                    tx,
                    bar_y,
                    bar_w * 0.22,
                    3.5,
                    1.75,
                    with_alpha(pal.success, alpha * 0.65),
                );
            }

            self.hit_rects.push(HitRect {
                rect: card,
                key,
                action: HitAction::OpenAiProvider(item.provider),
            });
        }
        r.pop_clip();

        if max_scroll > 0.5 && total_h > cards_h {
            let thumb_h = (cards_h * (cards_h / total_h)).clamp(18.0, cards_h);
            let thumb_y = y + (cards_h - thumb_h) * (self.ai_scroll / max_scroll).clamp(0.0, 1.0);
            r.fill_rounded_rect(
                x + w - 3.0,
                thumb_y,
                2.5,
                thumb_h,
                1.25,
                with_alpha(pal.card_border, alpha * 0.9),
            );
        }

        if !controls_in_taskbar {
            let btn = Rect::new(x + w - 76.0, y + h - 24.0, 76.0, 24.0);
            self.draw_action_pill(r, btn, ("Refresh", "ai_refresh_inline", HitAction::RefreshAiQuota), false, alpha, pal);
        }
    }

    fn render_windows_integrations(&mut self, r: &D2dRenderer, row: Rect, alpha: f32, pal: &ThemePalette) {
        let gap = 7.0;
        let count = WindowsActivity::ALL.len() as f32;
        let width = (row.w - gap * (count - 1.0)) / count;
        let state = self.windows_activities;
        let compact_row = row.h < 54.0;
        let ic_sz = if compact_row { 22.0 } else { 24.0 };
        for (i, activity) in WindowsActivity::ALL.into_iter().enumerate() {
            let card = Rect::new(row.x + i as f32 * (width + gap), row.y, width, row.h);
            let key = format!("windows_activity_{i}");
            let hovered = self.hovered_key.as_deref() == Some(key.as_str());
            let active = activity.active(state);
            let fill = if hovered { pal.card_hover_fill } else if active { pal.accent_soft } else { pal.card_fill };
            r.fill_rounded_rect(card.x, card.y, card.w, card.h, 9.0, with_alpha(fill, alpha));
            let ic_rect = Rect::new(card.x + 8.0, card.y + (card.h - ic_sz) * 0.5, ic_sz, ic_sz);
            let drew_icon = if activity == WindowsActivity::Discord {
                let d_sources = self.connected_apps.discord.icon_sources();
                let refs: Vec<&str> = d_sources.iter().map(String::as_str).collect();
                r.draw_app_icon_any(&refs, ic_rect, alpha) || r.draw_app_icon_any(activity.icon_sources(), ic_rect, alpha)
            } else {
                r.draw_app_icon_any(activity.icon_sources(), ic_rect, alpha)
            };
            if !drew_icon {
                let blurple = rgba(88, 101, 242, 1.0);
                let (bg_ic, fg_ic) = if activity == WindowsActivity::Discord {
                    (with_alpha(blurple, 0.20), blurple)
                } else {
                    (pal.accent_soft, pal.accent_text)
                };
                r.fill_rounded_rect(ic_rect.x, ic_rect.y, ic_rect.w, ic_rect.h, 7.0, with_alpha(bg_ic, alpha));
                r.draw_text(
                    activity.icon(),
                    &r.formats.icon_13,
                    ic_rect.x,
                    ic_rect.y,
                    ic_rect.w,
                    ic_rect.h,
                    with_alpha(fg_ic, alpha),
                    TextAlign::Center,
                );
            }
            if activity == WindowsActivity::Discord && (state.discord_in_call || state.discord_running) {
                let dot_color = if state.discord_in_call {
                    if self.connected_apps.discord.call.as_ref().is_some_and(|c| c.mic_muted || c.deafened) {
                        pal.danger
                    } else {
                        pal.success
                    }
                } else if state.discord_unread.is_some_and(|n| n > 0) || state.discord_has_unread {
                    pal.amber
                } else {
                    pal.success
                };
                r.fill_rounded_rect(
                    ic_rect.x + ic_rect.w - 6.0,
                    ic_rect.y + ic_rect.h - 6.0,
                    6.0,
                    6.0,
                    3.0,
                    with_alpha(dot_color, alpha),
                );
            }
            let text_x = ic_rect.x + ic_rect.w + 7.0;
            let text_w = (card.x + card.w - text_x - 6.0).max(28.0);
            let title_y = if compact_row { card.y + (row.h - 32.0) * 0.5 } else { card.y + 9.0 };
            let sub_y = title_y + if compact_row { 16.0 } else { 19.0 };
            let status_text = if activity == WindowsActivity::Discord
                && !state.discord_in_call
                && state.discord_unread.is_none()
                && !state.discord_has_unread
            {
                self.connected_apps
                    .discord
                    .channel_summary()
                    .unwrap_or_else(|| activity.status(state))
            } else {
                activity.status(state)
            };
            let status_color = if activity == WindowsActivity::Discord && state.discord_in_call {
                pal.success
            } else if active {
                pal.accent_text
            } else {
                pal.text_secondary
            };
            r.draw_text(
                activity.title(),
                &r.formats.semibold_10_5,
                text_x,
                title_y,
                text_w,
                16.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Left,
            );
            r.draw_text(
                &status_text,
                &r.formats.regular_9_5,
                text_x,
                sub_y,
                text_w,
                15.0,
                with_alpha(status_color, alpha),
                TextAlign::Left,
            );
            self.hit_rects.push(HitRect { rect: card, key, action: HitAction::OpenWindowsActivity(activity) });
        }
    }

    fn render_apps_tab(
        &mut self,
        r: &D2dRenderer,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        controls_in_taskbar: bool,
    ) {
        let count = cfg.launcher_items.len();
        let inline_add = if controls_in_taskbar { 0 } else { 2 };
        self.apps_tile_count = inline_add;

        let banner_offset = if let Some(dcall) = self.connected_apps.discord.call.clone() {
            let card = Rect::new(x, y, w, 58.0);
            let card_key = "discord_call_card".to_string();
            let card_hov = self.hovered_key.as_deref() == Some(card_key.as_str());
            let is_muted_state = dcall.mic_muted || dcall.deafened;
            let green = pal.success;
            let accent_tone = if is_muted_state { pal.danger } else { green };
            let bg = if card_hov {
                pal.card_hover_fill
            } else if is_muted_state {
                with_alpha(pal.danger, 0.12)
            } else {
                with_alpha(green, 0.13)
            };
            r.fill_rounded_rect(card.x, card.y, card.w, card.h, 10.0, with_alpha(bg, alpha));
            r.stroke_rounded_rect(
                card.x + 0.5,
                card.y + 0.5,
                card.w - 1.0,
                card.h - 1.0,
                9.5,
                with_alpha(accent_tone, alpha * 0.42),
                1.0,
            );
            self.hit_rects.push(HitRect {
                rect: card,
                key: card_key,
                action: HitAction::OpenDiscord,
            });

            let ic_rect = Rect::new(card.x + 10.0, card.y + (card.h - 32.0) * 0.5, 32.0, 32.0);
            let d_sources = self.connected_apps.discord.icon_sources();
            let refs: Vec<&str> = d_sources.iter().map(String::as_str).collect();
            if !r.draw_app_icon_any(&refs, ic_rect, alpha) {
                let blurple = rgba(88, 101, 242, 1.0);
                r.fill_rounded_rect(ic_rect.x, ic_rect.y, ic_rect.w, ic_rect.h, 8.0, with_alpha(blurple, alpha * 0.24));
                r.draw_text(
                    "\u{E8F2}",
                    &r.formats.icon_16,
                    ic_rect.x,
                    ic_rect.y,
                    ic_rect.w,
                    ic_rect.h,
                    with_alpha(blurple, alpha),
                    TextAlign::Center,
                );
            }
            r.fill_rounded_rect(
                ic_rect.x + ic_rect.w - 8.0,
                ic_rect.y + ic_rect.h - 8.0,
                8.0,
                8.0,
                4.0,
                with_alpha(accent_tone, alpha),
            );

            let is_web = self.connected_apps.discord.is_web;
            let btn_sz = 28.0;
            let btn_gap = 6.0;
            let btn_y = card.y + (card.h - btn_sz) * 0.5;
            let mut action_btns: Vec<(&str, &str, HitAction, bool, bool)> = vec![(
                if dcall.mic_muted { "\u{E74F}" } else { "\u{E720}" },
                "discord_call_mute",
                HitAction::DiscordToggleMute,
                dcall.mic_muted,
                dcall.can_control_audio,
            )];
            if !is_web {
                action_btns.push((
                    if dcall.deafened { "\u{E74F}" } else { "\u{E7F6}" },
                    "discord_call_deaf",
                    HitAction::DiscordToggleDeafen,
                    dcall.deafened,
                    dcall.can_control_audio,
                ));
            }
            action_btns.push(("\u{E8A7}", "discord_call_open", HitAction::OpenDiscord, false, true));

            let btns_total_w = action_btns.len() as f32 * btn_sz + (action_btns.len() - 1) as f32 * btn_gap;
            let btns_x = card.x + card.w - 10.0 - btns_total_w;
            for (idx, (glyph, bkey, baction, danger_on, enabled)) in action_btns.into_iter().enumerate() {
                let bx = btns_x + idx as f32 * (btn_sz + btn_gap);
                let br = Rect::new(bx, btn_y, btn_sz, btn_sz);
                let bhov = self.hovered_key.as_deref() == Some(bkey);
                let (bfill, bfg) = if danger_on {
                    (
                        if bhov { pal.danger } else { pal.danger_bg },
                        if bhov { pal.play_btn_fg } else { pal.danger },
                    )
                } else if bhov {
                    (pal.card_hover_fill, pal.text_primary)
                } else {
                    (pal.tab_bar_bg, pal.text_primary)
                };
                let b_alpha = if enabled { alpha } else { alpha * 0.45 };
                r.fill_rounded_rect(br.x, br.y, br.w, br.h, btn_sz * 0.5, with_alpha(bfill, b_alpha));
                if danger_on {
                    r.stroke_rounded_rect(
                        br.x + 0.5,
                        br.y + 0.5,
                        br.w - 1.0,
                        br.h - 1.0,
                        (btn_sz - 1.0) * 0.5,
                        with_alpha(pal.danger, b_alpha * 0.55),
                        1.0,
                    );
                }
                r.draw_text(
                    glyph,
                    &r.formats.icon_13,
                    br.x,
                    br.y,
                    br.w,
                    br.h,
                    with_alpha(bfg, b_alpha),
                    TextAlign::Center,
                );
                if enabled {
                    self.hit_rects.push(HitRect {
                        rect: br,
                        key: bkey.into(),
                        action: baction,
                    });
                }
            }

            let tx = ic_rect.x + ic_rect.w + 10.0;
            let text_max_w = (btns_x - tx - 8.0).max(60.0);
            let dur_lbl = dcall.duration_label(discord::now_unix_secs());
            let avatar_count = dcall.speakers.len().min(((text_max_w - 84.0) / 21.0).max(0.0) as usize);
            let top_w = text_max_w - avatar_count as f32 * 21.0;
            r.draw_text(
                dcall.voice_name(),
                &r.formats.semibold_11_5,
                tx,
                card.y + 10.0,
                top_w,
                18.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Left,
            );
            for (index, speaker) in dcall.speakers.iter().take(avatar_count).enumerate() {
                let area = Rect::new(btns_x - 26.0 - index as f32 * 21.0, card.y + 10.0, 18.0, 18.0);
                draw_voice_avatar(r, speaker, area, alpha, pal);
            }
            let sub_txt = if dcall.deafened {
                format!("Discord · {dur_lbl} · Deafened")
            } else if dcall.mic_muted {
                format!("Discord · {dur_lbl} · Muted")
            } else {
                format!("Discord · {dur_lbl}")
            };
            r.draw_text(
                &sub_txt,
                &r.formats.regular_10_5,
                tx,
                card.y + 31.0,
                text_max_w,
                16.0,
                with_alpha(accent_tone, alpha),
                TextAlign::Left,
            );
            64.0
        } else {
            let live_banner = if let Some(ref call) = self.connected_apps.call {
                Some((
                    "\u{E717}",
                    call.exe_path.clone(),
                    pal.success,
                    format!("{} · In call", call.app_name),
                    call.title.clone(),
                    HitAction::FocusAppWindow(call.hwnd),
                ))
            } else if let Some(ref rec) = self.connected_apps.recording {
                Some((
                    "\u{E7C8}",
                    rec.exe_path.clone(),
                    pal.danger,
                    format!("Recording · {}", rec.app_name),
                    "Click to focus".to_string(),
                    HitAction::FocusAppWindow(rec.hwnd),
                ))
            } else if let Some(ref proc) = self.connected_apps.win_process {
                let right = match proc.progress_pct {
                    Some(pct) => format!("{pct}% · {}", proc.kind.short_label()),
                    None => proc.detail.clone(),
                };
                Some((
                    proc.kind.icon(),
                    proc.exe_path.clone(),
                    pal.accent_text,
                    proc.label.clone(),
                    right,
                    HitAction::FocusAppWindow(proc.hwnd),
                ))
            } else {
                self.connected_apps.download.as_ref().map(|dl| {
                    let right = if dl.bytes_per_sec > 0 {
                        format!("{} · {}", shelf::format_size(dl.bytes), format_rate(dl.bytes_per_sec))
                    } else {
                        shelf::format_size(dl.bytes)
                    };
                    (
                        "\u{E896}",
                        None,
                        pal.accent_text,
                        dl.file_name.clone(),
                        right,
                        HitAction::OpenDownloads,
                    )
                })
            };

            if let Some((icon, exe_opt, tone, title, right, action)) = live_banner {
                let bar = Rect::new(x, y, w, 26.0);
                let key = "live_app_banner".to_string();
                let hovered = self.hovered_key.as_deref() == Some(key.as_str());
                let fill = if hovered { pal.card_hover_fill } else { pal.accent_soft };
                r.fill_rounded_rect(bar.x, bar.y, bar.w, bar.h, 8.0, with_alpha(fill, alpha));
                let ic_rect = Rect::new(bar.x + 6.0, bar.y + 4.0, 18.0, 18.0);
                if !exe_opt.as_deref().is_some_and(|p| r.draw_app_icon(p, ic_rect, alpha)) {
                    r.draw_text(
                        icon,
                        &r.formats.icon_13,
                        bar.x + 8.0,
                        bar.y,
                        18.0,
                        bar.h,
                        with_alpha(tone, alpha),
                        TextAlign::Center,
                    );
                }
                r.draw_text(
                    &title,
                    &r.formats.semibold_10_5,
                    bar.x + 30.0,
                    bar.y,
                    (bar.w * 0.56).max(60.0),
                    bar.h,
                    with_alpha(pal.text_primary, alpha),
                    TextAlign::Left,
                );
                r.draw_text(
                    &right,
                    &r.formats.regular_9_5,
                    bar.x + bar.w * 0.56 + 24.0,
                    bar.y,
                    (bar.w * 0.44 - 32.0).max(40.0),
                    bar.h,
                    with_alpha(tone, alpha),
                    TextAlign::Right,
                );
                self.hit_rects.push(HitRect { rect: bar, key, action });
                32.0
            } else {
                0.0
            }
        };

        let integrations_h = if banner_offset >= 60.0 {
            48.0
        } else if banner_offset > 0.0 {
            52.0
        } else {
            60.0
        };
        let integrations_y = if count + inline_add == 0 && banner_offset == 0.0 {
            y + (h - integrations_h) * 0.5
        } else {
            y + banner_offset
        };
        self.render_windows_integrations(r, Rect::new(x, integrations_y, w, integrations_h), alpha, pal);
        let grid_y = y + banner_offset + integrations_h + 8.0;
        let grid_h = (h - banner_offset - integrations_h - 8.0).max(20.0);
        self.apps_view_height = grid_h;
        let rows = (count + inline_add).div_ceil(4);
        let max_scroll = (rows as f32 * 63.0 - grid_h).max(0.0);
        self.apps_scroll = self.apps_scroll.clamp(0.0, max_scroll);
        r.push_clip(x, grid_y, w, grid_h);

        let cols = 4;
        let gap = 7.0;
        let tile_w = (w - gap * (cols - 1) as f32) / cols as f32;
        let tile_h = 56.0;

        for (i, item) in cfg.launcher_items.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let tx = x + col as f32 * (tile_w + gap);
            let ty = grid_y + row as f32 * (tile_h + gap) - self.apps_scroll;
            if ty + tile_h < grid_y || ty > grid_y + grid_h {
                continue;
            }
            let tile_r = Rect::new(tx, ty, tile_w, tile_h);
            let del_r = Rect::new(tx + tile_w - 19.0, ty + 3.0, 16.0, 16.0);
            let k_tile = format!("app_{i}");
            let k_del = format!("app_del_{i}");
            let hovered = self.hovered_key.as_deref() == Some(&k_tile)
                || self.hovered_key.as_deref() == Some(&k_del);

            let bg = if hovered { pal.card_hover_fill } else { pal.card_fill };
            r.fill_rounded_rect(tx, ty, tile_w, tile_h, 10.0, with_alpha(bg, alpha));

            let ic_box = Rect::new(tx + (tile_w - 26.0) * 0.5, ty + 7.0, 26.0, 26.0);
            if !r.draw_app_icon(&item.target, ic_box, alpha) {
                r.fill_rounded_rect(ic_box.x, ic_box.y, ic_box.w, ic_box.h, 8.0, with_alpha(pal.accent_soft, alpha));
                r.draw_text(
                    glyph_for_kind(&item.icon_kind),
                    &r.formats.icon_13,
                    ic_box.x,
                    ic_box.y,
                    ic_box.w,
                    ic_box.h,
                    with_alpha(pal.accent_text, alpha),
                    TextAlign::Center,
                );
            }
            r.draw_text(
                &item.name,
                &r.formats.semibold_10_5,
                tx + 4.0,
                ty + 36.0,
                tile_w - 8.0,
                16.0,
                with_alpha(pal.text_primary, alpha),
                TextAlign::Center,
            );

            self.hit_rects.push(HitRect {
                rect: tile_r,
                key: k_tile,
                action: HitAction::AppLaunch(i),
            });
            if hovered {
                r.fill_rounded_rect(del_r.x, del_r.y, del_r.w, del_r.h, 8.0, with_alpha(pal.danger_bg, alpha));
                r.draw_text(
                    "×",
                    &r.formats.semibold_10_5,
                    del_r.x,
                    del_r.y - 1.0,
                    del_r.w,
                    del_r.h,
                    with_alpha(pal.danger, alpha),
                    TextAlign::Center,
                );
                self.hit_rects.push(HitRect {
                    rect: del_r,
                    key: k_del,
                    action: HitAction::AppRemove(i),
                });
            }
        }

        // Inline + App and + Folder tiles at end of grid
        for (offset, (label, glyph, key, action)) in [
            ("Add App", "\u{E710}", "app_add_f", HitAction::AppAddFile),
            ("Add Folder", "\u{E8F4}", "app_add_d", HitAction::AppAddFolder),
        ]
        .into_iter()
        .take(inline_add)
        .enumerate()
        {
            let idx = count + offset;
            let col = idx % cols;
            let row = idx / cols;
            let tx = x + col as f32 * (tile_w + gap);
            let ty = grid_y + row as f32 * (tile_h + gap) - self.apps_scroll;
            if ty + tile_h < grid_y || ty > grid_y + grid_h {
                continue;
            }
            let tile_r = Rect::new(tx, ty, tile_w, tile_h);
            let hovered = self.hovered_key.as_deref() == Some(key);
            if hovered {
                r.fill_rounded_rect(tx, ty, tile_w, tile_h, 10.0, with_alpha(pal.card_hover_fill, alpha));
            } else {
                r.fill_rounded_rect(tx, ty, tile_w, tile_h, 10.0, with_alpha(pal.tab_bar_bg, alpha));
            }
            r.draw_text(
                glyph,
                &r.formats.icon_13,
                tx,
                ty + 10.0,
                tile_w,
                22.0,
                with_alpha(pal.text_secondary, alpha),
                TextAlign::Center,
            );
            r.draw_text(
                label,
                &r.formats.regular_9_5,
                tx + 4.0,
                ty + 36.0,
                tile_w - 8.0,
                15.0,
                with_alpha(pal.text_muted, alpha),
                TextAlign::Center,
            );
            self.hit_rects.push(HitRect {
                rect: tile_r,
                key: key.into(),
                action,
            });
        }

        r.pop_clip();
    }

    // ==================== WIDGET HELPERS ====================

    fn press_amount(&self, key: &str) -> f32 {
        if self.pressed_key.as_deref() == Some(key) {
            1.0
        } else if self.last_pressed_key.as_deref() == Some(key) {
            self.sp_press.value.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn draw_borderless_icon_btn(
        &self,
        r: &D2dRenderer,
        rect: Rect,
        glyph: &str,
        key: &str,
        active: bool,
        alpha: f32,
        pal: &ThemePalette,
    ) {
        let hovered = self.hovered_key.as_deref() == Some(key);
        let s = 1.0 - 0.08 * self.press_amount(key);
        r.with_transform(s, s, 0.0, 0.0, rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, |r| {
            if active {
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 8.0, with_alpha(pal.accent_soft, alpha));
            } else if hovered {
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 8.0, with_alpha(pal.card_hover_fill, alpha));
            }
            let fg = if active {
                pal.accent_text
            } else if hovered {
                pal.text_primary
            } else {
                pal.text_secondary
            };
            r.draw_text(
                glyph,
                &r.formats.icon_13,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                with_alpha(fg, alpha),
                TextAlign::Center,
            );
        });
    }

    fn draw_borderless_circle_btn(
        &self,
        r: &D2dRenderer,
        rect: Rect,
        glyph: &str,
        key: &str,
        primary: bool,
        alpha: f32,
        pal: &ThemePalette,
    ) {
        let hovered = self.hovered_key.as_deref() == Some(key);
        let rad = rect.w * 0.5;
        let (bg, fg) = if primary {
            (pal.play_btn_bg, pal.play_btn_fg)
        } else if hovered {
            (pal.card_hover_fill, pal.text_primary)
        } else {
            (rgba(0, 0, 0, 0.0), pal.text_primary)
        };
        let s = 1.0 - 0.08 * self.press_amount(key);
        r.with_transform(s, s, 0.0, 0.0, rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, |r| {
            if bg.a > 0.001 {
                r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, rad, with_alpha(bg, alpha));
            }
            r.draw_text(
                glyph,
                &r.formats.icon_16,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                with_alpha(fg, alpha),
                TextAlign::Center,
            );
        });
    }

    fn draw_action_pill(
        &mut self, r: &D2dRenderer, rect: Rect, (label, key, action): (&str, &str, HitAction),
        primary: bool, alpha: f32, pal: &ThemePalette,
    ) {
        self.draw_quiet_pill(r, rect, label, key, primary, alpha, pal);
        self.hit_rects.push(HitRect { rect, key: key.into(), action });
    }

    fn draw_quiet_pill(
        &self,
        r: &D2dRenderer,
        rect: Rect,
        label: &str,
        key: &str,
        primary: bool,
        alpha: f32,
        pal: &ThemePalette,
    ) {
        let hovered = self.hovered_key.as_deref() == Some(key);
        let (bg, fg) = if primary {
            (
                if hovered { pal.accent } else { pal.accent_soft },
                if hovered { pal.play_btn_fg } else { pal.accent_text },
            )
        } else if hovered {
            (pal.card_hover_fill, pal.text_primary)
        } else {
            (
                pal.card_fill,
                if self.active_tab == Tab::Media && self.smooth_accent.is_some() {
                    pal.accent_text
                } else {
                    pal.text_primary
                },
            )
        };
        self.draw_pill_button(r, rect, label, key, alpha, bg, fg);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pill_button(
        &self,
        r: &D2dRenderer,
        rect: Rect,
        label: &str,
        key: &str,
        alpha: f32,
        bg: D2D1_COLOR_F,
        fg: D2D1_COLOR_F,
    ) {
        let is_pua_icon = label.chars().count() == 1
            && matches!(label.chars().next(), Some('\u{E000}'..='\u{F8FF}'));
        let fmt = if is_pua_icon {
            &r.formats.icon_11
        } else {
            &r.formats.semibold_10_5
        };
        let s = 1.0 - 0.08 * self.press_amount(key);
        r.with_transform(s, s, 0.0, 0.0, rect.x + rect.w * 0.5, rect.y + rect.h * 0.5, |r| {
            r.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 7.0, with_alpha(bg, alpha));
            r.draw_text(
                label,
                fmt,
                rect.x + 3.0,
                rect.y,
                rect.w - 6.0,
                rect.h,
                with_alpha(fg, alpha),
                TextAlign::Center,
            );
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_flipping_album_art(
        &self,
        r: &D2dRenderer,
        rect: Rect,
        radius: f32,
        alpha: f32,
        pal: &ThemePalette,
        media_active: bool,
        curr_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        curr_thumb_id: u64,
        scale_mul: f32,
    ) {
        let flip = compute_cover_flip(self.art_flip_progress, self.art_flip_dir);
        let show_bmp = if self.art_flip_progress < 1.0 && !flip.show_new {
            if curr_thumb_id != self.art_flip_start_thumb_id {
                prev_bmp
            } else {
                curr_bmp
            }
        } else {
            curr_bmp
        };
        let ty = flip.ty * (rect.h / 92.0).clamp(0.35, 1.0);
        r.with_flip_transform(
            flip.sx * scale_mul,
            flip.sy * scale_mul,
            flip.skew_y,
            0.0,
            ty,
            rect.x + rect.w * 0.5,
            rect.y + rect.h * 0.5,
            |r| {
                if let Some(bmp) = show_bmp.filter(|_| media_active) {
                    r.draw_rounded_bitmap(bmp, rect.x, rect.y, rect.w, rect.h, radius, alpha);
                } else {
                    r.fill_rounded_rect(
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        radius,
                        with_alpha(pal.accent_soft, alpha),
                    );
                    let fmt = if rect.w >= 36.0 {
                        &r.formats.icon_22
                    } else {
                        &r.formats.icon_11
                    };
                    r.draw_text(
                        "\u{E8D6}",
                        fmt,
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        with_alpha(pal.accent_text, alpha),
                        TextAlign::Center,
                    );
                }
                if flip.shade_alpha > 0.01 {
                    r.fill_rounded_rect(
                        rect.x,
                        rect.y,
                        rect.w,
                        rect.h,
                        radius,
                        rgba(0, 0, 0, flip.shade_alpha * alpha),
                    );
                }
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_clean_activity_icon(
        &self,
        r: &D2dRenderer,
        activity: CompactActivity,
        rect: Rect,
        alpha: f32,
        pal: &ThemePalette,
        cfg: &AppConfig,
        album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        prev_album_bmp: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>,
        media_thumb_id: u64,
    ) {
        if activity == CompactActivity::PlayMedia && album_bmp.is_some() {
            self.draw_flipping_album_art(
                r,
                rect,
                5.0,
                alpha,
                pal,
                true,
                album_bmp,
                prev_album_bmp,
                media_thumb_id,
                1.0,
            );
            return;
        }
        let dot_r = 5.0;
        let dot_pos = (rect.x + rect.w - dot_r, rect.y + rect.h - dot_r);
        match activity {
            CompactActivity::LiveCall => {
                let mut drew = self
                    .connected_apps
                    .call
                    .as_ref()
                    .and_then(|c| c.exe_path.as_deref())
                    .is_some_and(|p| r.draw_app_icon(p, rect, alpha));
                if !drew && self.connected_apps.discord.call.is_some() {
                    let sources = self.connected_apps.discord.icon_sources();
                    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                    drew = r.draw_app_icon_any(&refs, rect, alpha);
                }
                if drew {
                    let dot_color = if self
                        .connected_apps
                        .discord
                        .call
                        .as_ref()
                        .is_some_and(|c| c.mic_muted || c.deafened)
                    {
                        pal.danger
                    } else {
                        pal.success
                    };
                    r.fill_rounded_rect(dot_pos.0, dot_pos.1, dot_r, dot_r, 2.5, with_alpha(dot_color, alpha));
                    return;
                }
            }
            CompactActivity::LiveRecording => {
                if self
                    .connected_apps
                    .recording
                    .as_ref()
                    .and_then(|rec| rec.exe_path.as_deref())
                    .is_some_and(|p| r.draw_app_icon(p, rect, alpha))
                {
                    r.fill_rounded_rect(dot_pos.0, dot_pos.1, dot_r, dot_r, 2.5, with_alpha(pal.danger, alpha));
                    return;
                }
            }
            CompactActivity::LiveAiAgent => {
                let active = self.ai_quota.active_providers();
                if active.len() >= 2 {
                    let s0 = ai_provider_icon_sources(active[1].provider, &self.connected_apps);
                    let r0: Vec<&str> = s0.iter().map(String::as_str).collect();
                    let s1 = ai_provider_icon_sources(active[0].provider, &self.connected_apps);
                    let r1: Vec<&str> = s1.iter().map(String::as_str).collect();
                    let back = Rect::new(rect.x, rect.y, (rect.w * 0.64).max(12.0), (rect.h * 0.64).max(12.0));
                    let front = Rect::new(
                        rect.x + rect.w - (rect.w * 0.68).max(13.0),
                        rect.y + rect.h - (rect.h * 0.68).max(13.0),
                        (rect.w * 0.68).max(13.0),
                        (rect.h * 0.68).max(13.0),
                    );
                    let drew_back = r.draw_app_icon_any(&r0, back, alpha * 0.88);
                    let drew_front = r.draw_app_icon_any(&r1, front, alpha);
                    if drew_back || drew_front {
                        r.fill_rounded_rect(dot_pos.0, dot_pos.1, dot_r, dot_r, 2.5, with_alpha(pal.success, alpha));
                        return;
                    }
                } else if let Some(p) = active.first().copied() {
                    let sources = ai_provider_icon_sources(p.provider, &self.connected_apps);
                    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                    if r.draw_app_icon_any(&refs, rect, alpha) {
                        if p.active_sessions >= 2 {
                            let badge = Rect::new(rect.x + rect.w - 10.0, rect.y + rect.h - 9.0, 10.0, 9.0);
                            r.fill_rounded_rect(badge.x, badge.y, badge.w, badge.h, 4.5, with_alpha(pal.success, alpha));
                            let count_txt = p.active_sessions.min(9).to_string();
                            r.draw_text(
                                &count_txt,
                                &r.formats.regular_9_5,
                                badge.x,
                                badge.y - 1.5,
                                badge.w,
                                badge.h + 2.0,
                                with_alpha(rgba(10, 14, 18, 1.0), alpha),
                                TextAlign::Center,
                            );
                        } else {
                            r.fill_rounded_rect(dot_pos.0, dot_pos.1, dot_r, dot_r, 2.5, with_alpha(pal.success, alpha));
                        }
                        return;
                    }
                }
            }
            CompactActivity::LiveWinProcess => {
                if self
                    .connected_apps
                    .win_process
                    .as_ref()
                    .and_then(|p| p.exe_path.as_deref())
                    .is_some_and(|p| r.draw_app_icon(p, rect, alpha))
                {
                    r.fill_rounded_rect(dot_pos.0, dot_pos.1, dot_r, dot_r, 2.5, with_alpha(pal.accent, alpha));
                    return;
                }
            }
            CompactActivity::AiQuota => {
                if let Some(p) = self.ai_quota.preferred_panel(&cfg.ai_quota_primary) {
                    let sources = ai_provider_icon_sources(p.provider, &self.connected_apps);
                    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                    if r.draw_app_icon_any(&refs, rect, alpha) {
                        return;
                    }
                }
            }
            CompactActivity::Windows(win_act) => {
                let drew = if win_act == WindowsActivity::Discord {
                    let sources = self.connected_apps.discord.icon_sources();
                    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
                    r.draw_app_icon_any(&refs, rect, alpha) || r.draw_app_icon_any(win_act.icon_sources(), rect, alpha)
                } else {
                    r.draw_app_icon_any(win_act.icon_sources(), rect, alpha)
                };
                if drew {
                    return;
                }
            }
            _ => {}
        }

        let (icon, tone) = match activity {
            CompactActivity::LiveCall => (
                "\u{E717}",
                if self.connected_apps.discord.call.as_ref().is_some_and(|c| c.mic_muted || c.deafened) {
                    pal.danger
                } else {
                    pal.success
                },
            ),
            CompactActivity::LiveRecording => ("\u{E7C8}", pal.danger),
            CompactActivity::LiveDownload => ("\u{E896}", pal.accent_text),
            CompactActivity::LiveWinProcess => (
                self.connected_apps
                    .win_process
                    .as_ref()
                    .map_or("\u{E756}", |p| p.kind.icon()),
                pal.accent_text,
            ),
            CompactActivity::LiveAiAgent => (Tab::AiQuota.icon(), pal.success),
            CompactActivity::AiQuota => (Tab::AiQuota.icon(), pal.accent_text),
            CompactActivity::Clock => ("\u{E823}", pal.accent_text),
            CompactActivity::AppsIdle => (Tab::Apps.icon(), pal.accent_text),
            CompactActivity::TimerFinished => ("\u{E73E}", pal.amber),
            CompactActivity::Countdown => (Tab::Timer.icon(), pal.amber),
            CompactActivity::Stopwatch => (Tab::Timer.icon(), pal.accent_text),
            CompactActivity::NetTransfer => (Tab::System.icon(), pal.accent_text),
            CompactActivity::Windows(WindowsActivity::Discord) => ("\u{E8F2}", rgba(88, 101, 242, 1.0)),
            CompactActivity::Windows(activity) => (activity.icon(), pal.accent_text),
            _ => (activity.tab().icon(), pal.accent_text),
        };
        r.draw_text(
            icon,
            &r.formats.icon_13,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            with_alpha(tone, alpha),
            TextAlign::Center,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn render_fullscreen_thin_line(
        &mut self,
        r: &D2dRenderer,
        draw_pill: Rect,
        win_w: f32,
        win_h: f32,
        direction: PanelDirection,
        is_floating: bool,
        pal: &ThemePalette,
        media: &MediaState,
        timer: &TimerState,
    ) {
        let (ratio, line_col) = if self.connected_apps.recording.is_some() {
            (1.0_f32, pal.danger)
        } else if self.connected_apps.call.is_some() || self.connected_apps.discord.call.is_some() {
            (1.0_f32, pal.success)
        } else if timer.is_in_progress() && timer.total_secs > 0 {
            let done = 1.0 - (timer.remaining_secs as f32 / timer.total_secs.max(1) as f32);
            (done.clamp(0.05, 1.0), pal.amber)
        } else if let Some(ref proc) = self.connected_apps.win_process {
            (
                proc.progress_pct
                    .map_or(0.55, |p| (f32::from(p) / 100.0).clamp(0.05, 1.0)),
                pal.accent,
            )
        } else if self.connected_apps.download.is_some() {
            (0.65_f32, pal.accent)
        } else if media.active && media.is_playing {
            let r = if media.duration_secs > 0.0 {
                (media.position_secs / media.duration_secs).clamp(0.03, 1.0) as f32
            } else {
                1.0
            };
            (r, pal.accent)
        } else {
            (0.45_f32, pal.accent)
        };

        let bar_w = draw_pill.w.clamp(120.0, 220.0).min(draw_pill.w);
        let bar_h = draw_pill.h.clamp(56.0, 120.0).min(draw_pill.h);
        let bx = draw_pill.x + (draw_pill.w - bar_w) * 0.5;
        let by = draw_pill.y + (draw_pill.h - bar_h) * 0.5;
        let track_col = with_alpha(pal.panel_bottom, 0.78);
        let edge_stroke = if pal.is_light() {
            rgba(0, 0, 0, 0.16)
        } else {
            rgba(255, 255, 255, 0.18)
        };
        let (strip, hit, vertical) = match direction {
            PanelDirection::DownFromTop | PanelDirection::FloatingDown => {
                let y = if is_floating { draw_pill.y } else { 1.0 };
                (
                    Rect::new(bx, y, bar_w, 4.0),
                    Rect::new(bx, y, bar_w, 12.0),
                    false,
                )
            }
            PanelDirection::RightFromLeft => (
                Rect::new(1.0, by, 4.0, bar_h),
                Rect::new(0.0, by, 12.0, bar_h),
                true,
            ),
            PanelDirection::LeftFromRight => (
                Rect::new((win_w - 5.0).max(0.0), by, 4.0, bar_h),
                Rect::new((win_w - 12.0).max(0.0), by, 12.0, bar_h),
                true,
            ),
            PanelDirection::UpFromBottom | PanelDirection::FloatingUp => {
                let y = if is_floating {
                    draw_pill.y + draw_pill.h - 4.0
                } else {
                    (win_h - 5.0).max(0.0)
                };
                (
                    Rect::new(bx, y, bar_w, 4.0),
                    Rect::new(bx, (y - 6.0).max(0.0), bar_w, 10.0),
                    false,
                )
            }
        };

        r.fill_rounded_rect(strip.x, strip.y, strip.w, strip.h, 2.0, track_col);
        r.stroke_rounded_rect(strip.x, strip.y, strip.w, strip.h, 2.0, edge_stroke, 0.5);
        if vertical {
            let fh = (strip.h * ratio).max(6.0).min(strip.h);
            r.fill_rounded_rect(
                strip.x + 0.5,
                strip.y + strip.h - fh,
                (strip.w - 1.0).max(2.0),
                fh,
                1.5,
                line_col,
            );
        } else {
            let fw = (strip.w * ratio).max(8.0).min(strip.w);
            r.fill_rounded_rect(
                strip.x,
                strip.y + 0.5,
                fw,
                (strip.h - 1.0).max(2.0),
                1.5,
                line_col,
            );
        }
        self.hit_rects.push(HitRect {
            rect: hit,
            key: "pill".into(),
            action: HitAction::OpenPill(self.compact.tab()),
        });
    }
}

fn alert_tone_color(tone: AlertTone, pal: &ThemePalette) -> D2D1_COLOR_F {
    match tone {
        AlertTone::Info => pal.accent_text,
        AlertTone::Green => pal.success,
        AlertTone::Amber => pal.amber,
        AlertTone::Danger => pal.danger,
    }
}

fn lyric_window(content: Rect, count: usize, focus: f32, row_h: f32) -> (f32, std::ops::Range<usize>) {
    let midpoint = content.y + content.h * 0.5;
    if count == 0 {
        return (midpoint, 0..0);
    }
    let focus = focus.clamp(0.0, (count - 1) as f32);
    let before = focus * row_h;
    let after = (count - 1) as f32 * row_h - before;
    let half_row = row_h * 0.5;
    let center = if count as f32 * row_h <= content.h {
        midpoint + (before - after) * 0.5
    } else {
        midpoint.clamp(content.y + content.h - half_row - after, content.y + half_row + before)
    };
    let first = ((content.y - center) / row_h + focus).ceil().max(0.0) as usize;
    let end = (((content.y + content.h - center) / row_h + focus).floor() as usize + 1).min(count);
    (center, first.min(end)..end)
}

fn active_lyric_index(data: &lyrics::Lyrics, position_secs: f64, static_scroll: usize) -> usize {
    if data.sync == Sync::Static {
        static_scroll.min(data.lines.len().saturating_sub(1))
    } else {
        data.nearby_line(position_secs)
    }
}

fn lyric_triplet_indices(len: usize, anchor: usize) -> (Option<usize>, Option<usize>, Option<usize>) {
    if len == 0 {
        return (None, None, None);
    }
    let curr = anchor.min(len - 1);
    let prev = curr.checked_sub(1);
    let next = (curr + 1 < len).then_some(curr + 1);
    (prev, Some(curr), next)
}

fn file_grid_max_scroll(count: usize, view_height: f32) -> f32 {
    (count.div_ceil(FILE_GRID_COLUMNS) as f32 * FILE_GRID_ROW - view_height).max(0.0)
}

fn file_grid_tile(view: Rect, index: usize, scroll: f32) -> Option<(Rect, Rect)> {
    let col = index % FILE_GRID_COLUMNS;
    let row = index / FILE_GRID_COLUMNS;
    let width = view.w / FILE_GRID_COLUMNS as f32;
    let tile = Rect::new(
        view.x + col as f32 * width + 2.0,
        view.y + row as f32 * FILE_GRID_ROW - scroll,
        width - 4.0,
        FILE_GRID_ROW - 4.0,
    );
    let top = tile.y.max(view.y);
    let bottom = (tile.y + tile.h).min(view.y + view.h);
    (bottom > top).then_some((tile, Rect::new(tile.x, top, tile.w, bottom - top)))
}

fn file_grid_icon(tile: Rect) -> Rect {
    Rect::new(tile.x + (tile.w - 38.0) * 0.5, tile.y + 4.0, 38.0, 38.0)
}

fn draw_shelf_tile(
    r: &D2dRenderer, card: Rect, item: &ShelfItem, hovered: bool, dragging: bool, alpha: f32, pal: &ThemePalette,
) {
    let alpha = if item.exists { alpha } else { alpha * 0.55 };
    draw_file_grid_surface(r, card, hovered, dragging, alpha, pal);
    draw_file_grid_preview(r, file_grid_icon(card), &item.path, alpha, pal);
    let name_height = if item.exists { 29.0 } else { 14.0 };
    r.draw_text(&item.name, &r.formats.file_name, card.x + 3.0, card.y + 45.0,
        card.w - 6.0, name_height, with_alpha(pal.text_primary, alpha), TextAlign::Center);
    if !item.exists {
        r.draw_text("Missing on disk", &r.formats.regular_9_5, card.x + 2.0, card.y + 60.0,
            card.w - 4.0, 13.0, with_alpha(pal.text_muted, alpha), TextAlign::Center);
    }
}

fn draw_file_grid_preview(r: &D2dRenderer, icon: Rect, path: &str, alpha: f32, pal: &ThemePalette) {
    if !r.draw_file_preview(path, icon, alpha) {
        r.draw_text("\u{E8A5}", &r.formats.icon_22, icon.x, icon.y, icon.w, icon.h,
            with_alpha(pal.accent_text, alpha), TextAlign::Center);
    }
}

fn draw_file_grid_surface(r: &D2dRenderer, tile: Rect, hovered: bool, dragging: bool, alpha: f32, pal: &ThemePalette) {
    let fill = if hovered { pal.card_hover_fill } else { pal.card_fill };
    r.fill_rounded_rect(tile.x, tile.y, tile.w, tile.h, 8.0,
        with_alpha(fill, alpha * if hovered { 0.8 } else { 0.36 }));
    if hovered || dragging {
        r.stroke_rounded_rect(tile.x + 0.5, tile.y + 0.5, tile.w - 1.0, tile.h - 1.0, 8.0,
            with_alpha(if dragging { pal.accent } else { pal.card_border }, alpha), 1.0);
    }
}

fn file_count(count: usize) -> String {
    if count == 1 {
        "1 item".into()
    } else {
        format!("{count} items")
    }
}

fn lyric_pan(progress: f32) -> f32 {
    let progress = ((progress - 0.16) / 0.68).clamp(0.0, 1.0);
    progress * progress * (3.0 - 2.0 * progress)
}

fn playback_glyph(playing: bool) -> &'static str {
    if playing { "\u{E769}" } else { "\u{E768}" }
}

fn draw_equalizer(
    r: &D2dRenderer,
    x: f32,
    y: f32,
    max_h: f32,
    phase: f32,
    color: D2D1_COLOR_F,
) {
    r.draw_playback_meter(crate::render::PlaybackMeter {
        area: Rect::new(x, y, 16.0, max_h),
        color,
        voice_level: None,
    }, phase);
}

fn draw_voice_avatar(
    r: &D2dRenderer,
    speaker: &crate::discord_voice::Speaker,
    area: Rect,
    alpha: f32,
    pal: &ThemePalette,
) {
    if !r.draw_discord_avatar(speaker, area, alpha) {
        r.fill_rounded_rect(area.x, area.y, area.w, area.h, area.w * 0.5, with_alpha(pal.track_bg, alpha));
        let initial: String = speaker.name.chars().take(1).flat_map(char::to_uppercase).collect();
        r.draw_text(&initial, &r.formats.semibold_10_5, area.x, area.y, area.w, area.h,
            with_alpha(pal.pill_text_primary, alpha), TextAlign::Center);
    }
    r.stroke_rounded_rect(area.x, area.y, area.w, area.h, area.w * 0.5,
        with_alpha(pal.success, alpha), 1.0);
}

fn draw_voice_waveform(
    r: &D2dRenderer,
    x: f32,
    y: f32,
    max_h: f32,
    phase: f32,
    level: f32,
    color: D2D1_COLOR_F,
) {
    r.draw_playback_meter(crate::render::PlaybackMeter {
        area: Rect::new(x, y, 16.0, max_h),
        color,
        voice_level: Some(level),
    }, phase);
}

fn glyph_for_kind(kind: &str) -> &'static str {
    match kind {
        "folder" => "\u{E8B7}",
        "terminal" => "\u{E756}",
        "settings" => "\u{E713}",
        "calc" => "\u{E8EF}",
        "note" => "\u{E70F}",
        "link" | "browser" => "\u{E774}",
        _ => "\u{E71D}",
    }
}

fn format_mm_ss(secs: u32) -> String {
    format!("{}:{:02}", secs / 60, secs % 60)
}

fn format_rate(bps: u64) -> String {
    if bps < 1024 {
        format!("{bps} B/s")
    } else if bps < 1024 * 1024 {
        format!("{} KB/s", bps / 1024)
    } else {
        format!("{:.1} MB/s", bps as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod compact_tests {
    use super::{
        CompactActivity::*, MAX_COMPACT_ACTIVITIES, SECONDARY_DWELL, SECONDARY_TRANSITION, SecondaryCarousel,
        WindowsActivities, WindowsActivity, active_lyric_index,
        add_app_integrations, add_windows_activities, default_idle_activity, live_activities,
        lyric_triplet_indices, smart_activities,
    };
    use crate::ai_quota::{AiProvider, AiQuotaState};
    use crate::config::AppConfig;
    use crate::lyrics::{Line, Lyrics, Sync};
    use crate::windows_activity::{ActiveCall, ActiveDownload, ConnectedApps};
    use std::time::Instant;

    #[test]
    fn lyric_triplet_tracks_previous_current_and_next_lines() {
        let synced = Lyrics {
            sync: Sync::Line,
            lines: vec![
                Line::new_for_test("Câu 1", 1.0, 4.0),
                Line::new_for_test("Câu 2", 5.0, 8.0),
                Line::new_for_test("Câu 3", 9.0, 12.0),
            ],
            provider: "Test".into(),
            uploader: None,
            maker: None,
            video_text_only: false,
        };

        // Intro before line 0: (None, Some(0), Some(1))
        let anchor_intro = active_lyric_index(&synced, 0.2, 0);
        assert_eq!(anchor_intro, 0);
        assert_eq!(lyric_triplet_indices(synced.lines.len(), anchor_intro), (None, Some(0), Some(1)));

        // Active line 1: (Some(0), Some(1), Some(2))
        let anchor_mid = active_lyric_index(&synced, 6.0, 0);
        assert_eq!(anchor_mid, 1);
        assert_eq!(lyric_triplet_indices(synced.lines.len(), anchor_mid), (Some(0), Some(1), Some(2)));

        // Short breath gap between line 0 and line 1 stays anchored on câu 1
        let anchor_gap = active_lyric_index(&synced, 4.5, 0);
        assert_eq!(anchor_gap, 0);
        assert_eq!(lyric_triplet_indices(synced.lines.len(), anchor_gap), (None, Some(0), Some(1)));

        // Final line 2: (Some(1), Some(2), None)
        let anchor_last = active_lyric_index(&synced, 11.0, 0);
        assert_eq!(anchor_last, 2);
        assert_eq!(lyric_triplet_indices(synced.lines.len(), anchor_last), (Some(1), Some(2), None));

        // Static sync clamps scroll cleanly
        let static_lyrics = Lyrics { sync: Sync::Static, ..synced };
        let static_anchor = active_lyric_index(&static_lyrics, 0.0, 99);
        assert_eq!(static_anchor, 2);
        assert_eq!(lyric_triplet_indices(static_lyrics.lines.len(), static_anchor), (Some(1), Some(2), None));
    }

    #[test]
    fn pairing_keeps_both_live_tasks_with_playing_media_first() {
        assert_eq!(
            live_activities(true, true, Some(Countdown), false, false),
            [Some(PlayMedia), Some(Countdown), None],
        );
        assert_eq!(
            live_activities(false, true, Some(Countdown), false, false),
            [Some(Countdown), Some(PlayMedia), None],
        );
    }

    #[test]
    fn timer_notice_can_coexist_with_media_and_expires_back_to_it() {
        assert_eq!(
            live_activities(true, true, Some(TimerFinished), false, false),
            [Some(TimerFinished), Some(PlayMedia), None],
        );
        assert_eq!(
            live_activities(true, true, None, false, false),
            [Some(PlayMedia), None, None],
        );
    }

    #[test]
    fn file_drag_has_priority_without_discarding_media_or_timer() {
        assert_eq!(
            live_activities(true, true, Some(Countdown), false, true),
            [Some(Shelf), Some(PlayMedia), Some(Countdown)],
        );
        let retained: Vec<_> = live_activities(false, false, Some(Countdown), true, false)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(retained, [Countdown, Shelf]);
    }

    #[test]
    fn smart_activities_surface_stopwatch_and_high_speed_transfer() {
        assert_eq!(
            smart_activities(false, false, None, true, false, false, true),
            [Some(Stopwatch), Some(NetTransfer), None],
        );
        assert_eq!(
            smart_activities(true, true, Some(Countdown), true, false, false, true),
            [Some(PlayMedia), Some(Countdown), Some(NetTransfer)],
        );
    }

    #[test]
    fn windows_activity_fills_spare_slots_without_displacing_a_drag_or_timer() {
        let state = WindowsActivities {
            todo_open: true,
            todo_hwnd: Some(11),
            email_open: true,
            email_unread: Some(3),
            email_hwnd: Some(22),
            ..WindowsActivities::default()
        };
        let mut concurrent = [Some(PlayMedia), Some(Countdown), Some(Shelf)];
        add_windows_activities(&mut concurrent, state, false);
        assert_eq!(concurrent, [Some(PlayMedia), Some(Countdown), Some(Windows(WindowsActivity::Todo))]);
        let mut dragging = [Some(Shelf), Some(PlayMedia), Some(Countdown)];
        add_windows_activities(&mut dragging, state, true);
        assert_eq!(dragging, [Some(Shelf), Some(PlayMedia), Some(Countdown)]);
        let mut idle = [None; 3];
        add_windows_activities(&mut idle, state, false);
        assert_eq!(idle, [
            Some(Windows(WindowsActivity::Todo)),
            Some(Windows(WindowsActivity::Email)),
            None,
        ]);
    }

    #[test]
    fn default_idle_widget_selects_expected_compact_mode() {
        let mut cfg = AppConfig::default();
        assert_eq!(default_idle_activity(&cfg, false), System);
        cfg.idle_widget = "ai_quota".into();
        assert_eq!(default_idle_activity(&cfg, false), AiQuota);
        cfg.idle_widget = "clock".into();
        assert_eq!(default_idle_activity(&cfg, false), Clock);
        cfg.idle_widget = "media".into();
        assert_eq!(default_idle_activity(&cfg, false), PlayMedia);
        cfg.idle_widget = "apps".into();
        assert_eq!(default_idle_activity(&cfg, false), AppsIdle);
    }

    #[test]
    fn secondary_carousel_pauses_loops_and_animates_only_live_activities() {
        let mut carousel = SecondaryCarousel::default();
        let tasks = [LiveCall, LiveDownload, Countdown];
        let start = Instant::now();
        assert_eq!(carousel.select(&tasks, start, false), Some(LiveCall));
        let switch_at = start + SECONDARY_DWELL;
        assert_eq!(carousel.select(&tasks, switch_at, false), Some(LiveDownload));
        assert_eq!(carousel.transition(switch_at), Some((LiveCall, 0.0)));
        assert_eq!(carousel.transition(switch_at + SECONDARY_TRANSITION / 2), Some((LiveCall, 0.5)));
        assert_eq!(carousel.transition(switch_at + SECONDARY_TRANSITION), None);

        let hovering = switch_at + SECONDARY_DWELL;
        assert_eq!(carousel.select(&tasks, hovering, true), Some(LiveDownload));
        assert_eq!(carousel.select(&tasks, hovering + SECONDARY_DWELL, false), Some(Countdown));
        assert_eq!(carousel.select(&tasks, hovering + SECONDARY_DWELL * 2, false), Some(LiveCall));

        assert_eq!(carousel.select(&[LiveDownload], hovering + SECONDARY_DWELL * 2, false), Some(LiveDownload));
        assert!(carousel.outgoing.is_none());
        assert!(carousel.next_at.is_none());
    }

    #[test]
    fn app_integrations_prioritize_calls_downloads_and_ai_without_displacing_drag() {
        let mut apps = ConnectedApps::default();
        apps.call = Some(ActiveCall {
            app_name: "Zoom".into(),
            title: "Zoom Meeting".into(),
            hwnd: 123,
            exe_path: None,
        });
        apps.download = Some(ActiveDownload {
            file_name: "build.zip".into(),
            bytes: 2048,
            bytes_per_sec: 1024,
        });
        let mut ai = AiQuotaState::default();
        ai.codex.active = true;
        ai.codex.installed = true;

        let mut concurrent = [Some(PlayMedia), None, None];
        add_app_integrations(&mut concurrent, &apps, &ai, false);
        assert_eq!(concurrent, [Some(PlayMedia), Some(LiveCall), Some(LiveDownload)]);

        let mut all = [None; MAX_COMPACT_ACTIVITIES];
        all[..3].copy_from_slice(&[Some(PlayMedia), Some(Countdown), Some(Shelf)]);
        add_app_integrations(&mut all, &apps, &ai, false);
        assert_eq!(all.into_iter().flatten().collect::<Vec<_>>(),
            [PlayMedia, LiveCall, Countdown, Shelf, LiveDownload, LiveAiAgent]);

        let mut with_timer = [Some(Countdown), Some(PlayMedia), Some(Shelf)];
        add_app_integrations(&mut with_timer, &apps, &ai, false);
        assert_eq!(with_timer, [Some(Countdown), Some(LiveCall), Some(PlayMedia)]);

        let mut with_room = [None, None, None];
        add_app_integrations(&mut with_room, &apps, &ai, false);
        assert_eq!(with_room[0], Some(LiveCall));
        assert!(with_room.contains(&Some(LiveDownload)));
        assert!(with_room.contains(&Some(LiveAiAgent)));

        let mut dragging = [Some(Shelf), Some(PlayMedia), None];
        add_app_integrations(&mut dragging, &apps, &ai, true);
        assert_eq!(dragging[0], Some(Shelf));
        assert_eq!(dragging[2], Some(LiveCall));
        let _ = AiProvider::Codex;
    }

    #[test]
    fn app_integrations_surface_windows_processes_without_hiding_ai_agents() {
        use crate::windows_activity::{ActiveWindowsProcess, WindowsProcessKind};

        let mut apps = ConnectedApps::default();
        apps.win_process = Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::FileTransfer,
            label: "Copying files".into(),
            detail: "Copying 4 items — 68% complete".into(),
            progress_pct: Some(68),
            hwnd: 999,
            exe_path: None,
        });
        let mut ai = AiQuotaState::default();
        ai.codex.active = true;
        ai.codex.active_sessions = 2;
        ai.claude.active = true;
        ai.claude.active_sessions = 1;

        let mut slots = [None, None, None];
        add_app_integrations(&mut slots, &apps, &ai, false);
        assert!(slots.contains(&Some(LiveWinProcess)));
        assert!(slots.contains(&Some(LiveAiAgent)));
        assert_eq!(ai.total_active_agents(), 3);
    }
}

#[cfg(test)]
mod shelf_tests {
    use super::*;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    #[test]
    fn shelf_drag_switches_from_an_internal_trash_to_a_native_file_drop() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        assert!(renderer.begin_frame(404, 216, 1.0));
        let paths = [String::from(r"C:\one.pdf"), String::from(r"C:\two.png")];
        let palette = ThemePalette::resolve("light", true, (0.0, 0.4, 0.8), None);
        let bounds = Rect::new(12.0, 46.0, 380.0, 158.0);

        let mut config = AppConfig::default();
        config.shelf_items.extend(paths.iter().enumerate().map(|(index, path)| crate::shelf::ShelfItem {
            id: index.to_string(),
            name: path.rsplit('\\').next().unwrap().into(),
            path: path.clone(),
            size_bytes: 0,
            size_label: "0 B".into(),
            ext: String::new(),
            is_dir: false,
            exists: true,
        }));
        let mut ui = UiController::new(200.0);
        ui.panel_reveal = Some(Rect::new(0.0, 0.0, 404.0, 216.0));
        ui.render_shelf_tab(&renderer, bounds.x, bounds.y, bounds.w, bounds.h, 1.0, &palette, &config, true);
        ui.on_pointer_down(50.0, 94.0);
        assert!(matches!(ui.update_tile_drag(58.0, 113.0), FileDragUpdate::Redraw));
        ui.render_shelf_tab(&renderer, bounds.x, bounds.y, bounds.w, bounds.h, 1.0, &palette, &config, true);
        assert!(matches!(ui.update_tile_drag(202.0, 190.0), FileDragUpdate::Redraw));
        assert!(ui.tile_trash_hot);
        assert!(matches!(ui.finish_tile_drag(202.0, 190.0),
            Some(FileTile { id, path }) if id == "0" && path == paths[0]));
        ui.on_pointer_down(126.0, 94.0);
        assert!(matches!(ui.update_tile_drag(126.0, -5.0),
            FileDragUpdate::Outside(FileTile { id, path }) if id == "1" && path == paths[1]));

        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn shelf_animation_restores_copies_and_cancellations_without_replaying_a_move() {
        let item = ShelfItem {
            id: "test_file".into(), name: "Sample.png".into(), path: r"C:\Sample.png".into(),
            size_bytes: 0, size_label: "0 B".into(), ext: "PNG".into(), is_dir: false, exists: true,
        };
        let mut ui = UiController::new(200.0);
        ui.shelf_view = Some(Rect::new(12.0, 46.0, 380.0, 158.0));
        ui.animate_shelf_additions(std::slice::from_ref(&item));
        assert_eq!(ui.shelf_arrivals[0].id, item.id);
        ui.begin_shelf_outbound(0, item.clone(), -6.0, 98.0);
        assert!(ui.shelf_departure_pending());
        assert!(ui.shelf_departures[0].offset.0 < 0.0);
        assert!(ui.shelf_arrivals.is_empty());
        ui.finish_shelf_outbound(true);
        assert!(!ui.shelf_departure_pending());
        assert_eq!(ui.shelf_arrivals[0].id, item.id);

        ui.begin_shelf_outbound(0, item.clone(), 53.0, -8.0);
        ui.animate_shelf_removal(0, item);
        assert_eq!(ui.shelf_departures.len(), 1, "a move uses the ongoing departure");
        ui.finish_shelf_outbound(false);
        assert!(ui.shelf_outbound.is_none());
        assert!(ui.shelf_arrivals.is_empty());
        ui.shelf_departures[0].start -= SHELF_EXIT_TIME;
        ui.step(false);
        assert!(!ui.shelf_departure_pending());
    }

    #[test]
    fn shelf_drag_updates_cursor_and_renders_floating_card_inside_panel() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        assert!(renderer.begin_frame(404, 216, 1.0));
        let palette = ThemePalette::resolve("dark", false, (0.0, 0.4, 0.8), None);
        let bounds = Rect::new(12.0, 46.0, 380.0, 158.0);
        let mut config = AppConfig::default();
        config.shelf_items.push(ShelfItem {
            id: "drag_me".into(),
            name: "Shot.png".into(),
            path: r"C:\Shot.png".into(),
            size_bytes: 0,
            size_label: "0 B".into(),
            ext: "PNG".into(),
            is_dir: false,
            exists: true,
        });

        let mut ui = UiController::new(200.0);
        ui.panel_reveal = Some(Rect::new(0.0, 0.0, 404.0, 216.0));
        ui.render_shelf_tab(&renderer, bounds.x, bounds.y, bounds.w, bounds.h, 1.0, &palette, &config, true);

        ui.on_pointer_down(50.0, 94.0);
        assert!(matches!(ui.update_tile_drag(185.0, 122.0), FileDragUpdate::Redraw));
        let drag = ui.tile_drag.as_ref().expect("active tile drag");
        assert!(drag.started);
        assert_eq!(drag.cursor, (185.0, 122.0));

        ui.render_shelf_tab(&renderer, bounds.x, bounds.y, bounds.w, bounds.h, 1.0, &palette, &config, true);
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        drop(renderer);
        unsafe { OleUninitialize() };
    }
}

#[cfg(test)]
mod media_layout_tests {
    use super::*;
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

    #[test]
    fn settled_alerts_use_deadlines_and_animated_media_surfaces_remain_live() {
        let mut ui = UiController::new(280.0);
        ui.compact = CompactActivity::PlayMedia;
        let alert = AlertBanner::screenshot(123);
        let expiry = alert.expires_at;
        ui.show_alert(alert);
        ui.sp_alert.snap(1.0);
        assert!(!ui.step(true).0);
        assert_eq!(ui.next_redraw_deadline(true), expiry);
        assert!(!ui.has_animated_media_surface(false));
        ui.set_alert_hover_paused(true);
        assert_eq!(ui.next_redraw_deadline(true), None);
        ui.lyrics_open = true;
        assert!(!ui.has_animated_media_surface(false));
        assert!(ui.has_animated_media_surface(true));
        ui.lyrics_open = false;
        ui.begin_expand(Some(Tab::Media));
        assert!(ui.has_motion());
        assert!(ui.has_animated_media_surface(false));
    }

    #[test]
    fn lyrics_show_five_or_more_lines_without_empty_ends() {
        let content = Rect::new(0.0, 0.0, 350.0, 125.0);
        for focus in [0.0, 1.0, 4.5, 10.0, 19.0] {
            let (center, range) = lyric_window(content, 20, focus, 22.0);
            assert!(range.len() >= 5);
            assert!(range.contains(&(focus.round() as usize)));
            assert!(center >= 11.0 && center <= 114.0);
        }
        assert_eq!(lyric_window(content, 2, 0.0, 22.0), (51.5, 0..2));
    }

    #[test]
    fn expanded_media_controls_move_into_the_taskbar_once_and_stay_clickable() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let mut media = MediaState::default();
        media.active = true;
        media.can_toggle = true;
        media.can_previous = true;
        media.can_next = true;
        let timer = TimerState::default();
        let stats = SystemStats::default();
        for (gap_width, lyrics, in_taskbar) in [(340, false, true), (340, true, true), (100, false, false)] {
            let gap = TaskbarGap {
                taskbar_left: 0, taskbar_top: 1032, taskbar_right: 1920, taskbar_bottom: 1080,
                gap_left: 600, gap_right: 600 + gap_width, dpi_scale: 1.0, detected_via_uia: true,
                ..TaskbarGap::default()
            };
            let bounds = crate::taskbar::compute_window_bounds(
                &gap, &config, true, EXPANDED_W_LOGICAL, EXPANDED_H_LOGICAL,
            );
            let mut ui = UiController::new(bounds.pill_width_logical as f32);
            ui.begin_expand(Some(Tab::Media));
            ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
            ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
            ui.lyrics_open = lyrics;
            assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
            ui.render(&mut renderer, &bounds, &config, &media, None, &stats, &timer, &gap,
                DockAppearance { system_light: true, taskbar_surface: None, accent: (0.0, 0.4, 0.8), thin_line_mode: false });
            unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
            let seam = (gap.taskbar_top - bounds.y) as f32;
            for action in [HitAction::MediaPrev, HitAction::MediaToggle, HitAction::MediaNext] {
                let mut hits = ui.hit_rects.iter().filter(|hit| hit.action == action);
                let hit = hits.next().unwrap().rect;
                assert!(hits.next().is_none(), "duplicated control for {action:?}");
                if in_taskbar {
                    assert!(hit.y >= seam && hit.y + hit.h <= bounds.height as f32);
                } else {
                    assert!(hit.y + hit.h <= seam, "narrow taskbar controls must remain in the panel");
                }
                let x = hit.x + hit.w / 2.0;
                let y = hit.y + hit.h / 2.0;
                ui.on_pointer_down(x, y);
                let commands = ui.on_pointer_up(x, y, &timer);
                assert!(matches!((&action, commands.as_slice()),
                    (HitAction::MediaPrev, [UiCommand::MediaPrev])
                    | (HitAction::MediaToggle, [UiCommand::MediaToggle])
                    | (HitAction::MediaNext, [UiCommand::MediaNext])));
            }
        }
        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn expanded_tabs_move_their_existing_controls_into_the_taskbar() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let gap = TaskbarGap {
            taskbar_left: 0, taskbar_top: 1032, taskbar_right: 1920, taskbar_bottom: 1080,
            gap_left: 600, gap_right: 880, dpi_scale: 1.0, detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap, &config, true, EXPANDED_W_LOGICAL, EXPANDED_H_LOGICAL,
        );
        let cases: &[(Tab, bool, &[HitAction])] = &[
            (Tab::Shelf, false, &[HitAction::ShelfAdd]),
            (Tab::Timer, false, &[HitAction::TimerToggle, HitAction::TimerReset]),
            (Tab::Timer, true, &[HitAction::StopwatchToggle, HitAction::StopwatchLap, HitAction::StopwatchReset]),
            (Tab::Apps, false, &[HitAction::AppAddFile, HitAction::AppAddFolder]),
        ];
        for (tab, stopwatch, actions) in cases {
            let mut timer = TimerState::default();
            timer.set_stopwatch_mode(*stopwatch);
            let mut ui = UiController::new(bounds.pill_width_logical as f32);
            ui.begin_expand(Some(*tab));
            ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
            ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
            assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
            ui.render(&mut renderer, &bounds, &config, &media, None, &stats, &timer, &gap,
                DockAppearance { system_light: true, taskbar_surface: None, accent: (0.0, 0.4, 0.8), thin_line_mode: false });
            unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
            for action in *actions {
                let mut hits = ui.hit_rects.iter().filter(|hit| hit.action == *action);
                let rect = hits.next().unwrap().rect;
                assert!(hits.next().is_none(), "duplicated action {action:?}");
                let seam = (gap.taskbar_top - bounds.y) as f32;
                if *tab == Tab::Shelf {
                    assert!(rect.y < seam && rect.y + rect.h > seam, "the drop area should cross the seam");
                    let panel = ui.surface_geometry(&bounds, gap.dpi_scale);
                    assert_eq!(rect.x, panel.panel_x + PANEL_INSET);
                    assert_eq!(rect.w, EXPANDED_W_LOGICAL as f32 - 2.0 * PANEL_INSET);
                    assert_eq!(rect.y, seam - EXPANDED_H_LOGICAL as f32 + PANEL_BODY_TOP);
                    assert_eq!(rect.y + rect.h, seam + bounds.taskbar_height_logical as f32 * 0.5);
                    let x = rect.x + rect.w * 0.5;
                    ui.on_pointer_down(x, seam + 11.0);
                    assert!(matches!(ui.on_pointer_up(x, seam + 11.0, &timer).as_slice(), [UiCommand::ShelfAddDialog]));
                } else {
                    assert!(rect.y >= seam && rect.y + rect.h <= bounds.height as f32);
                }
            }
            if *tab == Tab::Apps {
                for activity in WindowsActivity::ALL {
                    assert_eq!(ui.hit_rects.iter().filter(|hit| hit.action == HitAction::OpenWindowsActivity(activity)).count(), 1);
                }
            }
        }
        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn expanded_pill_anchor_keeps_invisible_hit_test_bridge_below_blend_tail() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 880,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.begin_expand(Some(Tab::Shelf));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        let seam = (gap.taskbar_top - bounds.y) as usize;
        let center_x = (ui.pill_rect.x + ui.pill_rect.w * 0.5).round() as usize;
        let below_tail_y = seam + 24;
        assert!(
            (1..=2).contains(&renderer.pixel_alpha(center_x, below_tail_y)),
            "taskbar pill anchor below blend tail must stay hit-testable yet visually invisible"
        );
        assert_eq!(
            renderer.pixel_alpha(2, below_tail_y),
            0,
            "taskbar area outside pill anchor must remain click-through"
        );

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn ai_quota_tab_renders_all_three_providers_and_taskbar_refresh() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 880,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.ai_quota.codex.installed = true;
        ui.ai_quota.codex.primary = Some(crate::ai_quota::QuotaWindow {
            label: "5h".into(),
            used_percent: 40.0,
            resets_at_unix: None,
        });
        ui.ai_quota.codex.primary_fill = Some(0.60);
        ui.ai_quota.antigravity.installed = true;
        ui.ai_quota.antigravity.primary = Some(crate::ai_quota::QuotaWindow {
            label: "5h".into(),
            used_percent: 25.0,
            resets_at_unix: None,
        });
        ui.ai_quota.antigravity.primary_fill = Some(0.75);
        ui.ai_quota.claude.installed = true;
        ui.ai_quota.claude.primary = Some(crate::ai_quota::QuotaWindow {
            label: "5h".into(),
            used_percent: 50.0,
            resets_at_unix: None,
        });
        ui.ai_quota.claude.primary_fill = Some(0.50);
        ui.begin_expand(Some(Tab::AiQuota));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        for provider in [AiProvider::Codex, AiProvider::Antigravity, AiProvider::Claude] {
            assert_eq!(
                ui.hit_rects
                    .iter()
                    .filter(|hit| hit.action == HitAction::OpenAiProvider(provider))
                    .count(),
                1
            );
        }
        let refresh = ui
            .hit_rects
            .iter()
            .find(|hit| hit.action == HitAction::RefreshAiQuota)
            .unwrap()
            .rect;
        let seam = (gap.taskbar_top - bounds.y) as f32;
        assert!(refresh.y >= seam && refresh.y + refresh.h <= bounds.height as f32);

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn ai_tab_hides_when_undetected_and_renders_only_detected_providers() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 880,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );

        // 1. Chat-only apps (Grok/ChatGPT/DeepSeek) and untracked desktop chat stay hidden from AI tab
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        let q5h = |used: f32| Some(crate::ai_quota::QuotaWindow {
            label: "5h".into(),
            used_percent: used,
            resets_at_unix: None,
        });
        ui.ai_quota.grok.window_open = true;
        ui.ai_quota.chatgpt.installed = true;
        ui.ai_quota.deepseek.primary = q5h(10.0);
        ui.ai_quota.deepseek.primary_fill = Some(0.90);
        ui.ai_quota.claude.window_open = true;
        assert!(!ui.visible_tabs().contains(&Tab::AiQuota));
        ui.begin_expand(Some(Tab::AiQuota));
        assert_eq!(ui.active_tab, Tab::Media);
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert_eq!(
            ui.hit_rects
                .iter()
                .filter(|hit| hit.action == HitAction::SelectTab(Tab::AiQuota))
                .count(),
            0
        );

        // 2. Active-trackable agents (even without numeric quota) render in panel; chat-only apps stay excluded
        ui.ai_quota.antigravity.installed = true;
        ui.ai_quota.antigravity.can_check_active = true;
        ui.ai_quota.antigravity.usage_headline = "Ready".into();
        ui.ai_quota.claude.installed = true;
        ui.ai_quota.claude.can_check_active = true;
        ui.ai_quota.claude.primary = q5h(30.0);
        ui.ai_quota.claude.primary_fill = Some(0.70);
        ui.ai_quota.cursor.installed = true;
        ui.ai_quota.cursor.can_check_active = true;
        ui.ai_quota.cursor.usage_headline = "Active".into();
        ui.ai_quota.cursor.active = true;
        assert!(ui.visible_tabs().contains(&Tab::AiQuota));
        ui.begin_expand(Some(Tab::AiQuota));
        assert_eq!(ui.active_tab, Tab::AiQuota);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let shown: Vec<AiProvider> = ui
            .hit_rects
            .iter()
            .filter_map(|h| match h.action {
                HitAction::OpenAiProvider(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(shown, vec![AiProvider::Antigravity, AiProvider::Claude, AiProvider::Cursor]);
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::RefreshAiQuota));

        // 3. Six trackable agents: renders scrollable viewport covering bottom agents across scroll
        ui.ai_quota.codex.installed = true;
        ui.ai_quota.codex.can_check_active = true;
        ui.ai_quota.codex.primary = q5h(10.0);
        ui.ai_quota.gemini.installed = true;
        ui.ai_quota.gemini.can_check_active = true;
        ui.ai_quota.gemini.usage_headline = "Ready".into();
        ui.ai_quota.copilot.installed = true;
        ui.ai_quota.copilot.can_check_active = true;
        ui.ai_quota.copilot.usage_headline = "Ready".into();
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::OpenAiProvider(AiProvider::Codex)));

        ui.on_wheel(-720.0, 0, 0, 0);
        assert!(ui.ai_scroll > 0.0);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::OpenAiProvider(AiProvider::Copilot)));
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::OpenAiProvider(AiProvider::Cursor)));
        assert!(!ui.hit_rects.iter().any(|h| matches!(
            h.action,
            HitAction::OpenAiProvider(AiProvider::ChatGpt | AiProvider::Grok | AiProvider::DeepSeek)
        )));

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn shelf_exposes_screenshot_and_paste_actions_when_populated() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let mut config = AppConfig::default();
        config.shelf_items.push(ShelfItem {
            id: "s1".into(),
            name: "shot.png".into(),
            path: r"C:\shot.png".into(),
            size_bytes: 100,
            size_label: "100 B".into(),
            ext: "PNG".into(),
            is_dir: false,
            exists: false,
        });
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 920,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.begin_expand(Some(Tab::Shelf));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        let seam = (gap.taskbar_top - bounds.y) as f32;
        for action in [HitAction::ShelfScreenshot, HitAction::ShelfPaste, HitAction::ShelfAdd] {
            let rect = ui
                .hit_rects
                .iter()
                .find(|hit| hit.action == action)
                .unwrap()
                .rect;
            assert!(rect.y >= seam && rect.y + rect.h <= bounds.height as f32);
        }

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn multi_agent_and_windows_process_render_cleanly() {
        use crate::windows_activity::{ActiveWindowsProcess, WindowsProcessKind};

        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 560,
            gap_right: 960,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            false,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.ai_quota.codex.active = true;
        ui.ai_quota.codex.active_sessions = 2;
        ui.ai_quota.codex.usage_headline = "40% left · 5h".into();
        ui.ai_quota.codex.primary_fill = Some(0.40);
        ui.ai_quota.antigravity.active = true;
        ui.ai_quota.antigravity.active_sessions = 1;
        ui.connected_apps.win_process = Some(ActiveWindowsProcess {
            kind: WindowsProcessKind::FileTransfer,
            label: "Copying files".into(),
            detail: "55% complete".into(),
            progress_pct: Some(55),
            hwnd: 555,
            exe_path: None,
        });
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(ui.ai_quota.total_active_agents() == 3);

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn compact_alert_banner_renders_info_and_action_modes_cleanly() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 560,
            gap_right: 960,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };

        // 1. Info-only banner (e.g. high CPU load, no action buttons)
        let mut ui = UiController::new(280.0);
        ui.show_alert(AlertBanner {
            id: "cpu_hot".into(),
            icon: AlertIcon::Glyph("\u{E9D9}"),
            tone: AlertTone::Danger,
            title: "CPU Overheating / High Load".into(),
            subtitle: "Sustained 95% usage".into(),
            badge: Some("95%".into()),
            actions: Vec::new(),
            expires_at: None,
            click_command: Some(AlertCommand::Dismiss),
        });
        ui.sp_alert.snap(1.0);
        let info_sz = ui.active_alert_canvas_size().unwrap();
        assert_eq!(info_sz, (ALERT_W_LOGICAL, ALERT_INFO_H_LOGICAL));
        assert!(info_sz.1 < EXPANDED_H_LOGICAL / 2);
        let bounds = crate::taskbar::compute_window_bounds(&gap, &config, true, info_sz.0, info_sz.1);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(ui.is_alert_visible());
        assert!(ui.hit_rects.iter().any(|h| matches!(h.action, HitAction::AlertAction(AlertCommand::Dismiss))));
        assert!(ui.hit_rects.iter().any(|h| matches!(h.action, HitAction::OpenPill(_))));
        let ar = ui.alert_rect.unwrap();
        assert!(ar.y + ar.h <= ui.pill_rect.y + 0.5);
        let info_title = ui.alert_title_rect.expect("info alert title rect");
        let info_badge = ui.alert_badge_rect.expect("info alert badge rect");
        let info_close = ui.hit_rects.iter()
            .find(|hit| hit.key.starts_with("alert_close_"))
            .expect("info close button")
            .rect;
        assert!((info_badge.y - info_title.y).abs() <= 1.5);
        assert!(info_badge.x >= info_title.x + info_title.w + 4.0);
        assert!(info_badge.x + info_badge.w <= info_close.x);

        let started = Instant::now();
        let screenshot = AlertBanner::screenshot(123);
        assert_eq!(screenshot.actions.len(), 1);
        assert_eq!(screenshot.actions[0].label, "Lưu vào Shelf");
        assert!(screenshot.subtitle.is_empty());
        assert!(screenshot.expires_at.unwrap() >= started + Duration::from_secs(12));
        ui.show_alert(screenshot);
        ui.sp_alert.snap(1.0);
        let (screenshot_w, screenshot_h) = ui.active_alert_canvas_size().unwrap();
        assert_eq!((screenshot_w, screenshot_h), (ALERT_W_LOGICAL, ALERT_INFO_H_LOGICAL));
        let screenshot_bounds = crate::taskbar::compute_window_bounds(
            &gap, &config, true, screenshot_w, screenshot_h,
        );
        assert!(renderer.begin_frame(screenshot_bounds.width, screenshot_bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer, &screenshot_bounds, &config, &media, None, &stats, &timer, &gap,
            DockAppearance {
                system_light: true, taskbar_surface: None, accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let screenshot = ui.alert_rect.unwrap();
        assert!(screenshot.y + screenshot.h <= ui.pill_rect.y + 0.5);
        assert!(ui.hit_rects.iter().any(|hit| hit.action == HitAction::OpenPill(ui.compact.tab())));
        assert!(!ui.hit_rects.iter().any(|hit| hit.key.starts_with("alert_body_")));
        let save = ui.hit_rects.iter()
            .find(|hit| hit.key.starts_with("alert_btn_"))
            .expect("screenshot save button")
            .rect;
        let close = ui.hit_rects.iter()
            .find(|hit| hit.key.starts_with("alert_close_"))
            .expect("screenshot close button")
            .rect;
        assert_eq!(save.h, 22.0);
        assert!(save.w < 100.0);
        assert!(save.x > screenshot.x + screenshot.w * 0.5);
        assert!(save.x + save.w < close.x);
        assert!((save.y + save.h * 0.5 - (close.y + close.h * 0.5)).abs() < 0.01);
        let (x, y) = (save.x + save.w * 0.5, save.y + save.h * 0.5);
        assert!(ui.is_pointer_over_alert(x, y));
        ui.set_alert_hover_paused(true);
        ui.alert.as_mut().unwrap().expires_at = Some(started);
        ui.step(false);
        assert!(!ui.alert_closing);
        ui.on_pointer_down(x, y);
        assert!(matches!(ui.on_pointer_up(x, y, &timer).as_slice(),
            [UiCommand::AlertAction(AlertCommand::SaveClipboardToShelf(123))]));
        ui.set_alert_hover_paused(false);
        ui.step(false);
        assert!(ui.alert_closing);

        // 2. Actionable banner (agent request Deny / Accept)
        let hook_path = PathBuf::from(r"C:\temp\req_1.json");
        ui.show_alert(AlertBanner {
            id: "agent_1".into(),
            icon: AlertIcon::AiProvider(AiProvider::Claude),
            tone: AlertTone::Info,
            title: "Claude · Run Command".into(),
            subtitle: "cargo test --release".into(),
            badge: Some("Request".into()),
            actions: vec![
                AlertButton {
                    label: "Deny".into(),
                    command: AlertCommand::AgentHookDecision {
                        path: hook_path.clone(),
                        id: "1".into(),
                        allow: false,
                    },
                },
                AlertButton {
                    label: "Accept".into(),
                    command: AlertCommand::AgentHookDecision {
                        path: hook_path,
                        id: "1".into(),
                        allow: true,
                    },
                },
            ],
            expires_at: None,
            click_command: None,
        });
        ui.sp_alert.snap(1.0);
        let act_sz = ui.active_alert_canvas_size().unwrap();
        assert_eq!(act_sz, (ALERT_ACTION_W_LOGICAL, ALERT_INFO_H_LOGICAL));
        let abounds = crate::taskbar::compute_window_bounds(&gap, &config, true, act_sz.0, act_sz.1);
        assert!(renderer.begin_frame(abounds.width, abounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &abounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: false,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(ui.hit_rects.iter().any(|h| matches!(h.action, HitAction::OpenPill(_))));
        let a_ar = ui.alert_rect.unwrap();
        assert!(a_ar.y + a_ar.h <= ui.pill_rect.y + 0.5);

        let accept_rect = ui
            .hit_rects
            .iter()
            .find(|h| {
                matches!(
                    h.action,
                    HitAction::AlertAction(AlertCommand::AgentHookDecision { allow: true, .. })
                )
            })
            .unwrap()
            .rect;
        let deny_rect = ui
            .hit_rects
            .iter()
            .find(|h| {
                matches!(
                    h.action,
                    HitAction::AlertAction(AlertCommand::AgentHookDecision { allow: false, .. })
                )
            })
            .unwrap()
            .rect;
        assert_eq!(accept_rect.h, save.h);
        assert_eq!(deny_rect.h, save.h);
        assert_eq!(accept_rect.y, deny_rect.y);
        assert!(deny_rect.x + deny_rect.w < accept_rect.x);
        assert!(deny_rect.x > a_ar.x + a_ar.w * 0.5);
        let act_title = ui.alert_title_rect.expect("actionable alert title rect");
        let act_badge = ui.alert_badge_rect.expect("actionable alert badge rect");
        assert!((act_badge.y - act_title.y).abs() <= 1.5);
        assert!(act_badge.x >= act_title.x + act_title.w + 4.0);
        assert!(act_badge.x + act_badge.w <= deny_rect.x);
        assert!(act_badge.y + act_badge.h <= deny_rect.y + deny_rect.h);
        ui.on_pointer_down(accept_rect.x + 5.0, accept_rect.y + 5.0);
        let cmds = ui.on_pointer_up(accept_rect.x + 5.0, accept_rect.y + 5.0, &timer);
        assert!(matches!(
            cmds.as_slice(),
            [UiCommand::AlertAction(AlertCommand::AgentHookDecision { allow: true, .. })]
        ));
        ui.on_pointer_down(deny_rect.x + 5.0, deny_rect.y + 5.0);
        let dcmds = ui.on_pointer_up(deny_rect.x + 5.0, deny_rect.y + 5.0, &timer);
        assert!(matches!(
            dcmds.as_slice(),
            [UiCommand::AlertAction(AlertCommand::AgentHookDecision { allow: false, .. })]
        ));

        // 3. Timer Finished banner: "Done" badge sits inline right of title (top row), never below buttons
        ui.show_alert(AlertBanner {
            id: "timer_done".into(),
            icon: AlertIcon::Glyph("\u{E73E}"),
            tone: AlertTone::Amber,
            title: "Timer Finished".into(),
            subtitle: "Pomodoro".into(),
            badge: Some("Done".into()),
            actions: vec![
                AlertButton {
                    label: "+5 min".into(),
                    command: AlertCommand::TimerAdd5m,
                },
                AlertButton {
                    label: "Dismiss".into(),
                    command: AlertCommand::Dismiss,
                },
            ],
            expires_at: None,
            click_command: None,
        });
        ui.sp_alert.snap(1.0);
        let t_sz = ui.active_alert_canvas_size().unwrap();
        assert_eq!(t_sz, (ALERT_ACTION_W_LOGICAL, ALERT_INFO_H_LOGICAL));
        let tbounds = crate::taskbar::compute_window_bounds(&gap, &config, true, t_sz.0, t_sz.1);
        assert!(renderer.begin_frame(tbounds.width, tbounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &tbounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let timer_title = ui.alert_title_rect.expect("timer title rect");
        let timer_badge = ui.alert_badge_rect.expect("timer Done badge rect");
        let add5_btn = ui
            .hit_rects
            .iter()
            .find(|h| h.action == HitAction::AlertAction(AlertCommand::TimerAdd5m))
            .unwrap()
            .rect;
        assert!((timer_badge.y - timer_title.y).abs() <= 1.5);
        assert!(timer_badge.x >= timer_title.x + timer_title.w + 4.0);
        assert!(timer_badge.x + timer_badge.w <= add5_btn.x);
        assert!(timer_badge.y + timer_badge.h <= add5_btn.y + add5_btn.h);

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn top_taskbar_panel_and_alert_open_downward_cleanly() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let mut media = MediaState::default();
        media.active = true;
        media.can_toggle = true;
        media.can_previous = true;
        media.can_next = true;
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 0,
            taskbar_right: 1920,
            taskbar_bottom: 48,
            gap_left: 200,
            gap_right: 780,
            dpi_scale: 1.0,
            detected_via_uia: true,
            edge: crate::taskbar::TaskbarEdge::Top,
            auto_hide: false,
            taskbar_hidden: false,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 1920,
            monitor_bottom: 1080,
            ..TaskbarGap::default()
        };

        // 1. Compact alert below top taskbar while pill stays inside 0..48
        let mut ui = UiController::new(280.0);
        ui.show_alert(AlertBanner {
            id: "top_alert".into(),
            icon: AlertIcon::Glyph("\u{E9D9}"),
            tone: AlertTone::Amber,
            title: "Battery Low".into(),
            subtitle: "14% remaining".into(),
            badge: Some("14%".into()),
            actions: Vec::new(),
            expires_at: None,
            click_command: Some(AlertCommand::Dismiss),
        });
        ui.sp_alert.snap(1.0);
        let sz = ui.active_alert_canvas_size().unwrap();
        let alert_bounds = crate::taskbar::compute_window_bounds(&gap, &config, true, sz.0, sz.1);
        assert!(renderer.begin_frame(alert_bounds.width, alert_bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &alert_bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let ar = ui.alert_rect.unwrap();
        assert!(ui.pill_rect.y + ui.pill_rect.h <= 48.0);
        assert!(ar.y >= 47.5, "top alert must expand downward below top taskbar");

        // 2. Expanded panel below top taskbar with controls inside top taskbar
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        ui.begin_expand(Some(Tab::Media));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let reveal = ui.panel_reveal.unwrap();
        assert!(reveal.y + reveal.h > 48.0);
        let toggle = ui
            .hit_rects
            .iter()
            .find(|h| h.action == HitAction::MediaToggle)
            .unwrap()
            .rect;
        assert!(toggle.y + toggle.h <= 48.0, "media controls stay inside top taskbar");

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn vertical_taskbars_render_inside_bar_with_seamless_horizontal_panels() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let mut media = MediaState::default();
        media.active = true;
        media.can_toggle = true;
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 0,
            taskbar_right: 72,
            taskbar_bottom: 1080,
            gap_left: 1200,
            gap_right: 1500,
            dpi_scale: 1.0,
            detected_via_uia: true,
            edge: crate::taskbar::TaskbarEdge::Left,
            auto_hide: false,
            taskbar_hidden: false,
            vertical_gap_top: 420,
            vertical_gap_bottom: 840,
            monitor_left: 0,
            monitor_top: 0,
            monitor_right: 1920,
            monitor_bottom: 1080,
            ..TaskbarGap::default()
        };

        // 1. Collapsed pill sits cleanly inside Left vertical taskbar and Alert seamlessly extends rightward
        let mut ui = UiController::new(64.0);
        ui.show_alert(AlertBanner {
            id: "left_alert".into(),
            icon: AlertIcon::Glyph("\u{E73E}"),
            tone: AlertTone::Info,
            title: "Timer Done".into(),
            subtitle: "Work session".into(),
            badge: Some("Done".into()),
            actions: Vec::new(),
            expires_at: None,
            click_command: Some(AlertCommand::Dismiss),
        });
        ui.sp_alert.snap(1.0);
        let sz = ui.active_alert_canvas_size().unwrap();
        let abounds = crate::taskbar::compute_window_bounds(&gap, &config, true, sz.0, sz.1);
        ui.sync_collapsed_size(abounds.pill_width_logical as f32, abounds.pill_height_logical as f32);
        assert!(renderer.begin_frame(abounds.width, abounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &abounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: false,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let ar = ui.alert_rect.unwrap();
        assert!(ui.pill_rect.x + ui.pill_rect.w <= 72.0, "pill stays inside left taskbar");
        assert!(ar.x >= 71.5, "alert opens rightward seamlessly out of left taskbar");

        // 2. Expanded panel seamlessly opens rightward out of Left taskbar with clickable controls
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        ui.begin_expand(Some(Tab::Media));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: false,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let toggle = ui
            .hit_rects
            .iter()
            .find(|h| h.action == HitAction::MediaToggle)
            .unwrap()
            .rect;
        let reveal = ui.panel_reveal.unwrap();
        assert!(reveal.x < 72.0 && reveal.x + reveal.w > 460.0);
        assert!(toggle.x >= 72.0 && toggle.y >= reveal.y && toggle.y + toggle.h <= reveal.y + reveal.h);

        // 3. Auto-hidden taskbar still uses floating alert & panel without overlap
        let mut hidden_gap = gap;
        hidden_gap.auto_hide = true;
        hidden_gap.taskbar_hidden = true;
        let fbounds = crate::taskbar::compute_window_bounds(
            &hidden_gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut fui = UiController::new(fbounds.pill_width_logical as f32);
        fui.begin_expand(Some(Tab::Media));
        fui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        fui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(fbounds.width, fbounds.height, hidden_gap.dpi_scale));
        fui.render(
            &mut renderer,
            &fbounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &hidden_gap,
            DockAppearance {
                system_light: false,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(fui.panel_reveal.is_some());

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn nothing_idle_leaves_rest_pill_invisible_yet_clickable() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let mut config = AppConfig::default();
        config.idle_mode = "fixed".into();
        config.idle_widget = "nothing".into();
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap::default();
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            false,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        let cx = (ui.pill_rect.x + ui.pill_rect.w * 0.5).round() as usize;
        let cy = (ui.pill_rect.y + ui.pill_rect.h * 0.5).round() as usize;
        assert!(
            renderer.pixel_alpha(cx, cy) <= 2,
            "Nothing idle pill at rest must paint zero visible content"
        );
        assert!(
            ui.hit_rects.iter().any(|h| matches!(h.action, HitAction::OpenPill(_))),
            "Nothing idle pill must stay clickable to open dock"
        );

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn custom_enabled_tabs_filter_and_reorder_the_sliding_tab_bar() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let mut config = AppConfig::default();
        config.enabled_tabs = vec!["timer".into(), "media".into(), "apps".into()];
        let media = MediaState::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 920,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.active_tab = Tab::Shelf; // disabled in config; render should fall back to first enabled tab
        ui.begin_expand(None);
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        assert_eq!(ui.active_tab, Tab::Timer);
        let tab_order: Vec<Tab> = ui
            .hit_rects
            .iter()
            .filter_map(|h| match h.action {
                HitAction::SelectTab(t) => Some(t),
                _ => None,
            })
            .collect();
        assert_eq!(tab_order, vec![Tab::Timer, Tab::Media, Tab::Apps]);

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn cover_flip_animation_transforms_and_triggers_on_track_change() {
        let start = compute_cover_flip(0.0, 1.0);
        assert!(!start.show_new);
        assert!((start.sx - 1.0).abs() < 0.001);
        assert!(start.shade_alpha < 0.01);

        let mid_fwd = compute_cover_flip(0.5, 1.0);
        let mid_back = compute_cover_flip(0.5, -1.0);
        assert!(mid_fwd.sx <= 0.05);
        assert!(mid_fwd.shade_alpha > 0.30);
        assert!(mid_fwd.skew_y.abs() > 0.05);
        assert!((mid_fwd.skew_y + mid_back.skew_y).abs() < 0.001);

        let end = compute_cover_flip(1.0, 1.0);
        assert!(end.show_new);
        assert!((end.sx - 1.0).abs() < 0.001);
        assert!(end.shade_alpha < 0.01);

        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 920,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.begin_expand(Some(Tab::Media));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);

        let mut media = MediaState::default();
        media.active = true;
        media.title = "First Track".into();
        media.artist = "Artist A".into();
        media.thumbnail_id = 10;
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!((ui.art_flip_progress - 1.0).abs() < 0.001);

        ui.set_media_flip_direction(-1.0);
        media.title = "Second Track".into();
        media.thumbnail_id = 11;
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert!(ui.art_flip_progress < 0.1);
        assert_eq!(ui.art_flip_dir, -1.0);
        assert_eq!(ui.art_flip_start_thumb_id, 10);

        for _ in 0..35 {
            let (needs, _) = ui.step(false);
            if ui.art_flip_progress >= 1.0 && !needs {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        assert!(ui.art_flip_progress >= 0.99);

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn media_scrub_and_active_transport_buttons_work_without_capability_flags() {
        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let mut media = MediaState::default();
        media.active = true;
        media.title = "Track".into();
        media.artist = "Singer".into();
        media.position_secs = 40.0;
        media.duration_secs = 200.0;
        media.is_playing = true;
        media.can_previous = false;
        media.can_next = false;
        media.can_toggle = false;
        media.can_seek = false;
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 920,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );
        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.begin_expand(Some(Tab::Media));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        for action in [
            HitAction::MediaPrev,
            HitAction::MediaToggle,
            HitAction::MediaNext,
            HitAction::MediaSeek,
        ] {
            assert!(
                ui.hit_rects.iter().any(|h| h.action == action),
                "missing hit rect for {action:?}"
            );
        }

        let bar = ui.media_seek_bar.unwrap();
        let seek_hit = ui
            .hit_rects
            .iter()
            .find(|h| h.action == HitAction::MediaSeek)
            .unwrap()
            .rect;
        ui.on_pointer_down(seek_hit.x + seek_hit.w * 0.25, seek_hit.y + seek_hit.h * 0.5);
        assert!(ui.is_media_scrubbing());
        assert!(ui.update_media_scrub(bar.x + bar.w * 0.75));
        let target = ui.finish_media_scrub(bar.x + bar.w * 0.75, media.duration_secs).unwrap();
        assert!((target - 150.0).abs() < 0.5);
        assert!(!ui.is_media_scrubbing());

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn discord_call_renders_card_taskbar_controls_and_header_quick_mute() {
        use crate::discord::{DiscordCallKind, DiscordCallState};

        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let config = AppConfig::default();
        let mut media = MediaState::default();
        media.active = true;
        media.is_playing = true;
        media.title = "Song".into();
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 920,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            true,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );

        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.windows_activities.discord_open = true;
        ui.windows_activities.discord_running = true;
        ui.windows_activities.discord_in_call = true;
        ui.connected_apps.discord.running = true;
        ui.connected_apps.discord.window_open = true;
        ui.connected_apps.discord.hwnd = Some(909);
        ui.connected_apps.call = Some(crate::windows_activity::ActiveCall {
            app_name: "Discord".into(),
            title: "#lounge · Dev".into(),
            hwnd: 909,
            exe_path: None,
        });
        ui.connected_apps.discord.call = Some(DiscordCallState {
            active: true,
            kind: DiscordCallKind::VoiceChannel,
            channel_label: Some("#lounge · Dev".into()),
            speakers: vec![crate::discord_voice::Speaker {
                name: "Friend".into(),
                avatar_path: "/embed/avatars/0.png".into(),
                avatar: None,
            }],
            streaming: false,
            camera_on: true,
            mic_muted: false,
            deafened: false,
            can_control_audio: true,
            mic_peak_pct: 40,
            output_peak_pct: 20,
            started_unix_secs: Some(crate::discord::now_unix_secs().saturating_sub(95)),
        });

        // 1. Expanded on Tab::Apps -> Discord call card + taskbar quick controls + 3 Windows cards
        ui.begin_expand(Some(Tab::Apps));
        ui.sp_w.snap(EXPANDED_W_LOGICAL as f32);
        ui.sp_h.snap(EXPANDED_H_LOGICAL as f32);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::DiscordToggleMute));
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::DiscordToggleDeafen));
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::OpenDiscord));
        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::OpenWindowsActivity(WindowsActivity::Discord)));

        let mute_btn = ui
            .hit_rects
            .iter()
            .find(|h| h.key == "discord_call_mute")
            .unwrap()
            .rect;
        ui.on_pointer_down(mute_btn.x + 5.0, mute_btn.y + 5.0);
        let cmds = ui.on_pointer_up(mute_btn.x + 5.0, mute_btn.y + 5.0, &timer);
        assert!(matches!(cmds.as_slice(), [UiCommand::DiscordToggleMute]));

        // 2. Switched to Tab::Media -> Header Live Capsule exposes 1-click Mute button for Discord
        ui.begin_expand(Some(Tab::Media));
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();

        assert!(ui.hit_rects.iter().any(|h| h.action == HitAction::DiscordToggleMute && h.key.starts_with("hdr_cap_tog_")));
        assert_eq!(ui.compact, CompactActivity::PlayMedia);
        let (right, badge) = ui.compact_secondary.expect("Discord badge");
        assert_eq!(right, CompactActivity::LiveCall);
        assert!(badge.x > ui.pill_rect.x + ui.pill_rect.w * 0.5);

        drop(renderer);
        unsafe { OleUninitialize() };
    }

    #[test]
    fn renders_ai_dual_ring_thin_line_fullscreen_and_clipboard_banner() {
        use crate::ai_quota::{QuotaWindow, now_unix_secs};

        unsafe { OleInitialize(None) }.unwrap();
        let mut renderer = D2dRenderer::new().unwrap();
        let mut config = AppConfig::default();
        config.idle_mode = "fixed".into();
        config.idle_widget = "ai_quota".into();
        config.pill_width = 280;

        let mut media = MediaState::default();
        media.active = true;
        media.is_playing = true;
        media.duration_secs = 200.0;
        media.position_secs = 100.0;
        let stats = SystemStats::default();
        let timer = TimerState::default();
        let gap = TaskbarGap {
            taskbar_left: 0,
            taskbar_top: 1032,
            taskbar_right: 1920,
            taskbar_bottom: 1080,
            gap_left: 600,
            gap_right: 980,
            dpi_scale: 1.0,
            detected_via_uia: true,
            ..TaskbarGap::default()
        };
        let bounds = crate::taskbar::compute_window_bounds(
            &gap,
            &config,
            false,
            EXPANDED_W_LOGICAL,
            EXPANDED_H_LOGICAL,
        );

        let mut ui = UiController::new(bounds.pill_width_logical as f32);
        ui.ai_quota.codex.installed = true;
        ui.ai_quota.codex.can_check_active = true;
        ui.ai_quota.codex.primary = Some(QuotaWindow {
            label: "5h".into(),
            used_percent: 30.0,
            resets_at_unix: Some(now_unix_secs() + 3600),
        });
        ui.ai_quota.codex.secondary = Some(QuotaWindow {
            label: "7d".into(),
            used_percent: 45.0,
            resets_at_unix: Some(now_unix_secs() + 86400),
        });

        // 1. Collapsed AI Quota pill renders concentric 5h + 7d dual-ring cleanly
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        assert_eq!(ui.compact, CompactActivity::AiQuota);

        // 2. Thin-line fullscreen mode registers clickable edge strip
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: false,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: true,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let thin_hit = ui
            .hit_rects
            .iter()
            .find(|h| h.key == "pill")
            .expect("thin line hit rect");
        assert!(thin_hit.rect.h <= 12.0);

        ui.show_alert(AlertBanner::notice(
            "clipboard_color",
            AlertIcon::ColorSwatch(0x58, 0x65, 0xF2),
            AlertTone::Info,
            "#5865F2",
            "RGB(88, 101, 242)",
            Duration::from_secs(3),
            AlertCommand::OpenTab(Tab::Shelf),
        ));
        ui.sp_alert.snap(1.0);
        let (w, h) = ui.active_alert_canvas_size().unwrap();
        let bounds = crate::taskbar::compute_window_bounds(&gap, &config, true, w, h);
        assert!(renderer.begin_frame(bounds.width, bounds.height, gap.dpi_scale));
        ui.render(
            &mut renderer,
            &bounds,
            &config,
            &media,
            None,
            &stats,
            &timer,
            &gap,
            DockAppearance {
                system_light: true,
                taskbar_surface: None,
                accent: (0.0, 0.4, 0.8),
                thin_line_mode: false,
            },
        );
        unsafe { renderer.rt.EndDraw(None, None) }.unwrap();
        let preview_hit = ui
            .hit_rects
            .iter()
            .find(|hit| hit.action == HitAction::AlertAction(AlertCommand::OpenTab(Tab::Shelf)))
            .expect("clipboard preview hit rect")
            .rect;
        let dock_hit = ui.hit_rects.iter().find(|hit| hit.key == "pill").unwrap();
        assert_eq!(dock_hit.action, HitAction::OpenPill(Tab::AiQuota));
        assert!(preview_hit.y + preview_hit.h < dock_hit.rect.y);
        ui.on_pointer_down(preview_hit.x + 8.0, preview_hit.y + 8.0);
        let cmds = ui.on_pointer_up(preview_hit.x + 8.0, preview_hit.y + 8.0, &timer);
        assert!(matches!(cmds.as_slice(), [UiCommand::AlertAction(AlertCommand::OpenTab(Tab::Shelf))]));

        drop(renderer);
        unsafe { OleUninitialize() };
    }
}
