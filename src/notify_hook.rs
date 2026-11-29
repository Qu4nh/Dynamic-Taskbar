use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyPayload {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub progress: Option<u8>,
    pub tone: String, // "info" | "green" | "amber" | "danger"
    pub ttl_secs: u64,
    pub alert: bool,
    pub updated_at_unix: u64,
}

impl Default for NotifyPayload {
    fn default() -> Self {
        Self {
            id: "cli".to_string(),
            title: String::new(),
            subtitle: String::new(),
            progress: None,
            tone: "info".to_string(),
            ttl_secs: 8,
            alert: false,
            updated_at_unix: now_unix_secs(),
        }
    }
}

impl NotifyPayload {
    pub fn normalize(&mut self) {
        self.title = self.title.trim().to_string();
        self.subtitle = self.subtitle.trim().to_string();
        self.progress = self.progress.map(|p| p.min(100));
        self.tone = match self.tone.trim().to_ascii_lowercase().as_str() {
            "green" | "ok" | "success" => "green".to_string(),
            "amber" | "warn" | "warning" => "amber".to_string(),
            "danger" | "error" | "fail" => "danger".to_string(),
            _ => "info".to_string(),
        };
        self.ttl_secs = self.ttl_secs.clamp(1, 300);
        if self.updated_at_unix == 0 {
            self.updated_at_unix = now_unix_secs();
        }
    }

    pub fn is_expired(&self, now_unix: u64) -> bool {
        now_unix > self.updated_at_unix.saturating_add(self.ttl_secs)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliNotifyAction {
    Set(NotifyPayload),
    Clear,
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn notify_file_path() -> Option<PathBuf> {
    dirs::data_local_dir().map(|d| d.join("Dynamic Taskbar").join("notify.json"))
}

pub fn parse_cli_args(args: &[String]) -> Option<Result<CliNotifyAction, &'static str>> {
    let has_notify = args.iter().any(|a| a == "--notify");
    let has_clear = args.iter().any(|a| a == "--clear-notify");
    if !has_notify && !has_clear {
        return None;
    }
    if has_clear {
        return Some(Ok(CliNotifyAction::Clear));
    }

    let mut title = String::new();
    let mut subtitle = String::new();
    let mut progress: Option<u8> = None;
    let mut tone = "info".to_string();
    let mut ttl_secs: Option<u64> = None;
    let mut alert = false;
    let mut id = "cli".to_string();

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--notify" => {
                if let Some(val) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                    title = val.clone();
                    i += 1;
                } else {
                    return Some(Err("--notify requires a title string"));
                }
            }
            "--sub" | "--subtitle" => {
                if let Some(val) = args.get(i + 1) {
                    subtitle = val.clone();
                    i += 1;
                }
            }
            "--progress" => {
                if let Some(val) = args.get(i + 1) {
                    if let Ok(pct) = val.trim_end_matches('%').parse::<u8>() {
                        progress = Some(pct.min(100));
                    } else {
                        return Some(Err("--progress requires a number 0..100"));
                    }
                    i += 1;
                }
            }
            "--tone" => {
                if let Some(val) = args.get(i + 1) {
                    tone = val.clone();
                    i += 1;
                }
            }
            "--ttl" => {
                if let Some(val) = args.get(i + 1) {
                    if let Ok(secs) = val.parse::<u64>() {
                        ttl_secs = Some(secs);
                    } else {
                        return Some(Err("--ttl requires seconds"));
                    }
                    i += 1;
                }
            }
            "--id" => {
                if let Some(val) = args.get(i + 1) {
                    if !val.trim().is_empty() {
                        id = val.trim().to_string();
                    }
                    i += 1;
                }
            }
            "--alert" => alert = true,
            _ => {}
        }
        i += 1;
    }

    if title.trim().is_empty() {
        return Some(Err("--notify title cannot be empty"));
    }

    let mut payload = NotifyPayload {
        id,
        title,
        subtitle,
        progress,
        tone,
        ttl_secs: ttl_secs.unwrap_or(if progress.is_some() { 25 } else { 8 }),
        alert,
        updated_at_unix: now_unix_secs(),
    };
    payload.normalize();
    Some(Ok(CliNotifyAction::Set(payload)))
}

