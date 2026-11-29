use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::{GetNamedPipeServerProcessId, PeekNamedPipe};

const CHANNEL_EVENTS: [&str; 5] = [
    "VOICE_STATE_CREATE",
    "VOICE_STATE_UPDATE",
    "VOICE_STATE_DELETE",
    "SPEAKING_START",
    "SPEAKING_STOP",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Speaker {
    pub name: String,
    pub avatar_path: String,
    pub avatar: Option<Arc<[u8]>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Voice {
    pub channel_id: String,
    pub label: Option<String>,
    pub speakers: Vec<Speaker>,
}

#[derive(Default)]
struct VoiceSession {
    local_id: String,
    selected: Option<String>,
    label: Option<String>,
    members: HashMap<String, Speaker>,
    speaking: VecDeque<String>,
}

fn discord_id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 20 && id.bytes().all(|c| c.is_ascii_digit()))
}

impl VoiceSession {
    fn select(&mut self, id: Option<&str>) {
        if self.selected.as_deref() != id {
            self.selected = id.map(str::to_owned);
            self.label = None;
            self.members.clear();
            self.speaking.clear();
        }
    }

    fn member(&mut self, data: &Value) {
        let user = &data["user"];
        let Some(id) = discord_id(&user["id"]).filter(|id| *id != self.local_id) else {
            return;
        };
        let name = ["nick", "global_name", "username"]
            .into_iter()
            .zip([data, user, user])
            .find_map(|(key, value)| {
                value[key]
                    .as_str()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            })
            .unwrap_or("Speaker")
            .chars()
            .take(80)
            .collect();
        let avatar = user["avatar"].as_str().filter(|hash| {
            let hash = hash.strip_prefix("a_").unwrap_or(hash);
            hash.len() == 32 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())
        });
        let avatar_path = match avatar {
            Some(hash) => format!("/avatars/{id}/{hash}.png?size=32"),
            None => {
                let index = user["discriminator"]
                    .as_str()
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|&n| n != 0)
                    .map_or_else(|| (id.parse::<u64>().unwrap_or(0) >> 22) % 6, |n| n % 5);
                format!("/embed/avatars/{index}.png")
            }
        };
        self.members.insert(
            id.to_owned(),
            Speaker {
                name,
                avatar_path,
                avatar: None,
            },
        );
    }

    fn channel(&mut self, data: &Value) {
        self.select(discord_id(&data["id"]));
        self.label = data["name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|name| name.chars().take(96).collect());
        if let Some(members) = data["voice_states"].as_array() {
            for member in members.iter().take(500) {
                self.member(member);
            }
        }
    }

    fn event(&mut self, event: &str, data: &Value) {
        if self.selected.is_none()
            || self.local_id.is_empty()
            || data["channel_id"]
                .as_str()
                .is_some_and(|id| Some(id) != self.selected.as_deref())
        {
            return;
        }
        match event {
            "VOICE_STATE_CREATE" | "VOICE_STATE_UPDATE" => self.member(data),
            "VOICE_STATE_DELETE" | "SPEAKING_START" | "SPEAKING_STOP" => {
                let Some(id) =
                    discord_id(&data["user_id"]).or_else(|| discord_id(&data["user"]["id"]))
                else {
                    return;
                };
                if id == self.local_id {
                    return;
                }
                self.speaking.retain(|speaking| speaking != id);
                if event == "SPEAKING_START" && self.speaking.len() < 64 {
                    self.speaking.push_front(id.to_owned());
                } else if event == "VOICE_STATE_DELETE" {
                    self.members.remove(id);
                }
            }
            _ => {}
        }
    }

    fn voice(&self) -> Option<Voice> {
        Some(Voice {
            channel_id: self.selected.clone()?,
            label: self.label.clone(),
            speakers: self
                .speaking
                .iter()
                .filter_map(|id| self.members.get(id))
                .take(4)
                .cloned()
                .collect(),
        })
    }
}

#[derive(Default)]
pub struct VoiceRpc {
    connection: Option<Connection>,
    checked_at: Option<Instant>,
    avatars: Option<AvatarLoader>,
}

struct AvatarLoader {
    requests: mpsc::SyncSender<String>,
    results: mpsc::Receiver<(String, Option<Arc<[u8]>>)>,
    cache: HashMap<String, Option<Arc<[u8]>>>,
}

impl AvatarLoader {
    fn new() -> Self {
        let (requests, queue) = mpsc::sync_channel::<String>(12);
        let (sender, results) = mpsc::channel();
        std::thread::spawn(move || {
            for path in queue {
                let image = crate::lyrics::fetch_discord_avatar(&path).map(Arc::from);
                if sender.send((path, image)).is_err() {
                    break;
                }
            }
        });
        Self {
            requests,
            results,
            cache: HashMap::new(),
        }
    }

