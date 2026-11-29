use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use windows::Foundation::TypedEventHandler;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as SessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackInfo as PlaybackInfo,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IInputStream};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{Interface, RuntimeType};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaState {
    pub active: bool,
    pub session_id: u64,
    pub can_toggle: bool,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub app_name: String,
    pub is_playing: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub playback_rate: f64,
    reported_position_secs: f64,
    timeline_updated: i64,
    pub thumbnail_bytes: Option<Arc<[u8]>>,
    pub thumbnail_id: u64,
}

impl MediaState {
    pub fn compact_contents_changed(&self, previous: &Self) -> bool {
        self.active != previous.active
            || self.session_id != previous.session_id
            || self.is_playing != previous.is_playing
            || self.title != previous.title
            || self.artist != previous.artist
            || self.album != previous.album
            || self.app_name != previous.app_name
            || self.thumbnail_id != previous.thumbnail_id
    }

    pub fn position_after(&self, elapsed: Duration) -> f64 {
        let position = if self.active && self.is_playing {
            self.position_secs + elapsed.as_secs_f64() * self.playback_rate
        } else {
            self.position_secs
        };
        if self.duration_secs > 0.0 { position.clamp(0.0, self.duration_secs) } else { position.max(0.0) }
    }

    pub fn reanchor(&mut self, previous: &Self, elapsed: Duration) {
        if !self.active {
            return;
        }
        if previous.active && previous.session_id == self.session_id
            && previous.title == self.title && previous.artist == self.artist && previous.album == self.album
            && previous.timeline_updated == self.timeline_updated && self.timeline_updated > 0
            && previous.reported_position_secs == self.reported_position_secs
        {
            // Some players publish pause/play before updating their timeline.
            self.position_secs = previous.position_after(elapsed);
        } else if self.is_playing && self.timeline_updated > 0
            && (!previous.active || previous.session_id != self.session_id
                || previous.timeline_updated != self.timeline_updated)
        {
            let now = unsafe { GetSystemTimePreciseAsFileTime() };
            let filetime = (i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime);
            let age = filetime.saturating_sub(self.timeline_updated);
            let limit = if self.duration_secs > 0.0 { self.duration_secs } else { 300.0 };
            if age > 0 && (age as f64 / 10_000_000.0) <= limit {
                self.position_secs = self.position_after(Duration::from_nanos(age as u64 * 100));
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
    Seek(f64),
}

#[derive(Default)]
struct ThumbCache {
    session: Option<Session>,
    title: String,
    artist: String,
    album: String,
    revision: u64,
    retry_at: Option<Instant>,
    bytes: Option<Arc<[u8]>>,
    id: u64,
}

impl ThumbCache {
    fn refresh(
        &mut self,
        session: &Session,
        track: (&str, &str, &str),
        revision: u64,
        read: impl FnOnce() -> Option<Vec<u8>>,
    ) {
        let now = Instant::now();
        let changed_track = self.session.as_ref() != Some(session)
            || (self.title.as_str(), self.artist.as_str(), self.album.as_str()) != track;
        if changed_track {
            self.session = Some(session.clone());
            self.title = track.0.into();
            self.artist = track.1.into();
            self.album = track.2.into();
            self.retry_at = Some(now + Duration::from_millis(500));
        } else if self.retry_at.is_some_and(|deadline| deadline <= now) {
            self.retry_at = None;
        } else if self.revision == revision {
            return;
        }
        self.revision = revision;
        let updated = read();
        if changed_track || self.bytes.as_deref() != updated.as_deref() {
            self.bytes = updated.map(Arc::from);
            self.id = self.id.wrapping_add(1);
        }
    }
}

pub struct MediaRequest {
    pub session_id: u64,
    pub command: MediaCommand,
}

pub enum MediaInput {
    Command(MediaRequest),
    Changed,
}

#[derive(Clone)]
struct MediaEventWake {
    sender: Weak<Sender<MediaInput>>,
    pending: Arc<AtomicBool>,
    metadata_revision: Arc<AtomicU64>,
}

impl MediaEventWake {
    fn handler<S: RuntimeType + 'static, E: RuntimeType + 'static>(&self, metadata: bool) -> TypedEventHandler<S, E> {
        let wake = self.clone();
        TypedEventHandler::new(move |_, _| {
            if metadata {
                wake.metadata_revision.fetch_add(1, Ordering::Release);
            }
            if !wake.pending.swap(true, Ordering::AcqRel) {
                if let Some(sender) = wake.sender.upgrade() {
                    let _ = sender.send(MediaInput::Changed);
                }
            }
            Ok(())
        })
    }

    fn accept(&self, input: MediaInput, commands: &mut VecDeque<MediaRequest>) {
        match input {
            MediaInput::Command(request) => commands.push_back(request),
            MediaInput::Changed => self.pending.store(false, Ordering::Release),
        }
    }
}

struct MediaSessionEvents {
    session: Session,
    playback: Option<i64>,
    properties: Option<i64>,
    timeline: Option<i64>,
}

impl MediaSessionEvents {
    fn new(session: Session, wake: &MediaEventWake) -> Self {
        Self {
            playback: session.PlaybackInfoChanged(&wake.handler(false)).ok(),
            properties: session.MediaPropertiesChanged(&wake.handler(true)).ok(),
            timeline: session.TimelinePropertiesChanged(&wake.handler(false)).ok(),
            session,
        }
    }
}

impl Drop for MediaSessionEvents {
    fn drop(&mut self) {
        if let Some(token) = self.playback { let _ = self.session.RemovePlaybackInfoChanged(token); }
        if let Some(token) = self.properties { let _ = self.session.RemoveMediaPropertiesChanged(token); }
        if let Some(token) = self.timeline { let _ = self.session.RemoveTimelinePropertiesChanged(token); }
    }
}

struct MediaManagerEvents {
    manager: SessionManager,
    list: Option<i64>,
    current: Option<i64>,
    sessions: Vec<MediaSessionEvents>,
}

impl MediaManagerEvents {
    fn new(manager: SessionManager, wake: &MediaEventWake) -> Self {
        Self {
            list: manager.SessionsChanged(&wake.handler(false)).ok(),
            current: manager.CurrentSessionChanged(&wake.handler(false)).ok(),
            manager,
            sessions: Vec::new(),
        }
    }

    fn watch(&mut self, sessions: &[Session], wake: &MediaEventWake) {
        self.sessions.retain(|observer| sessions.contains(&observer.session));
        for session in sessions {
            if !self.sessions.iter().any(|watch| &watch.session == session) {
                self.sessions.push(MediaSessionEvents::new(session.clone(), wake));
            }
        }
    }

    fn subscribed(&self) -> bool {
        self.list.is_some() && self.current.is_some() && self.sessions.iter()
            .all(|watch| watch.playback.is_some() && watch.properties.is_some() && watch.timeline.is_some())
    }
}

impl Drop for MediaManagerEvents {
    fn drop(&mut self) {
        if let Some(token) = self.list { let _ = self.manager.RemoveSessionsChanged(token); }
        if let Some(token) = self.current { let _ = self.manager.RemoveCurrentSessionChanged(token); }
    }
}

pub fn run_media_worker(
    input: Receiver<MediaInput>,
    sender: Weak<Sender<MediaInput>>,
    on_update: impl Fn(MediaState),
    on_rejected: impl Fn(),
) {
    let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
    let wake = MediaEventWake {
        sender,
        pending: Arc::new(AtomicBool::new(false)),
        metadata_revision: Arc::new(AtomicU64::new(0)),
    };
    let mut manager = None;
    let mut thumb_cache = ThumbCache::default();
    let mut selected = None;
    let mut session_id = 0u64;
    let mut last_state = MediaState::default();
    let mut pending_requests: VecDeque<MediaRequest> = VecDeque::new();

    loop {
        if manager.is_none() {
            manager = SessionManager::RequestAsync()
                .ok()
                .and_then(|op| op.get().ok())
                .map(|manager| MediaManagerEvents::new(manager, &wake));
        }

        let (session, mut state) = manager
            .as_mut()
            .and_then(|manager| {
                let (current, sessions) = list_media_sessions(&manager.manager);
                manager.watch(&sessions, &wake);
                select_media(current.as_ref(), sessions, selected.as_ref(), &mut thumb_cache,
                    wake.metadata_revision.load(Ordering::Acquire))
            })
            .map_or_else(|| (None, MediaState::default()), |(s, m)| (Some(s), m));
        if session != selected {
            session_id = session_id.wrapping_add(1);
            selected = session;
        }
        if state.active {
            state.session_id = session_id;
        }
        if state != last_state {
            last_state = state;
            on_update(last_state.clone());
        }

        if pending_requests.is_empty() {
            let wait = match manager.as_ref() {
                Some(manager) if manager.subscribed() && last_state.active && is_browser_player(&last_state.app_name) => {
                    Duration::from_millis(800)
                }
                Some(manager) if manager.subscribed() => Duration::from_secs(4),
                Some(_) => Duration::from_millis(350),
                None => Duration::from_secs(2),
            };
            let wait = thumb_cache.retry_at.filter(|_| last_state.active)
                .map_or(wait, |retry| wait.min(retry.saturating_duration_since(Instant::now())));
            match input.recv_timeout(wait) {
                Ok(event) => wake.accept(event, &mut pending_requests),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        while let Ok(event) = input.try_recv() {
            wake.accept(event, &mut pending_requests);
        }
        if let Some(mut request) = pending_requests.pop_front() {
            if matches!(request.command, MediaCommand::Seek(_)) {
                while matches!(
                    pending_requests.front().map(|r| r.command),
                    Some(MediaCommand::Seek(_))
                ) {
                    request = pending_requests.pop_front().unwrap();
                }
            }
            if selected.is_none() || request.session_id != session_id {
                if let Some(ref mgr) = manager {
                    let (current, sessions) = list_media_sessions(&mgr.manager);
                    if let Some((fresh_sess, _)) =
                        select_media(current.as_ref(), sessions, selected.as_ref(), &mut thumb_cache,
                            wake.metadata_revision.load(Ordering::Acquire))
                    {
                        if Some(&fresh_sess) != selected.as_ref() {
                            session_id = session_id.wrapping_add(1);
                            selected = Some(fresh_sess);
                        }
                    }
                }
            }
            let accepted = dispatch_media_command(selected.as_ref(), request.command);
            if accepted {
                std::thread::sleep(Duration::from_millis(45));
            } else {
                on_rejected();
            }
        }
    }

    drop(selected);
    drop(manager);
    if initialized {
        unsafe { CoUninitialize() };
    }
}

fn playback_priority(status: PlaybackStatus) -> u8 {
    match status {
        PlaybackStatus::Playing => 3,
        PlaybackStatus::Paused => 2,
        PlaybackStatus::Changing | PlaybackStatus::Opened => 1,
        _ => 0,
    }
}

fn list_media_sessions(manager: &SessionManager) -> (Option<Session>, Vec<Session>) {
    let current = manager
        .GetCurrentSession()
        .ok()
        .filter(|session| !session.as_raw().is_null());
    let mut sessions: Vec<Session> = manager
        .GetSessions()
        .ok()
        .map(|sessions| sessions.into_iter().collect())
        .unwrap_or_default();
    if let Some(session) = current.as_ref() {
        if !sessions.contains(session) {
            sessions.push(session.clone());
        }
    }
    (current, sessions)
}

fn is_browser_player(app: &str) -> bool {
    matches!(app, "Edge" | "Chrome" | "Firefox" | "Brave")
}

fn select_media(
    current: Option<&Session>,
    sessions: Vec<Session>,
    previous: Option<&Session>,
    thumb_cache: &mut ThumbCache,
    metadata_revision: u64,
) -> Option<(Session, MediaState)> {
    let mut candidates: Vec<_> = sessions
        .into_iter()
        .filter_map(|session| {
            let info = session.GetPlaybackInfo().ok()?;
            let priority = playback_priority(info.PlaybackStatus().ok()?);
            if priority == 0 {
                return None;
            }
            let updated = session
                .GetTimelineProperties()
                .ok()
                .and_then(|timeline| timeline.LastUpdatedTime().ok())
                .map_or(0, |time| time.UniversalTime);
            let rank = (
                priority,
                current == Some(&session),
                updated,
                previous == Some(&session),
            );
            Some((rank, session, info))
        })
        .collect();
    candidates.sort_by_key(|(rank, _, _)| std::cmp::Reverse(*rank));
    candidates.into_iter().find_map(|(_, session, info)| {
        read_media(&session, &info, thumb_cache, metadata_revision).map(|state| (session, state))
    })
}

fn send_media_key(vk: VIRTUAL_KEY) -> bool {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_EXTENDEDKEY,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

fn dispatch_media_command(session: Option<&Session>, cmd: MediaCommand) -> bool {
    match cmd {
        MediaCommand::TogglePlayPause => {
            let toggled = session.is_some_and(|session| {
                let Ok(info) = session.GetPlaybackInfo() else {
                    return false;
                };
                let Ok(controls) = info.Controls() else {
                    return false;
                };
                let op = if controls.IsPlayPauseToggleEnabled().unwrap_or(false) {
                    session.TryTogglePlayPauseAsync()
                } else if info.PlaybackStatus().ok() == Some(PlaybackStatus::Playing) {
                    session.TryPauseAsync()
                } else {
                    session.TryPlayAsync()
                };
                op.ok().and_then(|o| o.get().ok()).unwrap_or(false)
            });
            toggled || send_media_key(VK_MEDIA_PLAY_PAUSE)
        }
        MediaCommand::Next => {
            if let Some(session) = session {
                if session
                    .TrySkipNextAsync()
                    .ok()
                    .and_then(|op| op.get().ok())
                    .unwrap_or(false)
                {
                    return true;
                }
            }
            send_media_key(VK_MEDIA_NEXT_TRACK)
        }
        MediaCommand::Previous => {
            if let Some(session) = session {
                if session
                    .TrySkipPreviousAsync()
                    .ok()
                    .and_then(|op| op.get().ok())
                    .unwrap_or(false)
                {
                    return true;
                }
                if let Ok(tl) = session.GetTimelineProperties() {
                    let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
                    let pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
                    if pos.saturating_sub(start) > 3 * 10_000_000
                        && session
                            .TryChangePlaybackPositionAsync(start)
                            .ok()
                            .and_then(|op| op.get().ok())
                            .unwrap_or(false)
                    {
                        return true;
                    }
                }
            }
            send_media_key(VK_MEDIA_PREV_TRACK)
        }
        MediaCommand::Seek(target_secs) => {
            let Some(session) = session else {
                return false;
            };
            let (start_ticks, end_ticks) = match session.GetTimelineProperties() {
                Ok(tl) => (
                    tl.StartTime().map(|t| t.Duration).unwrap_or(0),
                    tl.EndTime().map(|t| t.Duration).unwrap_or(0),
                ),
                Err(_) => (0, 0),
            };
            let offset_ticks = (target_secs.max(0.0) * 10_000_000.0).round() as i64;
            let mut target_ticks = start_ticks.saturating_add(offset_ticks);
            if end_ticks > start_ticks {
                target_ticks = target_ticks.clamp(start_ticks, end_ticks);
            }
            session
                .TryChangePlaybackPositionAsync(target_ticks)
                .ok()
                .and_then(|op| op.get().ok())
                .unwrap_or(false)
        }
    }
}

fn read_media(
    session: &Session,
    info: &PlaybackInfo,
    thumb_cache: &mut ThumbCache,
    metadata_revision: u64,
) -> Option<MediaState> {
    let raw_app_id = session
        .SourceAppUserModelId()
        .map(|s| s.to_string())
        .unwrap_or_default();
    let app_name = friendly_app_name(&raw_app_id);

    let is_playing = info.PlaybackStatus().ok() == Some(PlaybackStatus::Playing);
    let controls = info.Controls().ok();
    let can_toggle = controls.as_ref().is_some_and(|controls| {
        controls.IsPlayPauseToggleEnabled().unwrap_or(false)
            || if is_playing {
                controls.IsPauseEnabled().unwrap_or(false)
            } else {
                controls.IsPlayEnabled().unwrap_or(false)
            }
    });
    let can_next = controls
        .as_ref()
        .is_some_and(|c| c.IsNextEnabled().unwrap_or(false));
    let can_previous = controls
        .as_ref()
        .is_some_and(|c| c.IsPreviousEnabled().unwrap_or(false));
    let can_seek = controls
        .as_ref()
        .is_some_and(|c| c.IsPlaybackPositionEnabled().unwrap_or(false));

    let (title, artist, album, thumb_ref) = match session.TryGetMediaPropertiesAsync() {
        Ok(op) => match op.get() {
            Ok(props) => (
                props.Title().map(|s| s.to_string()).unwrap_or_default(),
                props.Artist().map(|s| s.to_string()).unwrap_or_default(),
                props
                    .AlbumTitle()
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
                props.Thumbnail().ok(),
            ),
            Err(_) => (String::new(), String::new(), String::new(), None),
        },
        Err(_) => (String::new(), String::new(), String::new(), None),
    };

    if title.trim().is_empty() && artist.trim().is_empty() {
        return None;
    }

    let playback_rate = info.PlaybackRate().ok().and_then(|rate| rate.Value().ok())
        .filter(|rate| rate.is_finite()).unwrap_or(1.0);
    let (position_secs, duration_secs, timeline_updated) = match session.GetTimelineProperties() {
        Ok(tl) => {
            let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
            let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
            let pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
            let dur_ticks = (end - start).max(0);
            let pos_ticks = (pos - start).clamp(0, dur_ticks.max(pos - start));
            const TICKS_PER_SEC: f64 = 10_000_000.0;
            (
                pos_ticks as f64 / TICKS_PER_SEC,
                dur_ticks as f64 / TICKS_PER_SEC,
                tl.LastUpdatedTime().map_or(0, |updated| updated.UniversalTime),
            )
        }
        Err(_) => (0.0, 0.0, 0),
    };

    thumb_cache.refresh(session, (&title, &artist, &album), metadata_revision, || {
        thumb_ref.filter(|reference| !reference.as_raw().is_null())
            .and_then(|reference| read_thumbnail_bytes(&reference))
    });

    Some(MediaState {
        active: true,
        session_id: 0,
        can_toggle,
        can_next,
        can_previous,
        can_seek,
        title,
        artist,
        album,
        app_name,
        is_playing,
        position_secs,
        duration_secs,
        playback_rate,
        reported_position_secs: position_secs,
        timeline_updated,
        thumbnail_bytes: thumb_cache.bytes.clone(),
        thumbnail_id: thumb_cache.id,
    })
}

fn read_thumbnail_bytes(
    thumb_ref: &windows::Storage::Streams::IRandomAccessStreamReference,
) -> Option<Vec<u8>> {
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size_u64 = stream.Size().ok()?;
    if size_u64 == 0 || size_u64 > 4 * 1024 * 1024 {
        return None;
    }
    let size = size_u64 as u32;
    let input_stream: IInputStream = stream.cast().ok()?;
    let reader = DataReader::CreateDataReader(&input_stream).ok()?;
    let loaded = reader.LoadAsync(size).ok()?.get().ok()?;
    if loaded == 0 {
        return None;
    }
    let available = reader.UnconsumedBufferLength().ok()?.min(size);
    if available != size {
        return None;
    }
    let mut buf = vec![0u8; available as usize];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

fn friendly_app_name(app_id: &str) -> String {
    let lower = app_id.to_ascii_lowercase();
    if lower.contains("spotify") {
        "Spotify".to_string()
    } else if lower.contains("msedge") || lower.contains("edge") {
        "Edge".to_string()
    } else if lower.contains("chrome") {
        "Chrome".to_string()
    } else if lower.contains("firefox") {
        "Firefox".to_string()
    } else if lower.contains("applemusic") || lower.contains("itunes") {
        "Apple Music".to_string()
    } else if lower.contains("vlc") {
        "VLC".to_string()
    } else if lower.contains("zunemusic") {
        "Media Player".to_string()
    } else {
        let base = app_id
            .split('!')
            .next()
            .unwrap_or(app_id)
            .split('\\')
            .last()
            .unwrap_or(app_id);
        let cleaned = base.trim_end_matches(".exe").trim_end_matches(".EXE");
        if cleaned.is_empty() {
            "Media".to_string()
        } else {
            cleaned.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, MediaState, PlaybackStatus, playback_priority};

    #[test]
    fn playing_session_beats_a_paused_current_session() {
        assert!(
            playback_priority(PlaybackStatus::Playing) > playback_priority(PlaybackStatus::Paused)
        );
        assert!(
            playback_priority(PlaybackStatus::Paused) > playback_priority(PlaybackStatus::Opened)
        );
        assert_eq!(playback_priority(PlaybackStatus::Closed), 0);
        assert_eq!(playback_priority(PlaybackStatus::Stopped), 0);
    }

    #[test]
    fn playback_clock_keeps_subsecond_rate_and_stops_at_end() {
        let state = MediaState {
            active: true, is_playing: true, position_secs: 4.125, playback_rate: 1.5,
            duration_secs: 5.0, ..MediaState::default()
        };
        assert_eq!(state.position_after(Duration::from_millis(250)), 4.5);
        assert_eq!(state.position_after(Duration::from_secs(1)), 5.0);
    }

    #[test]
    fn playback_clock_honors_pause_and_seek_with_unchanged_timestamp() {
        let before = MediaState {
            active: true, session_id: 1, is_playing: true, title: "Demo".into(),
            position_secs: 12.5, reported_position_secs: 12.5, playback_rate: 1.0,
            duration_secs: 25.0, timeline_updated: 100, ..MediaState::default()
        };
        let mut paused = before.clone();
        paused.is_playing = false;
        paused.reanchor(&before, Duration::from_millis(250));
        assert_eq!(paused.position_after(Duration::from_secs(1)), 12.75);

        let mut unpaused = before.clone();
        unpaused.reanchor(&paused, Duration::from_secs(1));
        assert_eq!(unpaused.position_after(Duration::from_millis(250)), 13.0);

        let mut seek = before;
        seek.reported_position_secs = 3.25;
        seek.position_secs = 3.25;
        seek.reanchor(&unpaused, Duration::from_millis(500));
        assert_eq!(seek.position_after(Duration::from_millis(250)), 3.5);
    }
}
