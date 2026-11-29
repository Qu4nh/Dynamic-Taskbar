use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

const TAIL_READ_BYTES: usize = 64 * 1024;
const CODEX_TAIL_READ_BYTES: usize = 256 * 1024;
const ACTIVE_THRESHOLD_SECS: u64 = 20;
const FIVE_HOURS_SECS: u64 = 5 * 3600;
const ONE_DAY_SECS: u64 = 24 * 3600;
const MAX_RECENT_FILES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AiProvider {
    Codex,
    Antigravity,
    Claude,
    ChatGpt,
    Gemini,
    Grok,
    DeepSeek,
    Cursor,
    Copilot,
}

impl AiProvider {
    pub const ALL: [AiProvider; 9] = [
        Self::Codex,
        Self::Antigravity,
        Self::Claude,
        Self::ChatGpt,
        Self::Gemini,
        Self::Grok,
        Self::DeepSeek,
        Self::Cursor,
        Self::Copilot,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
            Self::Claude => "Claude",
            Self::ChatGpt => "ChatGPT",
            Self::Gemini => "Gemini CLI",
            Self::Grok => "Grok",
            Self::DeepSeek => "DeepSeek",
            Self::Cursor => "Cursor",
            Self::Copilot => "Copilot CLI",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Antigravity => "AGY",
            Self::Claude => "Claude",
            Self::ChatGpt => "GPT",
            Self::Gemini => "Gemini",
            Self::Grok => "Grok",
            Self::DeepSeek => "DeepSeek",
            Self::Cursor => "Cursor",
            Self::Copilot => "Copilot",
        }
    }

    pub fn config_key(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::ChatGpt => "chatgpt",
            Self::Gemini => "gemini",
            Self::Grok => "grok",
            Self::DeepSeek => "deepseek",
            Self::Cursor => "cursor",
            Self::Copilot => "copilot",
        }
    }

    pub fn usage_url(self) -> &'static str {
        match self {
            Self::Codex => "https://chatgpt.com/codex/settings/usage",
            Self::Antigravity => "https://antigravity.google",
            Self::Claude => "https://claude.ai/settings/usage",
            Self::ChatGpt => "https://chatgpt.com/",
            Self::Gemini => "https://gemini.google.com/",
            Self::Grok => "https://grok.com/",
            Self::DeepSeek => "https://chat.deepseek.com/",
            Self::Cursor => "https://www.cursor.com/settings",
            Self::Copilot => "https://github.com/settings/copilot",
        }
    }

    pub fn from_config_key(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(Self::Codex),
            "antigravity" | "agy" => Some(Self::Antigravity),
            "claude" | "claude_code" | "claude-code" => Some(Self::Claude),
            "chatgpt" | "gpt" => Some(Self::ChatGpt),
            "gemini" | "gemini_cli" | "gemini-cli" => Some(Self::Gemini),
            "grok" => Some(Self::Grok),
            "deepseek" | "deep_seek" | "deep-seek" => Some(Self::DeepSeek),
            "cursor" => Some(Self::Cursor),
            "copilot" | "github_copilot" | "github-copilot" => Some(Self::Copilot),
            _ => None,
        }
    }

    pub fn is_chat_only(self) -> bool {
        matches!(self, Self::ChatGpt | Self::Grok | Self::DeepSeek)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub label: String,
    pub used_percent: f32,
    pub resets_at_unix: Option<u64>,
}

impl QuotaWindow {
    pub fn remaining_percent(&self) -> f32 {
        (100.0 - self.used_percent).clamp(0.0, 100.0)
    }

    pub fn window_minutes_approx(&self) -> Option<u64> {
        let lower = self.label.trim().to_ascii_lowercase();
        if let Some(h) = lower.strip_suffix('h') {
            return h.trim().parse::<u64>().ok().map(|v| v * 60);
        }
        if let Some(d) = lower.strip_suffix('d') {
            return d.trim().parse::<u64>().ok().map(|v| v * 1440);
        }
        if let Some(m) = lower.strip_suffix('m') {
            return m.trim().parse::<u64>().ok();
        }
        None
    }

    pub fn is_five_hour(&self) -> bool {
        self.window_minutes_approx() == Some(300)
    }
}