    fn load(&mut self, speakers: &mut [Speaker]) {
        for (path, avatar) in self.results.try_iter() {
            self.cache.insert(path, avatar);
        }
        if self.cache.len() > 100 {
            self.cache.clear();
        }
        for speaker in speakers {
            if let Some(image) = self.cache.get(&speaker.avatar_path) {
                speaker.avatar = image.clone();
            } else if self.requests.try_send(speaker.avatar_path.clone()).is_ok() {
                self.cache.insert(speaker.avatar_path.clone(), None);
            }
        }
    }
}

struct Connection {
    pipe: File,
    token: Option<String>,
    opened: Instant,
    authenticated: bool,
    counter: u64,
    selected_request: Option<String>,
    session: VoiceSession,
}

impl VoiceRpc {
    pub fn poll(&mut self, installed_exe: Option<&str>) -> Option<Option<Voice>> {
        if self.connection.is_none()
            && self
                .checked_at
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(12))
        {
            self.checked_at = Some(Instant::now());
            self.connection = installed_exe.and_then(|path| Connection::open(path).ok());
        }
        let connection = self.connection.as_mut()?;
        if connection.pump().is_err() {
            self.connection = None;
            self.checked_at = Some(Instant::now());
            return None;
        }
        if !connection.authenticated {
            return None;
        }
        let mut voice = connection.session.voice();
        if voice.is_none() && connection.selected_request.is_some() {
            return None;
        }
        if let Some(voice) = voice.as_mut().filter(|voice| !voice.speakers.is_empty()) {
            self.avatars
                .get_or_insert_with(AvatarLoader::new)
                .load(&mut voice.speakers);
        }
        Some(voice)
    }
}

