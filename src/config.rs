use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::launcher::{LauncherItem, is_builtin_launcher};
use crate::shelf::ShelfItem;

pub const ALL_TAB_KEYS: [&str; 6] = ["media", "shelf", "system", "timer", "ai_quota", "apps"];

pub fn default_enabled_tabs() -> Vec<String> {
    ALL_TAB_KEYS.iter().map(|s| (*s).to_string()).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme_mode: String,     // "auto" | "light" | "dark"
    pub alignment_mode: String, // "auto" | "manual"
    pub taskbar_slot: String,   // "auto" | "widgets" | "left" | "right"
    pub manual_offset_x: i32,   // logical px offset
    pub pill_width: i32,        // logical px width (180..460)
    #[serde(alias = "highlight_on_hover")]
    pub hover_to_expand: bool,
    pub idle_mode: String,        // "smart" | "fixed"
    pub idle_widget: String,      // "stats" | "ai_quota" | "clock" | "media" | "apps" | "nothing"
    pub ai_quota_primary: String, // "auto" | "codex" | "antigravity" | "claude" | ...
    pub app_integrations: bool,
    pub alert_banners: bool,
    pub clipboard_hud: bool,
    pub fullscreen_mode: String, // "hide" | "line" | "keep"
    pub hud_over_fullscreen: bool,
    pub animation_fps: String,    // "display" | "30" | "60" | "90" | "120"
    #[serde(default = "default_enabled_tabs")]
    pub enabled_tabs: Vec<String>,
    pub launch_on_startup: bool,
    pub shelf_items: Vec<ShelfItem>,
    pub launcher_items: Vec<LauncherItem>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme_mode: "auto".to_string(),
            alignment_mode: "auto".to_string(),
            taskbar_slot: "auto".to_string(),
            manual_offset_x: 0,
            pill_width: 280,
            hover_to_expand: true,
            idle_mode: "smart".to_string(),
            idle_widget: "stats".to_string(),
            ai_quota_primary: "auto".to_string(),
            app_integrations: true,
            alert_banners: true,
            clipboard_hud: true,
            fullscreen_mode: "hide".to_string(),
            hud_over_fullscreen: true,
            animation_fps: "display".to_string(),
            enabled_tabs: default_enabled_tabs(),
            launch_on_startup: false,
            shelf_items: Vec::new(),
            launcher_items: Vec::new(),
        }
    }
}