fn prioritize_five_hour_windows(
    primary: Option<QuotaWindow>,
    secondary: Option<QuotaWindow>,
) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    match (primary, secondary) {
        (Some(p), Some(s)) => {
            let prefer_s = if s.is_five_hour() && !p.is_five_hour() {
                true
            } else if p.is_five_hour() {
                false
            } else {
                match (p.window_minutes_approx(), s.window_minutes_approx()) {
                    (Some(pm), Some(sm)) => sm < pm,
                    _ => false,
                }
            };
            if prefer_s {
                (Some(s), Some(p))
            } else {
                (Some(p), Some(s))
            }
        }
        (None, Some(s)) => (Some(s), None),
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderQuota {
    pub provider: AiProvider,
    pub installed: bool,
    pub can_check_active: bool,
    pub window_open: bool,
    pub active: bool,
    pub active_sessions: u32,
    pub plan: Option<String>,
    pub primary: Option<QuotaWindow>,
    pub secondary: Option<QuotaWindow>,
    pub usage_headline: String,
    pub detail: String,
    pub primary_fill: Option<f32>,
    pub updated_at_unix: Option<u64>,
}

impl ProviderQuota {
    pub fn empty(provider: AiProvider) -> Self {
        Self {
            provider,
            installed: false,
            can_check_active: false,
            window_open: false,
            active: false,
            active_sessions: 0,
            plan: None,
            primary: None,
            secondary: None,
            usage_headline: "Not detected".to_string(),
            detail: "Local session not found".to_string(),
            primary_fill: None,
            updated_at_unix: None,
        }
    }

    pub fn is_detected(&self) -> bool {
        self.installed
            || self.can_check_active
            || self.window_open
            || self.active
            || self.active_sessions > 0
            || self.primary.is_some()
            || self.secondary.is_some()
            || self.primary_fill.is_some()
            || self.updated_at_unix.is_some()
    }

    pub fn has_quota(&self) -> bool {
        self.primary.is_some() || self.secondary.is_some() || self.primary_fill.is_some()
    }

    pub fn show_in_panel(&self) -> bool {
        !self.provider.is_chat_only()
            && (self.can_check_active
                || self.active
                || self.active_sessions > 0
                || self.has_quota())
    }

    pub fn preferred_window(&self) -> Option<&QuotaWindow> {
        if self.primary.as_ref().is_some_and(QuotaWindow::is_five_hour) {
            self.primary.as_ref()
        } else if self.secondary.as_ref().is_some_and(QuotaWindow::is_five_hour) {
            self.secondary.as_ref()
        } else {
            self.primary.as_ref().or(self.secondary.as_ref())
        }
    }

    pub fn effective_quota_fill(&self) -> Option<f32> {
        self.preferred_window()
            .map(|w| (w.remaining_percent() / 100.0).clamp(0.0, 1.0))
            .or(self.primary_fill)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AiQuotaState {
    pub codex: ProviderQuota,
    pub antigravity: ProviderQuota,
    pub claude: ProviderQuota,
    pub chatgpt: ProviderQuota,
    pub gemini: ProviderQuota,
    pub grok: ProviderQuota,
    pub deepseek: ProviderQuota,
    pub cursor: ProviderQuota,
    pub copilot: ProviderQuota,
}

impl Default for AiQuotaState {
    fn default() -> Self {
        Self {
            codex: ProviderQuota::empty(AiProvider::Codex),
            antigravity: ProviderQuota::empty(AiProvider::Antigravity),
            claude: ProviderQuota::empty(AiProvider::Claude),
            chatgpt: ProviderQuota::empty(AiProvider::ChatGpt),
            gemini: ProviderQuota::empty(AiProvider::Gemini),
            grok: ProviderQuota::empty(AiProvider::Grok),
            deepseek: ProviderQuota::empty(AiProvider::DeepSeek),
            cursor: ProviderQuota::empty(AiProvider::Cursor),
            copilot: ProviderQuota::empty(AiProvider::Copilot),
        }
    }
}

impl AiQuotaState {
    pub fn providers(&self) -> [&ProviderQuota; 9] {
        [
            &self.codex,
            &self.antigravity,
            &self.claude,
            &self.chatgpt,
            &self.gemini,
            &self.grok,
            &self.deepseek,
            &self.cursor,
            &self.copilot,
        ]
    }

    pub fn provider(&self, kind: AiProvider) -> &ProviderQuota {
        match kind {
            AiProvider::Codex => &self.codex,
            AiProvider::Antigravity => &self.antigravity,
            AiProvider::Claude => &self.claude,
            AiProvider::ChatGpt => &self.chatgpt,
            AiProvider::Gemini => &self.gemini,
            AiProvider::Grok => &self.grok,
            AiProvider::DeepSeek => &self.deepseek,
            AiProvider::Cursor => &self.cursor,
            AiProvider::Copilot => &self.copilot,
        }
    }

    pub fn provider_mut(&mut self, kind: AiProvider) -> &mut ProviderQuota {
        match kind {
            AiProvider::Codex => &mut self.codex,
            AiProvider::Antigravity => &mut self.antigravity,
            AiProvider::Claude => &mut self.claude,
            AiProvider::ChatGpt => &mut self.chatgpt,
            AiProvider::Gemini => &mut self.gemini,
            AiProvider::Grok => &mut self.grok,
            AiProvider::DeepSeek => &mut self.deepseek,
            AiProvider::Cursor => &mut self.cursor,
            AiProvider::Copilot => &mut self.copilot,
        }
    }

    #[allow(dead_code)]
    pub fn detected_providers(&self) -> Vec<&ProviderQuota> {
        self.providers()
            .into_iter()
            .filter(|p| p.is_detected())
            .collect()
    }

    #[allow(dead_code)]
    pub fn has_detected_providers(&self) -> bool {
        self.providers().into_iter().any(|p| p.is_detected())
    }

    pub fn quota_providers(&self) -> Vec<&ProviderQuota> {
        self.providers()
            .into_iter()
            .filter(|p| !p.provider.is_chat_only() && p.has_quota())
            .collect()
    }

    #[allow(dead_code)]
    pub fn has_quota_providers(&self) -> bool {
        self.providers()
            .into_iter()
            .any(|p| !p.provider.is_chat_only() && p.has_quota())
    }

    pub fn panel_providers(&self) -> Vec<&ProviderQuota> {
        self.providers()
            .into_iter()
            .filter(|p| p.show_in_panel())
            .collect()
    }

    pub fn has_panel_providers(&self) -> bool {
        self.providers().into_iter().any(|p| p.show_in_panel())
    }

    pub fn active_provider(&self) -> Option<&ProviderQuota> {
        self.providers()
            .into_iter()
            .find(|p| p.active || p.active_sessions > 0)
    }

    pub fn active_providers(&self) -> Vec<&ProviderQuota> {
        self.providers()
            .into_iter()
            .filter(|p| p.active || p.active_sessions > 0)
            .collect()
    }

    pub fn total_active_agents(&self) -> u32 {
        self.providers()
            .into_iter()
            .map(|p| p.active_sessions.max(u32::from(p.active)))
            .sum()
    }

    pub fn merge_running_apps(&mut self, apps: &crate::windows_activity::ConnectedApps) {
        for kind in AiProvider::ALL {
            let open = apps.ai_window(kind).is_some();
            let p = self.provider_mut(kind);
            p.window_open = open;
            if open && !p.installed && p.primary.is_none() && p.updated_at_unix.is_none() {
                p.usage_headline = "Open".to_string();
                p.detail = "Window detected".to_string();
            } else if !open && !p.installed && p.primary.is_none() && p.updated_at_unix.is_none() {
                p.usage_headline = "Not detected".to_string();
                p.detail = "Local session not found".to_string();
            }
        }
    }

    pub fn active_pill_summary(&self) -> Option<(String, String)> {
        let active = self.active_providers();
        if active.is_empty() {
            return None;
        }
        if active.len() == 1 {
            let p = active[0];
            let sessions = p.active_sessions.max(1);
            let title = if sessions >= 2 {
                format!("{} · {sessions} agents", p.provider.label())
            } else {
                format!("{} · Active", p.provider.label())
            };
            let sub = format!("{} · {}", p.usage_headline, p.detail);
            return Some((title, sub));
        }
        let total = self.total_active_agents();
        let names: Vec<String> = active
            .iter()
            .map(|p| {
                let sessions = p.active_sessions.max(1);
                if sessions >= 2 {
                    format!("{}({sessions})", p.provider.short_label())
                } else {
                    p.provider.short_label().to_string()
                }
            })
            .collect();
        let stats: Vec<String> = active
            .iter()
            .map(|p| {
                if let Some(win) = p.preferred_window() {
                    format!("{} {:.0}% left", p.provider.short_label(), win.remaining_percent())
                } else {
                    let short = p
                        .usage_headline
                        .replace(" turns · 5h", "t")
                        .replace(" tok · 5h", "");
                    format!("{} {}", p.provider.short_label(), short)
                }
            })
            .collect();
        Some((
            format!("{total} AI agents · {}", names.join(" + ")),
            stats.join(" · "),
        ))
    }

    #[allow(dead_code)]
    pub fn preferred_quota<'a>(&'a self, primary: &str) -> Option<&'a ProviderQuota> {
        if primary != "auto" {
            if let Some(kind) = AiProvider::from_config_key(primary) {
                let cand = self.provider(kind);
                if !cand.provider.is_chat_only() && cand.has_quota() {
                    return Some(cand);
                }
            }
        }
        let quota_list = self.quota_providers();
        quota_list
            .iter()
            .copied()
            .find(|p| p.active || p.active_sessions > 0)
            .or_else(|| {
                quota_list
                    .iter()
                    .copied()
                    .find(|p| p.preferred_window().is_some_and(QuotaWindow::is_five_hour))
            })
            .or_else(|| quota_list.into_iter().next())
    }

    pub fn preferred_panel<'a>(&'a self, primary: &str) -> Option<&'a ProviderQuota> {
        if primary != "auto" {
            if let Some(kind) = AiProvider::from_config_key(primary) {
                let cand = self.provider(kind);
                if cand.show_in_panel() {
                    return Some(cand);
                }
            }
        }
        let list = self.panel_providers();
        list.iter()
            .copied()
            .find(|p| p.active || p.active_sessions > 0)
            .or_else(|| {
                list.iter()
                    .copied()
                    .find(|p| p.preferred_window().is_some_and(QuotaWindow::is_five_hour))
            })
            .or_else(|| list.iter().copied().find(|p| p.has_quota()))
            .or_else(|| list.into_iter().next())
    }

    pub fn preferred<'a>(&'a self, primary: &str) -> &'a ProviderQuota {
        self.preferred_panel(primary).unwrap_or(&self.codex)
    }

    pub fn compact_pill_summary(&self, primary: &str, now_unix: u64) -> (String, String) {
        let quota_list = self.quota_providers();
        if primary != "auto" {
            if let Some(kind) = AiProvider::from_config_key(primary) {
                let chosen = self.provider(kind);
                if chosen.show_in_panel()
                    && (chosen.has_quota() || quota_list.is_empty() || chosen.can_check_active)
                {
                    return format_single_provider_pill(chosen, now_unix);
                }
            }
        }

        if quota_list.is_empty() {
            let panel = self.panel_providers();
            if panel.is_empty() {
                return (
                    "No trackable AI agent".to_string(),
                    "No local AI agent activity detected".to_string(),
                );
            }
            if panel.len() == 1 {
                return format_single_provider_pill(panel[0], now_unix);
            }
            let focus = self.preferred_panel(primary).unwrap_or(panel[0]);
            let parts: Vec<String> = panel
                .iter()
                .map(|p| format!("{} {}", p.provider.short_label(), p.usage_headline))
                .collect();
            return (parts.join(" · "), format_single_provider_pill(focus, now_unix).1);
        }

        let mut parts: Vec<String> = Vec::new();
        for p in &quota_list {
            if let Some(win) = p.preferred_window() {
                parts.push(format!(
                    "{} {:.0}% {} left",
                    p.provider.short_label(),
                    win.remaining_percent(),
                    win.label
                ));
            } else if let Some(fill) = p.effective_quota_fill() {
                parts.push(format!(
                    "{} {:.0}% left",
                    p.provider.short_label(),
                    (fill * 100.0).clamp(0.0, 100.0)
                ));
            }
        }

        let focus = self.preferred_quota(primary).unwrap_or(quota_list[0]);
        let title = if parts.len() <= 1 {
            format_single_provider_pill(focus, now_unix).0
        } else {
            parts.join(" · ")
        };

        let subtitle = format_single_provider_pill(focus, now_unix).1;
        (title, subtitle)
    }

    pub fn source_summary(&self) -> String {
        let list = self.panel_providers();
        if list.is_empty() {
            return "No trackable AI agent detected on this PC".to_string();
        }
        list.into_iter()
            .map(|p| {
                let state = if let Some(win) = p.preferred_window() {
                    format!("{:.0}% {} left", win.remaining_percent(), win.label)
                } else if let Some(fill) = p.effective_quota_fill() {
                    format!("{:.0}% left", (fill * 100.0).clamp(0.0, 100.0))
                } else {
                    p.usage_headline.clone()
                };
                format!("{}: {state}", p.provider.short_label())
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn format_single_provider_pill(focus: &ProviderQuota, now_unix: u64) -> (String, String) {
    if let Some(win) = focus.preferred_window() {
        let rem = win.remaining_percent();
        let title = format!("{} · {:.0}% left · {}", focus.provider.label(), rem, win.label);
        let mut sub = format!("{} {:.0}% left · {}", focus.provider.short_label(), rem, win.label);
        if let Some(resets) = win.resets_at_unix {
            sub.push_str(&format!(" · resets {}", format_reset_remaining(resets, now_unix)));
        }
        let other = focus
            .secondary
            .as_ref()
            .filter(|w| Some(*w) != Some(win))
            .or_else(|| focus.primary.as_ref().filter(|w| Some(*w) != Some(win)));
        if let Some(sec) = other {
            sub.push_str(&format!(" · {} {:.0}% left", sec.label, sec.remaining_percent()));
        }
        (title, sub)
    } else {
        (
            format!("{} · {}", focus.provider.label(), focus.usage_headline),
            focus.detail.clone(),
        )
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn format_reset_remaining(resets_at_unix: u64, now_unix: u64) -> String {
    if resets_at_unix <= now_unix {
        return "Reset".to_string();
    }
    let rem = resets_at_unix - now_unix;
    let days = rem / 86_400;
    let hours = (rem % 86_400) / 3600;
    let mins = (rem % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{}m", mins.max(1))
    }
}

pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{}K", (n as f64 / 1_000.0).round() as u64)
    } else {
        n.to_string()
    }
}

/// Parses an RFC3339 / ISO-8601 timestamp like `2026-11-26T13:38:36.329Z` or `+07:00` into Unix seconds.
pub fn parse_iso8601_unix(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let b = s.as_bytes();
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') || (b.get(10) != Some(&b'T') && b.get(10) != Some(&b' ')) {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: u32 = s.get(11..13)?.parse().ok()?;
    let min: u32 = s.get(14..16)?.parse().ok()?;
    let sec: u32 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour >= 24 || min >= 60 || sec >= 60 {
        return None;
    }

    let days = days_from_civil(year, month, day)?;
    let mut ts = days * 86_400 + i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec);

    let rest = &s[19..];
    let rest = if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        &after_dot[digits..]
    } else {
        rest
    };

    if !rest.is_empty() && !rest.starts_with('Z') && !rest.starts_with('z') {
        let sign = match rest.as_bytes().first().copied() {
            Some(b'+') => 1i64,
            Some(b'-') => -1i64,
            _ => return None,
        };
        let tz = &rest[1..];
        let (oh, om) = if let Some((h, m)) = tz.split_once(':') {
            (h.parse::<i64>().ok()?, m.get(0..2)?.parse::<i64>().ok()?)
        } else if tz.len() >= 4 {
            (tz.get(0..2)?.parse::<i64>().ok()?, tz.get(2..4)?.parse::<i64>().ok()?)
        } else {
            return None;
        };
        ts -= sign * (oh * 3600 + om * 60);
    }

    u64::try_from(ts).ok()
}

fn days_from_civil(y: i64, m: u32, d: u32) -> Option<i64> {
    if y < 1970 {
        return None;
    }
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m_adj = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

pub fn collect_all() -> AiQuotaState {
    let Some(home) = dirs::home_dir() else {
        return AiQuotaState::default();
    };
    let now_unix = now_unix_secs();
    let shared_override = shared_override_path().and_then(|p| read_json_file(&p));
    let local = dirs::data_local_dir();
    let roaming = dirs::config_dir();

    let opt_paths = |items: &[Option<PathBuf>]| -> Vec<PathBuf> {
        items.iter().filter_map(|p| p.clone()).collect()
    };

    let ov_for = |kind: AiProvider| shared_override.as_ref().and_then(|v| v.get(kind.config_key()));

    AiQuotaState {
        codex: collect_codex(&home, now_unix, shared_override.as_ref()),
        antigravity: collect_antigravity(&home, now_unix, shared_override.as_ref()),
        claude: collect_claude(&home, now_unix, shared_override.as_ref()),
        chatgpt: collect_simple_provider(
            AiProvider::ChatGpt,
            &opt_paths(&[
                local.as_ref().map(|d| d.join("Programs").join("ChatGPT")),
                roaming.as_ref().map(|d| d.join("ChatGPT")),
                Some(home.join(".chatgpt")),
            ]),
            ov_for(AiProvider::ChatGpt),
            now_unix,
        ),
        gemini: collect_gemini_cli(&home, now_unix, ov_for(AiProvider::Gemini)),
        grok: collect_simple_provider(
            AiProvider::Grok,
            &opt_paths(&[
                Some(home.join(".grok")),
                local.as_ref().map(|d| d.join("Programs").join("Grok")),
                roaming.as_ref().map(|d| d.join("Grok")),
            ]),
            ov_for(AiProvider::Grok),
            now_unix,
        ),
        deepseek: collect_simple_provider(
            AiProvider::DeepSeek,
            &opt_paths(&[
                Some(home.join(".deepseek")),
                local.as_ref().map(|d| d.join("Programs").join("DeepSeek")),
                roaming.as_ref().map(|d| d.join("DeepSeek")),
            ]),
            ov_for(AiProvider::DeepSeek),
            now_unix,
        ),
        cursor: collect_cursor(&home, roaming.as_deref(), local.as_deref(), now_unix, ov_for(AiProvider::Cursor)),
        copilot: collect_copilot(&home, now_unix, ov_for(AiProvider::Copilot)),
    }
}

fn scan_recent_files_in_dir(
    dir: &Path,
    exts: &[&str],
    max_depth: usize,
    out: &mut Vec<(u64, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if max_depth > 0 {
                scan_recent_files_in_dir(&path, exts, max_depth - 1, out);
            }
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !exts.iter().any(|allowed| ext.eq_ignore_ascii_case(allowed)) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if let Some(mt) = mtime_unix(&meta) {
            out.push((mt, path));
        }
    }
}

fn finalize_trackable_provider(
    provider: AiProvider,
    installed: bool,
    mut files: Vec<(u64, PathBuf)>,
    detail_label: &str,
    override_val: Option<&Value>,
    now_unix: u64,
) -> ProviderQuota {
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    files.truncate(MAX_RECENT_FILES);

    let active_sessions = files
        .iter()
        .filter(|(mt, _)| mt + ACTIVE_THRESHOLD_SECS >= now_unix)
        .count() as u32;
    let active = active_sessions > 0;
    let newest = files.first().map(|(mt, _)| *mt);

    let mut quota = ProviderQuota::empty(provider);
    quota.installed = installed;
    quota.can_check_active = installed;
    quota.active = active;
    quota.active_sessions = active_sessions;
    quota.updated_at_unix = newest;
    if installed {
        quota.usage_headline = if active {
            "Active".to_string()
        } else {
            "Ready".to_string()
        };
        quota.detail = detail_label.to_string();
    }
    if let Some(ov) = override_val {
        apply_override_json(&mut quota, ov, now_unix);
    }
    quota
}

fn collect_gemini_cli(home: &Path, now_unix: u64, override_val: Option<&Value>) -> ProviderQuota {
    let gemini_dir = home.join(".gemini");
    let tmp_dir = gemini_dir.join("tmp");
    let installed = gemini_dir.join("settings.json").is_file()
        || gemini_dir.join("oauth_creds.json").is_file()
        || gemini_dir.join("google_accounts.json").is_file()
        || tmp_dir.is_dir();

    let mut files = Vec::new();
    if installed {
        scan_recent_files_in_dir(&tmp_dir, &["json", "jsonl"], 2, &mut files);
    }
    finalize_trackable_provider(
        AiProvider::Gemini,
        installed,
        files,
        "Gemini CLI session",
        override_val,
        now_unix,
    )
}

fn collect_cursor(
    home: &Path,
    roaming: Option<&Path>,
    local: Option<&Path>,
    now_unix: u64,
    override_val: Option<&Value>,
) -> ProviderQuota {
    let cursor_home = home.join(".cursor");
    let cursor_user = roaming.map(|d| d.join("Cursor").join("User"));
    let cursor_exe = local.map(|d| d.join("Programs").join("cursor").join("Cursor.exe"));
    let installed = cursor_home.join("extensions").is_dir()
        || cursor_home.join("argv.json").is_file()
        || cursor_home.join("projects").is_dir()
        || cursor_user.as_ref().is_some_and(|d| d.is_dir())
        || cursor_exe.as_ref().is_some_and(|f| f.is_file());

    let mut files = Vec::new();
    if installed {
        if let Some(ref user_dir) = cursor_user {
            let global_db = user_dir.join("globalStorage").join("state.vscdb");
            if let Some(mt) = fs::metadata(&global_db).ok().and_then(|m| mtime_unix(&m)) {
                files.push((mt, global_db));
            }
            scan_recent_files_in_dir(&user_dir.join("workspaceStorage"), &["vscdb"], 1, &mut files);
        }
        let projects = cursor_home.join("projects");
        if projects.is_dir() {
            scan_recent_files_in_dir(&projects, &["jsonl", "json"], 2, &mut files);
        }
    }
    finalize_trackable_provider(
        AiProvider::Cursor,
        installed,
        files,
        "Cursor agent workspace",
        override_val,
        now_unix,
    )
}

fn collect_copilot(home: &Path, now_unix: u64, override_val: Option<&Value>) -> ProviderQuota {
    let copilot_dir = home.join(".copilot");
    let installed = copilot_dir.is_dir();
    let mut files = Vec::new();
    if installed {
        scan_recent_files_in_dir(&copilot_dir, &["json", "jsonl", "log"], 2, &mut files);
    }
    finalize_trackable_provider(
        AiProvider::Copilot,
        installed,
        files,
        "Copilot CLI session",
        override_val,
        now_unix,
    )
}

fn collect_simple_provider(
    provider: AiProvider,
    probe_paths: &[PathBuf],
    override_val: Option<&Value>,
    now_unix: u64,
) -> ProviderQuota {
    let mut quota = ProviderQuota::empty(provider);
    let mut installed = false;
    let mut latest_mtime: Option<u64> = None;

    for path in probe_paths {
        let Ok(meta) = fs::metadata(path) else {
            continue;
        };
        installed = true;
        if let Some(mt) = mtime_unix(&meta) {
            if latest_mtime.is_none_or(|prev| mt > prev) {
                latest_mtime = Some(mt);
            }
        }
    }

    quota.installed = installed;
    if installed {
        quota.updated_at_unix = latest_mtime;
        quota.active = latest_mtime.is_some_and(|mt| mt + ACTIVE_THRESHOLD_SECS >= now_unix);
        quota.active_sessions = u32::from(quota.active);
        quota.usage_headline = if quota.active {
            "Active".to_string()
        } else {
            "Detected".to_string()
        };
        quota.detail = "Local app detected".to_string();
    }

    if let Some(ov) = override_val {
        apply_override_json(&mut quota, ov, now_unix);
    }
    quota
}

fn shared_override_path() -> Option<PathBuf> {
    Some(
        dirs::config_dir()?
            .join("Dynamic Taskbar")
            .join("ai_quota_override.json"),
    )
}

fn read_json_file(path: &Path) -> Option<Value> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > 2 * 1024 * 1024 {
        return None;
    }
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub(crate) fn mtime_unix(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

pub(crate) fn read_tail_utf8(path: &Path, max_bytes: usize) -> Option<(String, Option<u64>)> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    let mtime = mtime_unix(&meta);
    let len = meta.len();
    let read_len = len.min(max_bytes as u64) as usize;
    let seeked = len > read_len as u64;
    if seeked {
        file.seek(SeekFrom::End(-(read_len as i64))).ok()?;
    }
    let mut buf = vec![0u8; read_len];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if seeked {
        if let Some(pos) = text.find('\n') {
            text = text[pos + 1..].to_string();
        }
    }
    Some((text, mtime))
}

fn collect_matching_files(dir: &Path, ext: &str, out: &mut Vec<(u64, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Some(mtime) = mtime_unix(&meta) else { continue };
        out.push((mtime, path));
    }
}

pub(crate) fn recent_codex_rollouts(sessions_dir: &Path, limit: usize) -> Vec<(u64, PathBuf)> {
    if !sessions_dir.is_dir() {
        return Vec::new();
    }
    let mut files = Vec::new();
    collect_matching_files(sessions_dir, "jsonl", &mut files);

    let mut inspected_days = 0usize;
    for year in sorted_dir_names(sessions_dir) {
        let y_path = sessions_dir.join(&year);
        if !y_path.is_dir() {
            continue;
        }
        for month in sorted_dir_names(&y_path) {
            let m_path = y_path.join(&month);
            if !m_path.is_dir() {
                continue;
            }
            for day in sorted_dir_names(&m_path) {
                let d_path = m_path.join(&day);
                let before = files.len();
                collect_matching_files(&d_path, "jsonl", &mut files);
                if files.len() > before {
                    inspected_days += 1;
                }
                if inspected_days >= 6 || files.len() >= limit * 2 {
                    break;
                }
            }
            if inspected_days >= 6 || files.len() >= limit * 2 {
                break;
            }
        }
        if inspected_days >= 6 || files.len() >= limit * 2 {
            break;
        }
    }

    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    files.truncate(limit);
    files
}

fn sorted_dir_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            e.file_type().ok().filter(|t| t.is_dir())?;
            Some(e.file_name().to_string_lossy().into_owned())
        })
        .collect();
    names.sort_unstable_by(|a, b| b.cmp(a));
    names
}