impl Connection {
    fn open(installed_exe: &str) -> io::Result<Self> {
        let client = std::env::var("DYNAMIC_TASKBAR_DISCORD_CLIENT_ID").unwrap_or_default();
        let token = std::env::var("DYNAMIC_TASKBAR_DISCORD_OAUTH_TOKEN").unwrap_or_default();
        if client.is_empty()
            || !client.bytes().all(|byte| byte.is_ascii_digit())
            || token.is_empty()
        {
            return Err(io::ErrorKind::NotFound.into());
        }
        for index in 0..10 {
            if let Ok(pipe) = OpenOptions::new()
                .read(true)
                .write(true)
                .open(format!(r"\\.\pipe\discord-ipc-{index}"))
            {
                let mut pid = 0;
                if unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }
                    .is_err()
                    || !crate::discord::process_exe_path(pid)
                        .is_some_and(|path| path.eq_ignore_ascii_case(installed_exe))
                {
                    continue;
                }
                let mut connection = Self {
                    pipe,
                    token: Some(token),
                    opened: Instant::now(),
                    authenticated: false,
                    counter: 0,
                    selected_request: None,
                    session: VoiceSession::default(),
                };
                connection.write(
                    0,
                    &json!({"v":1, "client_id":client}).to_string().into_bytes(),
                )?;
                return Ok(connection);
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }

    fn write(&mut self, op: u32, data: &[u8]) -> io::Result<()> {
        let mut frame = Vec::with_capacity(8 + data.len());
        frame.extend(op.to_le_bytes());
        frame.extend((data.len() as u32).to_le_bytes());
        frame.extend(data);
        self.pipe.write_all(&frame)
    }

    fn command(&mut self, cmd: &str, args: Value, event: Option<&str>) -> io::Result<String> {
        self.counter += 1;
        let nonce = self.counter.to_string();
        let mut payload = json!({ "cmd": cmd, "args": args, "nonce": nonce });
        if let Some(event) = event {
            payload["evt"] = json!(event);
        }
        self.write(1, payload.to_string().as_bytes())?;
        Ok(nonce)
    }

    fn pump(&mut self) -> io::Result<()> {
        if !self.authenticated && self.opened.elapsed() > Duration::from_secs(6) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        for _ in 0..64 {
            let mut header = [0u8; 8];
            let (mut read, mut available) = (0, 0);
            unsafe {
                PeekNamedPipe(
                    HANDLE(self.pipe.as_raw_handle()),
                    Some(header.as_mut_ptr().cast()),
                    8,
                    Some(&mut read),
                    Some(&mut available),
                    None,
                )
            }
            .map_err(io::Error::other)?;
            if read < 8 {
                break;
            }
            let op = u32::from_le_bytes(header[..4].try_into().unwrap());
            let len = u32::from_le_bytes(header[4..].try_into().unwrap());
            if len > 768 * 1024 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if available < len + 8 {
                break;
            }
            let mut frame = vec![0; len as usize + 8];
            self.pipe.read_exact(&mut frame)?;
            match op {
                1 => self.frame(serde_json::from_slice(&frame[8..]).map_err(io::Error::other)?)?,
                2 => return Err(io::ErrorKind::ConnectionAborted.into()),
                3 => self.write(4, &frame[8..])?,
                _ => {}
            }
        }
        Ok(())
    }

    fn select(&mut self, id: Option<&str>) -> io::Result<()> {
        if self.session.selected.as_deref() == id {
            return Ok(());
        }
        if let Some(old) = self.session.selected.clone() {
            for event in CHANNEL_EVENTS {
                self.command("UNSUBSCRIBE", json!({"channel_id":old}), Some(event))?;
            }
        }
        self.session.select(id);
        if let Some(id) = id {
            for event in CHANNEL_EVENTS {
                self.command("SUBSCRIBE", json!({"channel_id":id}), Some(event))?;
            }
        }
        Ok(())
    }

    fn frame(&mut self, frame: Value) -> io::Result<()> {
        let data = &frame["data"];
        let cmd = frame["cmd"].as_str().unwrap_or("");
        let event = frame["evt"].as_str().unwrap_or("");
        if event == "ERROR" {
            if !self.authenticated || cmd == "GET_SELECTED_VOICE_CHANNEL" || cmd == "SUBSCRIBE" {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            return Ok(());
        }
        match (cmd, event) {
            ("DISPATCH", "READY") => {
                if let Some(token) = self.token.take() {
                    self.command("AUTHENTICATE", json!({"access_token":token}), None)?;
                }
            }
            ("AUTHENTICATE", _) if !self.authenticated => {
                let id = discord_id(&data["user"]["id"]).ok_or(io::ErrorKind::InvalidData)?;
                self.session.local_id = id.to_owned();
                self.authenticated = true;
                self.command("SUBSCRIBE", json!({}), Some("VOICE_CHANNEL_SELECT"))?;
                self.selected_request =
                    Some(self.command("GET_SELECTED_VOICE_CHANNEL", json!({}), None)?);
            }
            ("DISPATCH", "VOICE_CHANNEL_SELECT") if self.authenticated => {
                self.select(discord_id(&data["channel_id"]))?;
                self.selected_request =
                    Some(self.command("GET_SELECTED_VOICE_CHANNEL", json!({}), None)?);
            }
            ("GET_SELECTED_VOICE_CHANNEL", _)
                if self.authenticated
                    && frame["nonce"].as_str() == self.selected_request.as_deref() =>
            {
                self.selected_request = None;
                self.select(discord_id(&data["id"]))?;
                self.session.channel(data);
            }
            ("DISPATCH", event) if self.authenticated => self.session.event(event, data),
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_shows_only_other_members_who_are_currently_speaking() {
        let mut session = VoiceSession {
            local_id: "1".into(),
            ..Default::default()
        };
        session.channel(&json!({
            "id":"100", "name":"Lounge",
            "voice_states":[
                {"user":{"id":"1","username":"Me"}},
                {"nick":"Friend","user":{"id":"2","username":"friend","avatar":"abcdabcdabcdabcdabcdabcdabcdabcd"}},
                {"user":{"id":"3","username":"Quiet"}}
            ]
        }));
        session.event("SPEAKING_START", &json!({"user_id":"1","channel_id":"100"}));
        session.event("SPEAKING_START", &json!({"user_id":"2","channel_id":"100"}));
        session.event("SPEAKING_START", &json!({"user_id":"3","channel_id":"200"}));

        let voice = session.voice().unwrap();
        assert_eq!(voice.label.as_deref(), Some("Lounge"));
        assert_eq!(voice.speakers.len(), 1);
        assert_eq!(voice.speakers[0].name, "Friend");
        assert_eq!(
            voice.speakers[0].avatar_path,
            "/avatars/2/abcdabcdabcdabcdabcdabcdabcdabcd.png?size=32"
        );

        session.event("SPEAKING_STOP", &json!({"user_id":"2","channel_id":"100"}));
        assert!(session.voice().unwrap().speakers.is_empty());

        session.event("SPEAKING_START", &json!({"user_id":"2","channel_id":"100"}));
        session.channel(&json!({"id":"200","name":"Studio","voice_states":[]}));
        let voice = session.voice().unwrap();
        assert_eq!(voice.label.as_deref(), Some("Studio"));
        assert!(voice.speakers.is_empty());
        session.channel(&Value::Null);
        assert!(session.voice().is_none());
    }
}
