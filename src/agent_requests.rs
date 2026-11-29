use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::ai_quota::{
    AiProvider, mtime_unix, newest_matching_file, now_unix_secs, read_tail_utf8,
    recent_codex_rollouts,
};

const HOOK_STALE_SECS: u64 = 300;
const HOOK_MAX_BYTES: u64 = 64 * 1024;
const SESSION_TAIL_BYTES: usize = 16 * 1024;
const SESSION_WAIT_MIN_SECS: u64 = 4;
const SESSION_WAIT_MAX_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestSource {
    HookFile(PathBuf),
    SessionDetected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRequest {
    pub id: String,
    pub provider: AiProvider,
    pub title: String,
    pub detail: String,
    pub source: RequestSource,
    pub created_at_unix: u64,
}

pub fn requests_dir() -> Option<PathBuf> {
    Some(
        dirs::config_dir()?
            .join("Dynamic Taskbar")
            .join("agent_requests"),
    )
}

fn parse_provider(raw: &str) -> Option<AiProvider> {
    AiProvider::from_config_key(raw)
}

fn sanitize_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if cleaned.is_empty() {
        "req".to_string()
    } else {
        cleaned
    }
}

fn compact_summary(raw: &str, max_chars: usize) -> String {
    let flattened: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = flattened.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

pub fn scan_hook_requests(dir: &Path, now_unix: u64) -> Vec<AgentRequest> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("req_") || !name.ends_with(".json") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() || meta.len() > HOOK_MAX_BYTES {
            continue;
        }
        let mtime = mtime_unix(&meta).unwrap_or(now_unix);
        if now_unix.saturating_sub(mtime) > HOOK_STALE_SECS {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| name.trim_end_matches(".json").to_string());
        let provider = val
            .get("provider")
            .and_then(Value::as_str)
            .and_then(parse_provider)
            .unwrap_or(AiProvider::Codex);
        let created_at = val
            .get("created_at")
            .and_then(Value::as_u64)
            .unwrap_or(mtime);
        if now_unix.saturating_sub(created_at) > HOOK_STALE_SECS {
            continue;
        }
        let title = val
            .get("title")
            .and_then(Value::as_str)
            .map(|s| compact_summary(s, 48))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{} · Request", provider.label()));
        let detail = val
            .get("detail")
            .and_then(Value::as_str)
            .map(|s| compact_summary(s, 92))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Action awaits approval".to_string());
        out.push(AgentRequest {
            id,
            provider,
            title,
            detail,
            source: RequestSource::HookFile(path),
            created_at_unix: created_at,
        });
    }
    out.sort_by(|a, b| b.created_at_unix.cmp(&a.created_at_unix));
    out
}

pub fn respond_to_hook_request(req_path: &Path, id: &str, allow: bool) -> std::io::Result<()> {
    let dir = req_path
        .parent()
        .map(Path::to_path_buf)
        .or_else(requests_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&dir)?;
    let safe = sanitize_id(id);
    let resp_path = dir.join(format!("resp_{safe}.json"));
    let tmp_path = dir.join(format!("resp_{safe}.json.tmp"));
    let payload = serde_json::json!({
        "id": id,
        "decision": if allow { "allow" } else { "deny" },
        "decided_at": now_unix_secs(),
    });
    let serialized = serde_json::to_string_pretty(&payload)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;
    fs::write(&tmp_path, serialized)?;
    let _ = fs::remove_file(&resp_path);
    fs::rename(&tmp_path, &resp_path)?;
    let _ = fs::remove_file(req_path);
    Ok(())
}

fn within_wait_window(mtime_unix: u64, now_unix: u64) -> bool {
    let age = now_unix.saturating_sub(mtime_unix);
    (SESSION_WAIT_MIN_SECS..=SESSION_WAIT_MAX_SECS).contains(&age)
}