pub(crate) fn newest_matching_file(dir: &Path, ext: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let Ok(modified) = meta.modified() else { continue };
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

pub fn parse_codex_rollout_tail(
    tail: &str,
    now_unix: u64,
    active: bool,
) -> Option<ProviderQuota> {
    let mut preferred_val: Option<Value> = None;
    let mut fallback_val: Option<Value> = None;
    let mut tokens_only_val: Option<Value> = None;

    for line in tail.lines().rev() {
        let line = line.trim();
        if line.is_empty() || !line.contains("\"token_count\"") {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(payload) = val.get("payload") else {
            continue;
        };
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let rl = payload.get("rate_limits");
        let has_primary = rl
            .and_then(|r| r.get("primary"))
            .is_some_and(Value::is_object);
        if has_primary {
            if rl.and_then(|r| r.get("limit_id")).and_then(Value::as_str) == Some("codex") {
                preferred_val = Some(val);
                break;
            }
            if fallback_val.is_none() {
                fallback_val = Some(val);
            }
        } else if tokens_only_val.is_none()
            && payload
                .get("info")
                .and_then(|i| i.get("total_token_usage"))
                .and_then(|u| u.get("total_tokens"))
                .and_then(Value::as_u64)
                .is_some()
        {
            tokens_only_val = Some(val);
        }
    }

    let val = preferred_val.or(fallback_val).or(tokens_only_val)?;
    let payload = val.get("payload")?;
    let rl = payload.get("rate_limits");
    let event_ts = val.get("timestamp").and_then(Value::as_str).and_then(parse_iso8601_unix);

    let parse_window = |obj: &Value, default_label: &str| -> Option<QuotaWindow> {
        let raw_used = obj.get("used_percent").and_then(Value::as_f64)? as f32;
        let resets_at = obj.get("resets_at").and_then(Value::as_u64);
        let mins = obj.get("window_minutes").and_then(Value::as_u64);
        let label = match mins {
            Some(m) if m >= 1440 => format!("{}d", m / 1440),
            Some(m) if m >= 60 => format!("{}h", m / 60),
            Some(m) => format!("{m}m"),
            None => default_label.to_string(),
        };
        let expired = resets_at.is_some_and(|r| r <= now_unix);
        let used_percent = if expired { 0.0 } else { raw_used.clamp(0.0, 100.0) };
        Some(QuotaWindow {
            label,
            used_percent,
            resets_at_unix: resets_at,
        })
    };

    let raw_primary = rl.and_then(|r| r.get("primary")).and_then(|v| parse_window(v, "5h"));
    let raw_secondary = rl.and_then(|r| r.get("secondary")).and_then(|v| parse_window(v, "7d"));
    let (primary, secondary) = prioritize_five_hour_windows(raw_primary, raw_secondary);
    let plan = rl
        .and_then(|r| r.get("plan_type"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(capitalize_word);
    let total_tokens = payload
        .get("info")
        .and_then(|i| i.get("total_token_usage"))
        .and_then(|u| u.get("total_tokens"))
        .and_then(Value::as_u64);

    let (usage_headline, detail, primary_fill) = if let Some(ref win) = primary {
        let rem = win.remaining_percent();
        let reset_str = win
            .resets_at_unix
            .map(|r| {
                if r <= now_unix {
                    "Window reset".to_string()
                } else {
                    format!("Resets {}", format_reset_remaining(r, now_unix))
                }
            })
            .unwrap_or_else(|| "Active window".to_string());
        let mut detail = reset_str;
        if let Some(ref sec) = secondary {
            detail.push_str(&format!(" · {} {:.0}% left", sec.label, sec.remaining_percent()));
        } else if let Some(tok) = total_tokens {
            detail.push_str(&format!(" · {} tok", format_tokens(tok)));
        }
        let headline = format!("{:.0}% left · {}", rem, win.label);
        (headline, detail, Some((rem / 100.0).clamp(0.0, 1.0)))
    } else if let Some(tok) = total_tokens {
        (
            format!("{} tok", format_tokens(tok)),
            "Session tokens tracked".to_string(),
            None,
        )
    } else {
        ("Ready".to_string(), "Open Codex session".to_string(), None)
    };

    Some(ProviderQuota {
        provider: AiProvider::Codex,
        installed: true,
        can_check_active: true,
        window_open: false,
        active,
        active_sessions: u32::from(active),
        plan,
        primary,
        secondary,
        usage_headline,
        detail,
        primary_fill,
        updated_at_unix: event_ts,
    })
}

fn collect_codex(home: &Path, now_unix: u64, shared_override: Option<&Value>) -> ProviderQuota {
    let codex_dir = home.join(".codex");
    let installed = codex_dir.is_dir();
    let sessions_dir = codex_dir.join("sessions");

    let files = recent_codex_rollouts(&sessions_dir, MAX_RECENT_FILES);
    let active_sessions = files
        .iter()
        .filter(|(mt, _)| mt + ACTIVE_THRESHOLD_SECS >= now_unix)
        .count() as u32;
    let active = active_sessions > 0;
    let newest_mtime = files.first().map(|(mt, _)| *mt);
    let mut fallback_quota: Option<ProviderQuota> = None;

    for (mtime, file) in files {
        if let Some((tail, _)) = read_tail_utf8(&file, CODEX_TAIL_READ_BYTES) {
            if let Some(mut quota) = parse_codex_rollout_tail(&tail, now_unix, active) {
                quota.active = active;
                quota.active_sessions = active_sessions;
                quota.can_check_active = installed;
                if quota.updated_at_unix.is_none() {
                    quota.updated_at_unix = Some(mtime);
                }
                if quota.primary.is_some() {
                    if let Some(ov) = shared_override.and_then(|v| v.get("codex")) {
                        apply_override_json(&mut quota, ov, now_unix);
                    }
                    return quota;
                }
                if fallback_quota.is_none() {
                    fallback_quota = Some(quota);
                }
            }
        }
    }

    let mut quota = fallback_quota.unwrap_or_else(|| {
        let mut q = ProviderQuota::empty(AiProvider::Codex);
        q.installed = installed;
        q.can_check_active = installed;
        q.active = active;
        q.active_sessions = active_sessions;
        q.updated_at_unix = newest_mtime;
        if installed {
            q.usage_headline = "Ready".to_string();
            q.detail = "No recent session limits".to_string();
        }
        q
    });
    if let Some(ov) = shared_override.and_then(|v| v.get("codex")) {
        apply_override_json(&mut quota, ov, now_unix);
    }
    quota
}

pub fn parse_antigravity_transcript(content: &str, now_unix: u64) -> (u32, u32, Option<u64>) {
    let cutoff_5h = now_unix.saturating_sub(FIVE_HOURS_SECS);
    let cutoff_24h = now_unix.saturating_sub(ONE_DAY_SECS);
    let mut turns_5h = 0u32;
    let mut turns_24h = 0u32;
    let mut latest_ts: Option<u64> = None;

    for line in content.lines() {
        if !line.contains("\"PLANNER_RESPONSE\"") {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if val.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
            continue;
        }
        let Some(ts) = val
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(parse_iso8601_unix)
        else {
            continue;
        };
        if latest_ts.is_none_or(|prev| ts > prev) {
            latest_ts = Some(ts);
        }
        if ts >= cutoff_24h {
            turns_24h = turns_24h.saturating_add(1);
        }
        if ts >= cutoff_5h {
            turns_5h = turns_5h.saturating_add(1);
        }
    }
    (turns_5h, turns_24h, latest_ts)
}

fn read_antigravity_model_label(state_path: &Path) -> Option<String> {
    let Ok(mut file) = File::open(state_path) else {
        return None;
    };
    let mut buf = [0u8; 8192];
    let n = file.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("last_selected_agent_model:") {
            let val = rest.trim().trim_matches('"');
            if val.is_empty() {
                return None;
            }
            if val.starts_with("MODEL_PLACEHOLDER_") {
                return Some("AGY Agent".to_string());
            }
            return Some(val.replace('_', " "));
        }
    }
    None
}

fn collect_antigravity(
    home: &Path,
    now_unix: u64,
    shared_override: Option<&Value>,
) -> ProviderQuota {
    let agy_dir = home.join(".gemini").join("antigravity");
    let installed = agy_dir.is_dir();
    let mut quota = ProviderQuota::empty(AiProvider::Antigravity);
    quota.installed = installed;
    quota.can_check_active = installed;
    quota.plan = read_antigravity_model_label(&agy_dir.join("antigravity_state.pbtxt"));

    if installed {
        let brain_dir = agy_dir.join("brain");
        let cutoff_24h = now_unix.saturating_sub(ONE_DAY_SECS);
        let mut recent_dirs: Vec<(u64, PathBuf)> = Vec::new();
        if let Ok(entries) = fs::read_dir(&brain_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if name == "tempmediaStorage" {
                    continue;
                }
                let transcript = entry
                    .path()
                    .join(".system_generated")
                    .join("logs")
                    .join("transcript.jsonl");
                let Ok(meta) = fs::metadata(&transcript) else { continue };
                let Some(mtime) = mtime_unix(&meta) else { continue };
                if mtime >= cutoff_24h {
                    recent_dirs.push((mtime, transcript));
                }
            }
        }
        recent_dirs.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        recent_dirs.truncate(MAX_RECENT_FILES);

        let mut total_5h = 0u32;
        let mut total_24h = 0u32;
        let mut max_mtime: Option<u64> = None;
        let mut max_ts: Option<u64> = None;
        let active_sessions = recent_dirs
            .iter()
            .filter(|(mtime, _)| mtime + ACTIVE_THRESHOLD_SECS >= now_unix)
            .count() as u32;
        for (mtime, path) in recent_dirs {
            if max_mtime.is_none_or(|p| mtime > p) {
                max_mtime = Some(mtime);
            }
            if let Some((tail, _)) = read_tail_utf8(&path, TAIL_READ_BYTES) {
                let (t5, t24, ts) = parse_antigravity_transcript(&tail, now_unix);
                total_5h = total_5h.saturating_add(t5);
                total_24h = total_24h.saturating_add(t24);
                if let Some(ts) = ts {
                    if max_ts.is_none_or(|p| ts > p) {
                        max_ts = Some(ts);
                    }
                }
            }
        }

        quota.active_sessions = active_sessions;
        quota.active = active_sessions > 0;
        quota.updated_at_unix = max_ts.or(max_mtime);
        let model_tag = quota.plan.as_deref().unwrap_or("Local session");
        if total_5h > 0 || total_24h > 0 {
            quota.usage_headline = format!("{total_5h} turns · 5h");
            quota.detail = format!("{total_24h} turns today · {model_tag}");
        } else {
            quota.usage_headline = "Ready".to_string();
            quota.detail = format!("{model_tag} · 0 recent turns");
        }
    }

    if let Some(ov) = read_json_file(&agy_dir.join("quota-status.json"))
        .or_else(|| shared_override.and_then(|v| v.get("antigravity")).cloned())
    {
        apply_override_json(&mut quota, &ov, now_unix);
    }
    quota
}

pub fn parse_claude_project_tail(tail: &str, now_unix: u64) -> (u64, u64, Option<u64>, Option<String>) {
    let cutoff_5h = now_unix.saturating_sub(FIVE_HOURS_SECS);
    let cutoff_24h = now_unix.saturating_sub(ONE_DAY_SECS);
    let mut tok_5h = 0u64;
    let mut tok_24h = 0u64;
    let mut latest_ts: Option<u64> = None;
    let mut model: Option<String> = None;

    for line in tail.lines() {
        let line = line.trim();
        if line.is_empty() || !line.contains("\"usage\"") {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let ts = val
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_iso8601_unix);
        let msg = val.get("message").unwrap_or(&val);
        let Some(usage) = msg.get("usage").or_else(|| val.get("usage")) else {
            continue;
        };
        let tokens = usage.get("input_tokens").and_then(Value::as_u64).unwrap_or(0)
            + usage.get("output_tokens").and_then(Value::as_u64).unwrap_or(0)
            + usage
                .get("cache_read_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0)
            + usage
                .get("cache_creation_input_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
        if tokens == 0 {
            continue;
        }
        if let Some(m) = msg.get("model").and_then(Value::as_str) {
            model = Some(m.to_string());
        }
        if let Some(t) = ts {
            if latest_ts.is_none_or(|p| t > p) {
                latest_ts = Some(t);
            }
            if t >= cutoff_24h {
                tok_24h = tok_24h.saturating_add(tokens);
            }
            if t >= cutoff_5h {
                tok_5h = tok_5h.saturating_add(tokens);
            }
        }
    }
    (tok_5h, tok_24h, latest_ts, model)
}

fn collect_claude(home: &Path, now_unix: u64, shared_override: Option<&Value>) -> ProviderQuota {
    let claude_dir = home.join(".claude");
    let appdata_claude = dirs::config_dir().map(|d| d.join("Claude"));
    let local_claude_exe = dirs::data_local_dir().map(|d| d.join("Programs").join("Claude").join("Claude.exe"));
    let app_installed = appdata_claude.as_ref().is_some_and(|d| d.is_dir())
        || local_claude_exe.as_ref().is_some_and(|f| f.is_file());
    let cli_installed = claude_dir.is_dir();
    let installed = cli_installed || app_installed;
    let mut quota = ProviderQuota::empty(AiProvider::Claude);
    quota.installed = installed;
    quota.can_check_active = cli_installed;

    if installed {
        let mut recent_files: Vec<(u64, PathBuf)> = Vec::new();
        let projects_dir = claude_dir.join("projects");
        let cutoff_24h = now_unix.saturating_sub(ONE_DAY_SECS);
        if let Ok(proj_entries) = fs::read_dir(&projects_dir) {
            for proj in proj_entries.flatten() {
                let ppath = proj.path();
                if !ppath.is_dir() {
                    continue;
                }
                let Ok(files) = fs::read_dir(&ppath) else { continue };
                for file in files.flatten() {
                    let fpath = file.path();
                    if fpath.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                        continue;
                    }
                    let Ok(meta) = file.metadata() else { continue };
                    let Some(mtime) = mtime_unix(&meta) else { continue };
                    if mtime >= cutoff_24h {
                        recent_files.push((mtime, fpath));
                    }
                }
            }
        }
        recent_files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        recent_files.truncate(MAX_RECENT_FILES);

        let mut tok_5h = 0u64;
        let mut tok_24h = 0u64;
        let mut max_mtime: Option<u64> = None;
        let mut latest_ts: Option<u64> = None;
        let mut model: Option<String> = None;
        let mut active_sessions = recent_files
            .iter()
            .filter(|(mtime, _)| mtime + ACTIVE_THRESHOLD_SECS >= now_unix)
            .count() as u32;
        for (mtime, path) in recent_files {
            if max_mtime.is_none_or(|p| mtime > p) {
                max_mtime = Some(mtime);
            }
            if let Some((tail, _)) = read_tail_utf8(&path, TAIL_READ_BYTES) {
                let (t5, t24, ts, mdl) = parse_claude_project_tail(&tail, now_unix);
                tok_5h = tok_5h.saturating_add(t5);
                tok_24h = tok_24h.saturating_add(t24);
                if let Some(ts) = ts {
                    if latest_ts.is_none_or(|p| ts > p) {
                        latest_ts = Some(ts);
                    }
                }
                if model.is_none() {
                    model = mdl;
                }
            }
        }

        if let Some(sess_file) = newest_matching_file(&claude_dir.join("sessions"), "json")
            .or_else(|| newest_matching_file(&claude_dir.join("sessions"), "jsonl"))
        {
            if let Ok(meta) = fs::metadata(sess_file) {
                if let Some(mt) = mtime_unix(&meta) {
                    if max_mtime.is_none_or(|p| mt > p) {
                        max_mtime = Some(mt);
                    }
                }
            }
        }

        if active_sessions == 0 && max_mtime.is_some_and(|t| t + ACTIVE_THRESHOLD_SECS >= now_unix) {
            active_sessions = 1;
        }
        quota.active_sessions = active_sessions;
        quota.active = active_sessions > 0;
        quota.updated_at_unix = latest_ts.or(max_mtime);
        quota.plan = model;

        if tok_5h > 0 || tok_24h > 0 {
            quota.usage_headline = format!("{} tok · 5h", format_tokens(tok_5h));
            quota.detail = format!("{} tok today", format_tokens(tok_24h));
        } else if let Some(stats) = read_json_file(&claude_dir.join("stats-cache.json")) {
            let today_msgs = stats
                .get("dailyActivity")
                .and_then(Value::as_array)
                .and_then(|arr| arr.last())
                .and_then(|entry| entry.get("messageCount"))
                .and_then(Value::as_u64);
            if let Some(msgs) = today_msgs {
                quota.usage_headline = format!("{msgs} msgs");
                quota.detail = "Claude stats cache".to_string();
            } else {
                quota.usage_headline = "Ready".to_string();
                quota.detail = "Claude local cache".to_string();
            }
        } else {
            quota.usage_headline = "Ready".to_string();
            quota.detail = if app_installed && !claude_dir.is_dir() {
                "Claude Desktop installed".to_string()
            } else {
                "Open Claude Code session".to_string()
            };
        }
    }

    if let Some(ov) = read_json_file(&claude_dir.join("quota-status.json"))
        .or_else(|| shared_override.and_then(|v| v.get("claude")).cloned())
    {
        apply_override_json(&mut quota, &ov, now_unix);
    }
    quota
}

pub fn apply_override_json(quota: &mut ProviderQuota, ov: &Value, now_unix: u64) {
    let Some(raw_used) = ov.get("used_percent").and_then(Value::as_f64) else {
        return;
    };
    let label = ov
        .get("window_label")
        .and_then(Value::as_str)
        .unwrap_or("5h")
        .to_string();
    let resets_at = ov.get("resets_at").and_then(Value::as_u64);
    let expired = resets_at.is_some_and(|r| r <= now_unix);
    let used = if expired { 0.0 } else { (raw_used as f32).clamp(0.0, 100.0) };

    let raw_primary = Some(QuotaWindow {
        label,
        used_percent: used,
        resets_at_unix: resets_at,
    });
    let raw_secondary = ov.get("secondary_percent").and_then(Value::as_f64).map(|sec| {
        let sec_label = ov
            .get("secondary_window_label")
            .and_then(Value::as_str)
            .unwrap_or("7d")
            .to_string();
        let sec_reset = ov.get("secondary_resets_at").and_then(Value::as_u64);
        let sec_used = if sec_reset.is_some_and(|r| r <= now_unix) {
            0.0
        } else {
            (sec as f32).clamp(0.0, 100.0)
        };
        QuotaWindow {
            label: sec_label,
            used_percent: sec_used,
            resets_at_unix: sec_reset,
        }
    });
    let (primary_win, secondary_win) = prioritize_five_hour_windows(raw_primary, raw_secondary);

    quota.installed = true;
    quota.primary = primary_win;
    quota.secondary = secondary_win;
    if let Some(plan) = ov.get("plan").and_then(Value::as_str) {
        quota.plan = Some(plan.to_string());
    }
    if let Some(ref win) = quota.primary {
        let rem = win.remaining_percent();
        quota.usage_headline = format!("{:.0}% left · {}", rem, win.label);
        let mut detail = win
            .resets_at_unix
            .map(|r| {
                if r <= now_unix {
                    "Window reset".to_string()
                } else {
                    format!("Resets {}", format_reset_remaining(r, now_unix))
                }
            })
            .unwrap_or_else(|| "Custom quota".to_string());
        if let Some(ref sec) = quota.secondary {
            detail.push_str(&format!(" · {} {:.0}% left", sec.label, sec.remaining_percent()));
        }
        quota.detail = detail;
        quota.primary_fill = Some((rem / 100.0).clamp(0.0, 1.0));
    }
}

fn capitalize_word(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iso8601_utc_and_offset_timestamps() {
        let utc = parse_iso8601_unix("2026-11-26T13:38:36.329Z").unwrap();
        let vn = parse_iso8601_unix("2026-11-26T20:38:36+07:00").unwrap();
        assert_eq!(utc, vn);
        assert_eq!(format_reset_remaining(utc + 8040, utc), "2h 14m");
        assert_eq!(format_reset_remaining(utc, utc + 10), "Reset");
    }

    #[test]
    fn parses_codex_rollout_tail_and_resets_expired_windows() {
        let sample = r#"{"timestamp":"2026-11-26T13:38:36.329Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":257230967}},"rate_limits":{"limit_id":"codex","primary":{"used_percent":74.0,"window_minutes":300,"resets_at":1795713280},"secondary":{"used_percent":42.0,"window_minutes":10080,"resets_at":1796052727},"plan_type":"plus"}}}
{"timestamp":"2026-11-26T13:38:37.049Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":257230967}},"rate_limits":{"limit_id":"premium","primary":null,"secondary":null,"plan_type":"plus"}}}"#;

        let active = parse_codex_rollout_tail(sample, 1_795_705_000, true).unwrap();
        assert!(active.active);
        assert_eq!(active.active_sessions, 1);
        assert_eq!(active.plan.as_deref(), Some("Plus"));
        assert_eq!(active.usage_headline, "26% left · 5h");
        assert!(active.detail.contains("Resets 2h 18m"));
        assert!(active.detail.contains("7d 58% left"));
        assert!((active.primary_fill.unwrap() - 0.26).abs() < 0.01);

        let expired = parse_codex_rollout_tail(sample, 1_795_720_000, false).unwrap();
        assert_eq!(expired.primary.as_ref().unwrap().used_percent, 0.0);
        assert_eq!(expired.primary.as_ref().unwrap().remaining_percent(), 100.0);
        assert_eq!(expired.usage_headline, "100% left · 5h");
        assert!(expired.detail.contains("Window reset"));
    }

    #[test]
    fn counts_antigravity_turns_and_formats_pill_summary() {
        let now = parse_iso8601_unix("2026-11-26T14:00:00Z").unwrap();
        let transcript = concat!(
            r#"{"step_index":1,"type":"USER_INPUT","created_at":"2026-11-26T13:00:00Z"}"#,
            "\n",
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T13:10:00Z"}"#,
            "\n",
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T10:30:00Z"}"#,
            "\n",
            r#"{"step_index":4,"type":"PLANNER_RESPONSE","created_at":"2026-11-26T01:00:00Z"}"#,
            "\n"
        );
        let (turns_5h, turns_24h, latest) = parse_antigravity_transcript(transcript, now);
        assert_eq!(turns_5h, 2);
        assert_eq!(turns_24h, 3);
        assert_eq!(latest, parse_iso8601_unix("2026-11-26T13:10:00Z"));

        let mut state = AiQuotaState::default();
        state.codex = ProviderQuota {
            provider: AiProvider::Codex,
            installed: true,
            can_check_active: true,
            window_open: false,
            active: false,
            active_sessions: 0,
            plan: Some("Plus".into()),
            primary: Some(QuotaWindow {
                label: "5h".into(),
                used_percent: 65.0,
                resets_at_unix: Some(now + 3600),
            }),
            secondary: None,
            usage_headline: "35% left · 5h".into(),
            detail: "Resets 1h 0m".into(),
            primary_fill: Some(0.35),
            updated_at_unix: Some(now),
        };
        state.claude = ProviderQuota {
            provider: AiProvider::Claude,
            installed: true,
            can_check_active: false,
            window_open: false,
            active: false,
            active_sessions: 0,
            plan: None,
            primary: None,
            secondary: None,
            usage_headline: "142K tok · 5h".into(),
            detail: "300K tok today".into(),
            primary_fill: None,
            updated_at_unix: Some(now),
        };
        let (title, sub) = state.compact_pill_summary("auto", now);
        assert!(title.contains("Codex · 35% left · 5h"));
        assert!(!title.contains("Claude"), "providers without quota stay hidden");
        assert!(sub.contains("35% left · 5h"));
        assert!(sub.contains("resets 1h 0m"));

        // Focusing a provider without quota falls back to detected quota instead of showing raw tokens
        let (focused_title, _focused_sub) = state.compact_pill_summary("claude", now);
        assert!(focused_title.contains("Codex · 35% left · 5h"));

        // Give Claude actual 5h quota -> both appear in compact quota pill
        state.claude.primary = Some(QuotaWindow {
            label: "5h".into(),
            used_percent: 20.0,
            resets_at_unix: Some(now + 1800),
        });
        state.claude.primary_fill = Some(0.80);
        let (both_title, _) = state.compact_pill_summary("auto", now);
        assert!(both_title.contains("Codex 35% 5h left"));
        assert!(both_title.contains("Claude 80% 5h left"));
    }

    #[test]
    fn summarizes_multiple_concurrent_agents_across_sessions_and_providers() {
        let mut state = AiQuotaState::default();
        state.codex = ProviderQuota {
            provider: AiProvider::Codex,
            installed: true,
            can_check_active: true,
            window_open: false,
            active: true,
            active_sessions: 3,
            plan: Some("Plus".into()),
            primary: Some(QuotaWindow {
                label: "5h".into(),
                used_percent: 99.0,
                resets_at_unix: None,
            }),
            secondary: None,
            usage_headline: "1% left · 5h".into(),
            detail: "Resets 1h 8m".into(),
            primary_fill: Some(0.01),
            updated_at_unix: Some(1_795_705_000),
        };
        assert_eq!(state.total_active_agents(), 3);
        let (single_title, single_sub) = state.active_pill_summary().unwrap();
        assert_eq!(single_title, "Codex · 3 agents");
        assert!(single_sub.contains("1% left"));

        state.antigravity = ProviderQuota {
            provider: AiProvider::Antigravity,
            installed: true,
            can_check_active: true,
            window_open: false,
            active: true,
            active_sessions: 1,
            plan: None,
            primary: None,
            secondary: None,
            usage_headline: "14 turns · 5h".into(),
            detail: "30 turns today".into(),
            primary_fill: None,
            updated_at_unix: Some(1_795_705_000),
        };
        assert_eq!(state.active_providers().len(), 2);
        assert_eq!(state.total_active_agents(), 4);
        let (multi_title, multi_sub) = state.active_pill_summary().unwrap();
        assert_eq!(multi_title, "4 AI agents · Codex(3) + AGY");
        assert!(multi_sub.contains("Codex 1% left"));
        assert!(multi_sub.contains("AGY 14t"));
    }

    #[test]
    fn parses_claude_project_tokens_and_override_json() {
        let now = parse_iso8601_unix("2026-11-26T14:00:00Z").unwrap();
        let logs = r#"{"timestamp":"2026-11-26T13:20:00Z","message":{"model":"claude-sonnet-4-5","usage":{"input_tokens":12000,"output_tokens":3000,"cache_read_input_tokens":5000}}}"#;
        let (t5, t24, _, model) = parse_claude_project_tail(logs, now);
        assert_eq!(t5, 20_000);
        assert_eq!(t24, 20_000);
        assert_eq!(model.as_deref(), Some("claude-sonnet-4-5"));

        let mut claude = ProviderQuota::empty(AiProvider::Claude);
        let ov: Value = serde_json::from_str(r#"{"used_percent":48.0,"resets_at":1795705000,"plan":"Pro"}"#).unwrap();
        apply_override_json(&mut claude, &ov, 1_795_701_400);
        assert_eq!(claude.usage_headline, "52% left · 5h");
        assert_eq!(claude.plan.as_deref(), Some("Pro"));
        assert!((claude.primary_fill.unwrap() - 0.52).abs() < 0.01);

        // Even if primary is 7d and secondary is 5h, 5h is promoted to primary
        let swapped_sample = r#"{"timestamp":"2026-11-26T13:38:36.329Z","type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":80.0,"window_minutes":10080,"resets_at":1796052727},"secondary":{"used_percent":25.0,"window_minutes":300,"resets_at":1795713280},"plan_type":"pro"}}}"#;
        let swapped = parse_codex_rollout_tail(swapped_sample, 1_795_705_000, false).unwrap();
        assert_eq!(swapped.primary.as_ref().unwrap().label, "5h");
        assert_eq!(swapped.secondary.as_ref().unwrap().label, "7d");
        assert_eq!(swapped.usage_headline, "75% left · 5h");
        assert!(swapped.detail.contains("7d 20% left"));
    }

    #[test]
    fn tracks_detected_providers_and_hides_non_quota_from_quota_views() {
        let mut state = AiQuotaState::default();
        assert!(!state.has_detected_providers());
        assert!(!state.has_quota_providers());
        assert!(!state.has_panel_providers());
        assert!(state.detected_providers().is_empty());
        assert!(state.quota_providers().is_empty());
        assert!(state.panel_providers().is_empty());
        assert_eq!(state.source_summary(), "No trackable AI agent detected on this PC");

        assert!(AiProvider::ChatGpt.is_chat_only());
        assert!(AiProvider::Grok.is_chat_only());
        assert!(AiProvider::DeepSeek.is_chat_only());
        for agent in [
            AiProvider::Codex,
            AiProvider::Antigravity,
            AiProvider::Claude,
            AiProvider::Gemini,
            AiProvider::Cursor,
            AiProvider::Copilot,
        ] {
            assert!(!agent.is_chat_only());
        }

        assert_eq!(AiProvider::from_config_key("agy"), Some(AiProvider::Antigravity));
        assert_eq!(AiProvider::from_config_key("gpt"), Some(AiProvider::ChatGpt));
        assert_eq!(AiProvider::from_config_key("claude-code"), Some(AiProvider::Claude));
        assert_eq!(AiProvider::from_config_key("grok"), Some(AiProvider::Grok));
        assert_eq!(AiProvider::from_config_key("deepseek"), Some(AiProvider::DeepSeek));

        let mut apps = crate::windows_activity::ConnectedApps::default();
        apps.set_ai_window(AiProvider::Grok, 1001, Some(r"C:\Apps\Grok.exe".into()));
        apps.set_ai_window(AiProvider::DeepSeek, 1002, None);
        apps.set_ai_window(AiProvider::ChatGpt, 1003, None);
        apps.set_ai_window(AiProvider::Claude, 1004, None);
        state.merge_running_apps(&apps);
        state.grok.primary_fill = Some(0.5);

        assert!(state.has_detected_providers());
        assert!(!state.has_quota_providers(), "chat-only apps are excluded from quota/panel");
        assert!(!state.has_panel_providers(), "chat-only apps and untracked desktop chat stay hidden");
        assert_eq!(state.source_summary(), "No trackable AI agent detected on this PC");

        // Active-trackable agents (even without numeric quota) appear directly in the panel
        state.antigravity.installed = true;
        state.antigravity.can_check_active = true;
        state.antigravity.usage_headline = "Ready".into();
        state.gemini.installed = true;
        state.gemini.can_check_active = true;
        state.gemini.active = true;
        state.gemini.usage_headline = "Active".into();
        state.cursor.installed = true;
        state.cursor.can_check_active = true;
        state.cursor.usage_headline = "Ready".into();
        state.codex.installed = true;
        state.codex.can_check_active = true;
        state.codex.primary = Some(QuotaWindow {
            label: "5h".into(),
            used_percent: 40.0,
            resets_at_unix: None,
        });
        state.codex.primary_fill = Some(0.60);

        assert!(state.has_quota_providers());
        assert!(state.has_panel_providers());
        assert_eq!(
            state.quota_providers().into_iter().map(|p| p.provider).collect::<Vec<_>>(),
            vec![AiProvider::Codex]
        );
        assert_eq!(
            state.panel_providers().into_iter().map(|p| p.provider).collect::<Vec<_>>(),
            vec![
                AiProvider::Codex,
                AiProvider::Antigravity,
                AiProvider::Gemini,
                AiProvider::Cursor,
            ]
        );
        assert!(state.source_summary().contains("Codex: 60% 5h left"));
        assert!(state.source_summary().contains("Gemini: Active"));
    }
}