pub fn write_notify_to_path(path: &Path, payload: &NotifyPayload) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = File::create(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn clear_notify_at_path(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn try_handle_cli_args(args: &[String]) -> Option<i32> {
    let parsed = parse_cli_args(args)?;
    let Some(path) = notify_file_path() else {
        return Some(2);
    };
    match parsed {
        Ok(CliNotifyAction::Set(payload)) => {
            if write_notify_to_path(&path, &payload).is_ok() {
                Some(0)
            } else {
                Some(1)
            }
        }
        Ok(CliNotifyAction::Clear) => {
            if clear_notify_at_path(&path).is_ok() {
                Some(0)
            } else {
                Some(1)
            }
        }
        Err(_) => Some(2),
    }
}

#[derive(Default)]
pub struct NotifyWatcher {
    path: Option<PathBuf>,
    last_stamp: Option<(SystemTime, u64)>,
    cached: Option<NotifyPayload>,
}

impl NotifyWatcher {
    pub fn poll(&mut self) -> Option<NotifyPayload> {
        let path = self.path.get_or_insert_with(|| {
            notify_file_path().unwrap_or_else(|| PathBuf::from("notify.json"))
        });
        let path_clone = path.clone();
        self.poll_path(&path_clone, now_unix_secs())
    }

    pub fn poll_path(&mut self, path: &Path, now_unix: u64) -> Option<NotifyPayload> {
        let Ok(meta) = fs::metadata(path) else {
            self.last_stamp = None;
            self.cached = None;
            return None;
        };
        let Ok(modified) = meta.modified() else {
            self.last_stamp = None;
            self.cached = None;
            return None;
        };
        let stamp = (modified, meta.len());
        if self.last_stamp != Some(stamp) {
            self.last_stamp = Some(stamp);
            self.cached = fs::read_to_string(path)
                .ok()
                .and_then(|raw| serde_json::from_str::<NotifyPayload>(&raw).ok())
                .map(|mut p| {
                    p.normalize();
                    p
                })
                .filter(|p| !p.title.is_empty());
        }
        self.cached
            .as_ref()
            .filter(|p| !p.is_expired(now_unix))
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_args_ignore_normal_launch_and_parse_notify_flags() {
        assert!(parse_cli_args(&["dynamic-taskbar.exe".into()]).is_none());

        let args: Vec<String> = vec![
            "dynamic-taskbar.exe",
            "--notify",
            "Building Release",
            "--sub",
            "cargo build",
            "--progress",
            "65",
            "--tone",
            "green",
            "--ttl",
            "20",
            "--alert",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        let parsed = parse_cli_args(&args).unwrap().unwrap();
        let CliNotifyAction::Set(payload) = parsed else {
            panic!("expected Set");
        };
        assert_eq!(payload.title, "Building Release");
        assert_eq!(payload.subtitle, "cargo build");
        assert_eq!(payload.progress, Some(65));
        assert_eq!(payload.tone, "green");
        assert_eq!(payload.ttl_secs, 20);
        assert!(payload.alert);

        let clear: Vec<String> = vec!["dynamic-taskbar.exe".into(), "--clear-notify".into()];
        assert_eq!(parse_cli_args(&clear), Some(Ok(CliNotifyAction::Clear)));
    }

    #[test]
    fn watcher_reads_atomic_write_handles_expiry_and_clear() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dynamic_taskbar_notify_test_{stamp}"));
        let path = dir.join("notify.json");

        let mut payload = NotifyPayload {
            id: "test".into(),
            title: "Tests Passed".into(),
            subtitle: "110 / 110".into(),
            progress: Some(100),
            tone: "success".into(),
            ttl_secs: 10,
            alert: false,
            updated_at_unix: 1_000,
        };
        payload.normalize();
        assert_eq!(payload.tone, "green");

        write_notify_to_path(&path, &payload).unwrap();
        let mut watcher = NotifyWatcher::default();
        let loaded = watcher.poll_path(&path, 1_005).unwrap();
        assert_eq!(loaded.title, "Tests Passed");
        assert_eq!(loaded.progress, Some(100));

        // Cached read while unmodified returns None once TTL expires
        assert!(watcher.poll_path(&path, 1_015).is_none());

        clear_notify_at_path(&path).unwrap();
        assert!(watcher.poll_path(&path, 1_005).is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