pub fn detect_pending_from_codex_tail(
    tail: &str,
    mtime_unix: u64,
    now_unix: u64,
) -> Option<AgentRequest> {
    if !within_wait_window(mtime_unix, now_unix) {
        return None;
    }
    for line in tail.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(payload) = val.get("payload") else {
            continue;
        };
        let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match ptype {
            "function_call" | "custom_tool_call" => {
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let call_id = payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or(name);
                let args = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .and_then(Value::as_str)
                    .map(|s| compact_summary(s, 72))
                    .unwrap_or_default();
                let detail = if args.is_empty() {
                    format!("Waiting on {name}")
                } else {
                    format!("{name}: {args}")
                };
                return Some(AgentRequest {
                    id: format!("codex_{}", sanitize_id(call_id)),
                    provider: AiProvider::Codex,
                    title: format!("Codex · {} pending", compact_summary(name, 24)),
                    detail,
                    source: RequestSource::SessionDetected,
                    created_at_unix: mtime_unix,
                });
            }
            "function_call_output" | "custom_tool_call_output" | "task_complete" => {
                return None;
            }
            "message" => {
                if payload.get("role").and_then(Value::as_str) == Some("user") {
                    continue;
                }
                if payload.get("role").and_then(Value::as_str) == Some("assistant") {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

pub fn detect_pending_from_claude_tail(
    tail: &str,
    mtime_unix: u64,
    now_unix: u64,
) -> Option<AgentRequest> {
    if !within_wait_window(mtime_unix, now_unix) {
        return None;
    }
    for line in tail.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let msg = val.get("message").unwrap_or(&val);
        let Some(content) = msg.get("content").and_then(Value::as_array) else {
            if msg.get("stop_reason").and_then(Value::as_str) == Some("end_turn") {
                return None;
            }
            continue;
        };
        for block in content.iter().rev() {
            let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
            match btype {
                "tool_result" => return None,
                "tool_use" => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool");
                    let tool_id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or(name);
                    return Some(AgentRequest {
                        id: format!("claude_{}", sanitize_id(tool_id)),
                        provider: AiProvider::Claude,
                        title: format!("Claude · {} pending", compact_summary(name, 24)),
                        detail: "Tool execution waiting for input or approval".to_string(),
                        source: RequestSource::SessionDetected,
                        created_at_unix: mtime_unix,
                    });
                }
                _ => {}
            }
        }
        if msg.get("role").and_then(Value::as_str) == Some("assistant") {
            return None;
        }
    }
    None
}

pub fn detect_pending_from_antigravity_tail(
    tail: &str,
    mtime_unix: u64,
    now_unix: u64,
) -> Option<AgentRequest> {
    if !within_wait_window(mtime_unix, now_unix) {
        return None;
    }
    for line in tail.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match val.get("type").and_then(Value::as_str) {
            Some("USER_INPUT") => return None,
            Some("PLANNER_RESPONSE") => {
                if line.contains("ask_question") || line.contains("\"RequestFeedback\":true") {
                    let step = val
                        .get("step_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(mtime_unix);
                    return Some(AgentRequest {
                        id: format!("agy_{step}"),
                        provider: AiProvider::Antigravity,
                        title: "Antigravity · Waiting for reply".to_string(),
                        detail: "Agent requested clarification or approval".to_string(),
                        source: RequestSource::SessionDetected,
                        created_at_unix: mtime_unix,
                    });
                }
                return None;
            }
            _ => {}
        }
    }
    None
}

fn newest_claude_transcript(claude_dir: &Path) -> Option<(u64, PathBuf)> {
    let projects_dir = claude_dir.join("projects");
    let entries = fs::read_dir(&projects_dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for proj in entries.flatten() {
        let path = proj.path();
        if !path.is_dir() {
            continue;
        }
        let Some(candidate) = newest_matching_file(&path, "jsonl") else {
            continue;
        };
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        let Some(mtime) = mtime_unix(&meta) else {
            continue;
        };
        if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
            best = Some((mtime, candidate));
        }
    }
    best
}

fn newest_antigravity_transcript(agy_dir: &Path) -> Option<(u64, PathBuf)> {
    let brain_dir = agy_dir.join("brain");
    let entries = fs::read_dir(&brain_dir).ok()?;
    let mut best: Option<(u64, PathBuf)> = None;
    for entry in entries.flatten() {
        if entry.file_name() == "tempmediaStorage" {
            continue;
        }
        let transcript = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let Ok(meta) = fs::metadata(&transcript) else {
            continue;
        };
        let Some(mtime) = mtime_unix(&meta) else {
            continue;
        };
        if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
            best = Some((mtime, transcript));
        }
    }
    best
}

#[derive(Default)]
pub struct RequestWatcher {
    last_session_scan: Option<Instant>,
    session_request: Option<AgentRequest>,
}

impl RequestWatcher {
    pub fn poll(&mut self) -> Option<AgentRequest> {
        let now_unix = now_unix_secs();
        if let Some(req) = requests_dir()
            .and_then(|dir| scan_hook_requests(&dir, now_unix).into_iter().next())
        {
            return Some(req);
        }
        if self.last_session_scan.is_none_or(|at| at.elapsed() >= Duration::from_secs(4)) {
            self.last_session_scan = Some(Instant::now());
            self.session_request = scan_session_request(now_unix);
        }
        self.session_request.clone()
    }
}

fn scan_session_request(now_unix: u64) -> Option<AgentRequest> {
    let home = dirs::home_dir()?;
    if let Some((_, path)) = recent_codex_rollouts(&home.join(".codex").join("sessions"), 1).into_iter().next() {
        if let Some((tail, Some(mtime))) = read_tail_utf8(&path, SESSION_TAIL_BYTES) {
            if let Some(req) = detect_pending_from_codex_tail(&tail, mtime, now_unix) {
                return Some(req);
            }
        }
    }
    if let Some((mtime, path)) = newest_claude_transcript(&home.join(".claude")) {
        if within_wait_window(mtime, now_unix) {
            if let Some((tail, _)) = read_tail_utf8(&path, SESSION_TAIL_BYTES) {
                if let Some(req) = detect_pending_from_claude_tail(&tail, mtime, now_unix) {
                    return Some(req);
                }
            }
        }
    }
    if let Some((mtime, path)) = newest_antigravity_transcript(&home.join(".gemini").join("antigravity")) {
        if within_wait_window(mtime, now_unix) {
            if let Some((tail, _)) = read_tail_utf8(&path, SESSION_TAIL_BYTES) {
                if let Some(req) = detect_pending_from_antigravity_tail(&tail, mtime, now_unix) {
                    return Some(req);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn hook_request_roundtrip_writes_allow_and_deny_responses() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("dynamic_taskbar_agent_hooks_{stamp}"));
        fs::create_dir_all(&dir).unwrap();

        let now = now_unix_secs();
        let req_path = dir.join("req_exec1.json");
        fs::write(
            &req_path,
            serde_json::json!({
                "id": "exec-1",
                "provider": "claude",
                "title": "Run shell command",
                "detail": "cargo test --release",
                "created_at": now
            })
            .to_string(),
        )
        .unwrap();

        let found = scan_hook_requests(&dir, now);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "exec-1");
        assert_eq!(found[0].provider, AiProvider::Claude);
        assert_eq!(found[0].title, "Run shell command");

        respond_to_hook_request(&req_path, "exec-1", true).unwrap();
        assert!(!req_path.exists());
        let resp_raw = fs::read_to_string(dir.join("resp_exec-1.json")).unwrap();
        let resp_val: Value = serde_json::from_str(&resp_raw).unwrap();
        assert_eq!(resp_val.get("decision").and_then(Value::as_str), Some("allow"));

        let req_deny = dir.join("req_exec2.json");
        fs::write(&req_deny, "{}").unwrap();
        respond_to_hook_request(&req_deny, "exec-2", false).unwrap();
        let deny_raw = fs::read_to_string(dir.join("resp_exec-2.json")).unwrap();
        let deny_val: Value = serde_json::from_str(&deny_raw).unwrap();
        assert_eq!(deny_val.get("decision").and_then(Value::as_str), Some("deny"));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn detects_unanswered_tool_calls_and_ignores_completed_turns() {
        let now = 1_795_720_000u64;
        let pending_codex = r#"{"type":"response_item","payload":{"type":"function_call","name":"shell_command","call_id":"call_abc","arguments":"git status"}}"#;
        let req = detect_pending_from_codex_tail(pending_codex, now - 8, now).unwrap();
        assert_eq!(req.provider, AiProvider::Codex);
        assert!(req.title.contains("shell_command"));
        assert!(detect_pending_from_codex_tail(pending_codex, now - 1, now).is_none());

        let done_codex = r#"{"type":"response_item","payload":{"type":"function_call","name":"shell_command","call_id":"call_abc","arguments":"git status"}}
{"type":"response_item","payload":{"type":"function_call_output","call_id":"call_abc","output":"ok"}}"#;
        assert!(detect_pending_from_codex_tail(done_codex, now - 8, now).is_none());

        let pending_claude = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Bash"}]}}"#;
        let creq = detect_pending_from_claude_tail(pending_claude, now - 10, now).unwrap();
        assert_eq!(creq.provider, AiProvider::Claude);
        assert!(creq.title.contains("Bash"));

        let pending_agy = r#"{"step_index":12,"type":"PLANNER_RESPONSE","content":"Need choice","tool_calls":[{"name":"ask_question"}]}"#;
        let areq = detect_pending_from_antigravity_tail(pending_agy, now - 6, now).unwrap();
        assert_eq!(areq.provider, AiProvider::Antigravity);
    }
}