impl AppConfig {
    fn config_dir() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("Dynamic Taskbar")
    }

    pub fn load() -> Self {
        let dir = Self::config_dir();
        let legacies = [
            dir.with_file_name("TaskCove").join("config.json"),
            dir.with_file_name("DockPlus").join("config.json"),
        ];
        Self::load_from_paths(&dir.join("config.json"), &legacies)
    }

    fn load_from_paths(path: &Path, legacies: &[PathBuf]) -> Self {
        let bak_path = path.with_extension("json.bak");
        match fs::read_to_string(path) {
            Ok(raw) => {
                if let Some(cfg) = Self::parse(&raw) {
                    return cfg;
                }
                if let Some(bak_cfg) = fs::read_to_string(&bak_path)
                    .ok()
                    .and_then(|bak_raw| Self::parse(&bak_raw))
                {
                    let _ = bak_cfg.save_to_path(path);
                    return bak_cfg;
                }
                Self::default()
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if let Some(bak_cfg) = fs::read_to_string(&bak_path)
                    .ok()
                    .and_then(|bak_raw| Self::parse(&bak_raw))
                {
                    let _ = bak_cfg.save_to_path(path);
                    return bak_cfg;
                }
                let cfg = legacies
                    .iter()
                    .find_map(|legacy| {
                        fs::read_to_string(legacy)
                            .ok()
                            .and_then(|raw| Self::parse(&raw))
                    })
                    .unwrap_or_default();
                let _ = cfg.save_to_path(path);
                cfg
            }
            Err(_) => fs::read_to_string(&bak_path)
                .ok()
                .and_then(|bak_raw| Self::parse(&bak_raw))
                .unwrap_or_default(),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        let mut cfg: Self = serde_json::from_str(raw).ok()?;
        cfg.normalize();
        Some(cfg)
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to_path(&Self::config_dir().join("config.json"))
    }

    fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let mut file = File::create(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }

    fn save_to_path(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
        let bytes = json.as_bytes();
        let tmp_path = path.with_extension("json.tmp");
        Self::write_synced(&tmp_path, bytes)?;
        fs::rename(&tmp_path, path)?;
        let bak_path = path.with_extension("json.bak");
        let _ = Self::write_synced(&bak_path, bytes);
        Ok(())
    }

    pub fn normalize(&mut self) {
        if self.theme_mode != "auto" && self.theme_mode != "light" && self.theme_mode != "dark" {
            self.theme_mode = "auto".to_string();
        }
        if self.alignment_mode != "auto" && self.alignment_mode != "manual" {
            self.alignment_mode = "auto".to_string();
        }
        if !matches!(
            self.taskbar_slot.as_str(),
            "auto" | "widgets" | "left" | "right"
        ) {
            self.taskbar_slot = "auto".to_string();
        }
        self.manual_offset_x = self.manual_offset_x.clamp(-1200, 1200);
        self.pill_width = self.pill_width.clamp(180, 460);
        if self.idle_mode == "stats" {
            self.idle_mode = "fixed".to_string();
        } else if self.idle_mode != "smart" && self.idle_mode != "fixed" {
            self.idle_mode = "smart".to_string();
        }
        if !matches!(
            self.idle_widget.as_str(),
            "stats" | "ai_quota" | "clock" | "media" | "apps" | "nothing"
        ) {
            self.idle_widget = "stats".to_string();
        }
        if self.ai_quota_primary != "auto"
            && crate::ai_quota::AiProvider::from_config_key(&self.ai_quota_primary).is_none()
        {
            self.ai_quota_primary = "auto".to_string();
        }
        if !matches!(
            self.fullscreen_mode.as_str(),
            "hide" | "line" | "keep"
        ) {
            self.fullscreen_mode = "hide".to_string();
        }
        if !matches!(
            self.animation_fps.as_str(),
            "display" | "30" | "60" | "90" | "120"
        ) {
            self.animation_fps = "display".to_string();
        }
        let mut normalized_tabs = Vec::with_capacity(ALL_TAB_KEYS.len());
        for key in &self.enabled_tabs {
            let trimmed = key.trim();
            if ALL_TAB_KEYS.contains(&trimmed) && !normalized_tabs.iter().any(|k| k == trimmed) {
                normalized_tabs.push(trimmed.to_string());
            }
        }
        if normalized_tabs.is_empty() {
            normalized_tabs = default_enabled_tabs();
        }
        self.enabled_tabs = normalized_tabs;
        self.launcher_items.retain(|item| !is_builtin_launcher(item));
    }

    pub fn toggle_tab(&mut self, key: &str) -> bool {
        if !ALL_TAB_KEYS.contains(&key) {
            return false;
        }
        if let Some(idx) = self.enabled_tabs.iter().position(|k| k == key) {
            if self.enabled_tabs.len() <= 1 {
                return false;
            }
            self.enabled_tabs.remove(idx);
        } else {
            self.enabled_tabs.push(key.to_string());
        }
        true
    }

    pub fn move_tab(&mut self, key: &str, delta: i32) -> bool {
        let Some(idx) = self.enabled_tabs.iter().position(|k| k == key) else {
            return false;
        };
        let target = idx as isize + delta as isize;
        if target < 0 || target >= self.enabled_tabs.len() as isize {
            return false;
        }
        let target = target as usize;
        if target == idx {
            return false;
        }
        self.enabled_tabs.swap(idx, target);
        true
    }

    pub fn reset_enabled_tabs(&mut self) {
        self.enabled_tabs = default_enabled_tabs();
    }

    pub fn resolved_animation_fps(&self, display_hz: u32) -> (bool, u32) {
        let hz = display_hz.clamp(30, 360);
        match self.animation_fps.as_str() {
            "30" => (false, 30.min(hz)),
            "60" => (false, 60.min(hz)),
            "90" => (false, 90.min(hz)),
            "120" => (false, 120.min(hz)),
            _ => (true, hz),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn config_round_trip_and_defaults() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("dynamic_taskbar_cfg_test_{stamp}.json"));

        let mut cfg = AppConfig::default();
        assert!(cfg.launcher_items.is_empty());
        let mut built_in = crate::launcher::make_launcher_item("Explorer".into(), "explorer.exe".into(), "folder".into());
        built_in.id = "preset_explorer".into();
        cfg.launcher_items.push(built_in);
        cfg.launcher_items.push(crate::launcher::make_launcher_item("My project".into(), "C:\\Project".into(), "folder".into()));
        cfg.alignment_mode = "manual".to_string();
        cfg.manual_offset_x = 42;
        cfg.pill_width = 999; // should clamp on normalize
        cfg.normalize();
        assert_eq!(cfg.pill_width, 460);
        assert_eq!(cfg.launcher_items.len(), 1);
        assert_eq!(cfg.launcher_items[0].name, "My project");

        cfg.save_to_path(&tmp).expect("save config");
        let loaded = AppConfig::load_from_paths(&tmp, &[]);
        assert_eq!(loaded.alignment_mode, "manual");
        assert_eq!(loaded.manual_offset_x, 42);
        assert_eq!(loaded.pill_width, 460);
        assert_eq!(loaded.launcher_items.len(), cfg.launcher_items.len());

        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn first_launch_migrates_legacy_settings_and_prefers_new_config_afterward() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("dynamic_taskbar_cfg_migration_{stamp}"));
        let current = dir.join("current.json");
        let legacy_tc = dir.join("taskcove.json");
        let legacy_dp = dir.join("dockplus.json");
        AppConfig {
            manual_offset_x: 19, ..AppConfig::default()
        }
        .save_to_path(&legacy_dp)
        .unwrap();
        let mut dt_config = AppConfig {
            manual_offset_x: 42, launch_on_startup: true, ..AppConfig::default()
        };
        dt_config.save_to_path(&legacy_tc).unwrap();

        let migrated = AppConfig::load_from_paths(&current, &[legacy_tc.clone(), legacy_dp.clone()]);
        assert_eq!(migrated.manual_offset_x, 42);
        assert!(migrated.launch_on_startup);
        assert!(current.is_file());

        dt_config.manual_offset_x = 80;
        dt_config.save_to_path(&legacy_tc).unwrap();
        assert_eq!(
            AppConfig::load_from_paths(&current, &[legacy_tc, legacy_dp]).manual_offset_x,
            42
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_stats_idle_migrates_to_fixed_and_normalizes_integration_prefs() {
        let parsed = AppConfig::parse(r#"{
            "idle_mode": "stats",
            "idle_widget": "bogus",
            "ai_quota_primary": "unknown",
            "animation_fps": "999"
        }"#)
        .unwrap();
        assert_eq!(parsed.idle_mode, "fixed");
        assert_eq!(parsed.idle_widget, "stats");
        assert_eq!(parsed.ai_quota_primary, "auto");
        assert_eq!(parsed.animation_fps, "display");
        assert!(parsed.app_integrations);

        let mut def = AppConfig::default();
        assert_eq!(def.idle_mode, "smart");
        assert_eq!(def.idle_widget, "stats");
        assert_eq!(def.ai_quota_primary, "auto");
        assert_eq!(def.animation_fps, "display");
        assert!(def.app_integrations);
        assert!(def.alert_banners);
        assert_eq!(def.resolved_animation_fps(60), (true, 60));
        assert_eq!(def.resolved_animation_fps(144), (true, 144));
        assert_eq!(def.resolved_animation_fps(240), (true, 240));
        def.animation_fps = "90".into();
        assert_eq!(def.resolved_animation_fps(60), (false, 60));
        assert_eq!(def.resolved_animation_fps(144), (false, 90));
        assert_eq!(def.resolved_animation_fps(240), (false, 90));
    }

    #[test]
    fn custom_enabled_tabs_normalize_toggle_reorder_and_reset() {
        let parsed = AppConfig::parse(r#"{
            "enabled_tabs": ["apps", "media", "bogus", "media", "timer"]
        }"#)
        .unwrap();
        assert_eq!(parsed.enabled_tabs, vec!["apps", "media", "timer"]);

        let empty_parsed = AppConfig::parse(r#"{"enabled_tabs": ["invalid"]}"#).unwrap();
        assert_eq!(empty_parsed.enabled_tabs, default_enabled_tabs());

        let mut cfg = AppConfig::default();
        assert!(cfg.move_tab("apps", -1));
        assert_eq!(cfg.enabled_tabs[4], "apps");
        assert!(cfg.toggle_tab("shelf"));
        assert!(!cfg.enabled_tabs.contains(&"shelf".to_string()));
        for k in ["apps", "ai_quota", "timer", "system"] {
            assert!(cfg.toggle_tab(k));
        }
        assert_eq!(cfg.enabled_tabs, vec!["media"]);
        assert!(!cfg.toggle_tab("media"), "cannot disable the last remaining tab");
        cfg.reset_enabled_tabs();
        assert_eq!(cfg.enabled_tabs, default_enabled_tabs());
    }

    #[test]
    fn durable_shelf_persistence_and_new_fields_recover_across_restart() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dynamic_taskbar_durable_shelf_{stamp}"));
        let cfg_path = dir.join("config.json");

        let mut cfg = AppConfig::default();
        cfg.taskbar_slot = "right".into();
        cfg.idle_widget = "nothing".into();
        cfg.shelf_items.push(ShelfItem {
            id: "s_persist".into(),
            name: "Report.pdf".into(),
            path: r"C:\Users\demo\Report.pdf".into(),
            size_bytes: 2048,
            size_label: "2.0 KB".into(),
            ext: "PDF".into(),
            is_dir: false,
            exists: true,
        });
        cfg.normalize();
        assert_eq!(cfg.taskbar_slot, "right");
        assert_eq!(cfg.idle_widget, "nothing");
        cfg.save_to_path(&cfg_path).expect("save config + bak");

        // Normal reload preserves shelf_items, taskbar_slot, and idle_widget="nothing"
        let loaded = AppConfig::load_from_paths(&cfg_path, &[]);
        assert_eq!(loaded.shelf_items.len(), 1);
        assert_eq!(loaded.shelf_items[0].name, "Report.pdf");
        assert_eq!(loaded.taskbar_slot, "right");
        assert_eq!(loaded.idle_widget, "nothing");

        // Simulate power loss truncating config.json -> recovers from .json.bak
        fs::write(&cfg_path, "").unwrap();
        let recovered = AppConfig::load_from_paths(&cfg_path, &[]);
        assert_eq!(recovered.shelf_items.len(), 1);
        assert_eq!(recovered.shelf_items[0].path, r"C:\Users\demo\Report.pdf");
        assert_eq!(recovered.taskbar_slot, "right");
        assert_eq!(recovered.idle_widget, "nothing");

        // Invalid taskbar_slot normalizes cleanly
        let parsed = AppConfig::parse(r#"{"taskbar_slot":"invalid","idle_widget":"nothing","fullscreen_mode":"bogus"}"#).unwrap();
        assert_eq!(parsed.taskbar_slot, "auto");
        assert_eq!(parsed.idle_widget, "nothing");
        assert_eq!(parsed.fullscreen_mode, "hide");
        assert!(parsed.clipboard_hud);
        assert!(parsed.hud_over_fullscreen);

        let line_cfg = AppConfig::parse(r#"{"fullscreen_mode":"line","clipboard_hud":false,"hud_over_fullscreen":false}"#).unwrap();
        assert_eq!(line_cfg.fullscreen_mode, "line");
        assert!(!line_cfg.clipboard_hud);
        assert!(!line_cfg.hud_over_fullscreen);

        let _ = fs::remove_dir_all(&dir);
    }
}
