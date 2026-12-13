//! Now playing (Windows media transport controls) and synced lyrics (LRCLIB).
//!
//! A worker thread talks to the system media session: it subscribes to the
//! session events, reads the track, timeline
//! and thumbnail, executes the transport commands sent by the UI and fetches
//! lyrics on track change. Results reach the page through an mpsc channel.
//! The collapsed notch shows a live activity (art, title, audio bars) while
//! something plays.

mod images;
mod sessions;
mod transport;

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use windows::Foundation::{EventRegistrationToken, TimeSpan, TypedEventHandler};
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionMediaProperties as MediaProps,
    MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
};

use crate::gfx::{Align, Color, DrawCtx, Point, Rect, TextStyle, Weight};
use crate::http;
use crate::pages::{Activity, Host, Mouse, Page};
use crate::theme;
use crate::worker::{self, Waker};
use sessions::{browser_app, SessionId, Sessions, Source};
use transport::{Playback, SeekBounds, Transport};

/// Collapsed notch width while the media activity is shown.
const ACTIVITY_W: f32 = 230.0;
/// How long the activity stays after pausing.
const PAUSE_HOLD: Duration = Duration::from_secs(10);
/// Reconcile providers that occasionally omit events.
const RECONCILE_EVERY: Duration = Duration::from_secs(15);
const RETRY_EVERY: Duration = Duration::from_secs(1);
/// While the page is on screen and playing, the ticker wakes the shell this often.
const FAST_TICK: Duration = Duration::from_millis(200);
const LYRIC_LINE_H: f32 = 19.0;
const LYRIC_SCROLL_SECS: f32 = 0.35;
const MAX_THUMB_BYTES: u32 = 8 * 1024 * 1024;
const MAX_ART_TRIES: u8 = 6;
const ART_CACHE_SIZE: usize = 8;
const GLYPH_MUSIC: &str = "\u{E8D6}";
const GLYPH_PREV: &str = "\u{E892}";
const GLYPH_NEXT: &str = "\u{E893}";
const GLYPH_PLAY: &str = "\u{E768}";
const GLYPH_PAUSE: &str = "\u{E769}";
const GLYPH_STOP: &str = "\u{E71A}";
const GLYPH_SHUFFLE: &str = "\u{E8B1}";
const GLYPH_REPEAT: &str = "\u{E8EE}";
const GLYPH_REPEAT_ONE: &str = "\u{E8ED}";
const CARD_ACCENT: Color = Color::rgba(0.93, 0.30, 0.62, 1.0);

// ---------------------------------------------------------------------------
// Shared data between the page, the worker and the ticker
// ---------------------------------------------------------------------------

struct Shared {
    epoch: Instant,
    /// Milliseconds since `epoch` (+1) of the last `draw`; 0 = never.
    last_draw_ms: AtomicU64,
    playing: AtomicBool,
    closed: AtomicBool,
}

impl Shared {
    fn touch(&self) -> bool {
        let now = self.epoch.elapsed().as_millis() as u64 + 1;
        let last = self.last_draw_ms.swap(now, Ordering::Relaxed);
        last == 0 || now.saturating_sub(last) >= 700
    }

    fn drawn_recently(&self) -> bool {
        let last = self.last_draw_ms.load(Ordering::Relaxed);
        let now = self.epoch.elapsed().as_millis() as u64 + 1;
        last != 0 && now.saturating_sub(last) < 700
    }

    /// True while the expanded page is visible and something plays, so it
    /// should redraw several times per second (progress bar, lyrics).
    fn wants_fast_redraw(&self) -> bool {
        self.playing.load(Ordering::Relaxed) && self.drawn_recently()
    }
}

#[derive(Clone)]
enum Lyrics {
    Loading,
    Missing,
    /// (seconds, text) sorted by time.
    Synced(Vec<(f32, String)>),
    Plain(Vec<String>),
}

struct Snapshot {
    session: SessionId,
    key: u64,
    title: String,
    artist: String,
    album: String,
    source: String,
    playback: Playback,
    /// Position in seconds at `sampled`.
    position: f32,
    /// Track length in seconds; 0 when unknown (live streams).
    duration: f32,
    sampled: Instant,
}

impl Snapshot {
    /// Position extrapolated to now while playing.
    fn position_now(&self) -> f32 {
        let mut pos = self.position;
        if self.playback.playing {
            pos += self.sampled.elapsed().as_secs_f32() * self.playback.rate;
        }
        if self.duration > 0.0 {
            pos = pos.min(self.duration);
        }
        pos.max(0.0)
    }
}

enum Msg {
    Sources { entries: Vec<Source>, selection: Option<SessionId> },
    Session(Option<Snapshot>),
    Art { key: u64, art: Artwork },
    Lyrics { key: u64, lyrics: Lyrics },
    ControlRejected(SessionId),
}

type Artwork = (images::Image, Option<Color>);

enum Cmd {
    Refresh,
    RefreshSources,
    Metadata,
    Preferences,
    Visible,
    Stop,
    Select(Option<SessionId>),
    Control(SessionId, Transport),
}

fn track_key(session: SessionId, title: &str, artist: &str, album: &str) -> u64 {
    let mut h = DefaultHasher::new();
    session.hash(&mut h);
    title.hash(&mut h);
    artist.hash(&mut h);
    album.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------
// Worker: media session
// ---------------------------------------------------------------------------

struct Subscription {
    session: Session,
    id: SessionId,
    tokens: [Option<EventRegistrationToken>; 3],
}

impl Subscription {
    fn remove(&self) {
        if let Some(t) = self.tokens[0] {
            let _ = self.session.RemoveMediaPropertiesChanged(t);
        }
        if let Some(t) = self.tokens[1] {
            let _ = self.session.RemovePlaybackInfoChanged(t);
        }
        if let Some(t) = self.tokens[2] {
            let _ = self.session.RemoveTimelinePropertiesChanged(t);
        }
    }

    fn is_complete(&self) -> bool {
        self.tokens.iter().all(Option::is_some)
    }
}

fn subscribe(session: &Session, tx: &Sender<Cmd>) -> [Option<EventRegistrationToken>; 3] {
    let t0 = tx.clone();
    let a = session
        .MediaPropertiesChanged(&TypedEventHandler::<Session, MediaPropertiesChangedEventArgs>::new(move |_, _| {
            let _ = t0.send(Cmd::Metadata);
            Ok(())
        }))
        .ok();
    let t1 = tx.clone();
    let b = session
        .PlaybackInfoChanged(&TypedEventHandler::<Session, PlaybackInfoChangedEventArgs>::new(move |_, _| {
            let _ = t1.send(Cmd::Refresh);
            Ok(())
        }))
        .ok();
    let t2 = tx.clone();
    let c = session
        .TimelinePropertiesChanged(&TypedEventHandler::<Session, TimelinePropertiesChangedEventArgs>::new(move |_, _| {
            let _ = t2.send(Cmd::Refresh);
            Ok(())
        }))
        .ok();
    [a, b, c]
}

struct WorkerState {
    sessions: Sessions,
    selection: Option<SessionId>,
    sent_sources: (Vec<Source>, Option<SessionId>),
    sub: Option<Subscription>,
    props: Option<MediaProps>,
    key: Option<u64>,
    art_loaded: bool,
    art_tries: u8,
    art_cache: VecDeque<(u64, Artwork)>,
    cache: Arc<Mutex<HashMap<u64, Lyrics>>>,
}

impl WorkerState {
    /// Keeps the session event subscriptions on the current session.
    fn sync_subscription(&mut self, session: Option<(SessionId, &Session)>, tx: &Sender<Cmd>) -> bool {
        if self.sub.as_ref().map(|sub| sub.id) == session.map(|(id, _)| id) {
            return false;
        }
        if let Some(sub) = self.sub.take() {
            sub.remove();
        }
        if let Some((id, session)) = session {
            let tokens = subscribe(session, tx);
            self.sub = Some(Subscription { session: session.clone(), id, tokens });
        }
        self.key = None;
        self.props = None;
        true
    }

    fn retry_quickly(&self, manager_events_ready: bool) -> bool {
        !manager_events_ready || self.sub.as_ref().is_some_and(|sub| {
            !sub.is_complete() || self.props.is_none() || (!self.art_loaded && self.art_tries < MAX_ART_TRIES)
        })
    }
}

fn run_worker(cmd_rx: Receiver<Cmd>, cmd_tx: Sender<Cmd>, out: Sender<Msg>, shared: Arc<Shared>, waker: Waker) {
    let manager = loop {
        if shared.closed.load(Ordering::Relaxed) {
            return;
        }
        match Manager::RequestAsync().and_then(|op| op.get()) {
            Ok(m) => break m,
            Err(_) => if matches!(cmd_rx.recv_timeout(Duration::from_secs(5)), Ok(Cmd::Stop) | Err(RecvTimeoutError::Disconnected)) { return; },
        }
    };

    let tx = cmd_tx.clone();
    let manager_token = manager
        .CurrentSessionChanged(&TypedEventHandler::<Manager, CurrentSessionChangedEventArgs>::new(move |_, _| {
            let _ = tx.send(Cmd::RefreshSources);
            Ok(())
        }))
        .ok();
    let tx = cmd_tx.clone();
    let sessions_token = manager
        .SessionsChanged(&TypedEventHandler::<Manager, SessionsChangedEventArgs>::new(move |_, _| {
            let _ = tx.send(Cmd::RefreshSources);
            Ok(())
        }))
        .ok();

    let mut state = WorkerState {
        sessions: Sessions::load(),
        selection: None,
        sent_sources: Default::default(),
        sub: None,
        props: None,
        key: None,
        art_loaded: false,
        art_tries: 0,
        art_cache: VecDeque::new(),
        cache: Arc::new(Mutex::new(HashMap::new())),
    };

    let manager_events_ready = manager_token.is_some() && sessions_token.is_some();
    let mut reconcile_at = Instant::now();
    loop {
        if shared.closed.load(Ordering::Relaxed) {
            break;
        }
        let fast = shared.wants_fast_redraw();
        let wait = reconcile_at.saturating_duration_since(Instant::now());
        let timeout = if fast { wait.min(FAST_TICK) } else { wait };
        let mut cmds = Vec::new();
        match cmd_rx.recv_timeout(timeout) {
            Ok(c) => cmds.push(c),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(c) = cmd_rx.try_recv() {
            cmds.push(c);
        }
        if shared.closed.load(Ordering::Relaxed) || cmds.iter().any(|cmd| matches!(cmd, Cmd::Stop)) {
            break;
        }
        let reconcile = Instant::now() >= reconcile_at;
        let preferences = cmds.iter().any(|cmd| matches!(cmd, Cmd::Preferences)) && state.sessions.reload_policy();
        let sources_changed = reconcile || preferences || cmds.iter().any(|cmd| matches!(cmd, Cmd::RefreshSources | Cmd::Control(..)));
        if sources_changed {
            state.sessions.refresh(&manager);
            if state.selection.is_some_and(|id| !state.sessions.contains(id)) {
                state.selection = None;
            }
        }
        let metadata_event = cmds.iter().any(|cmd| matches!(cmd, Cmd::Metadata));
        let metadata = reconcile || metadata_event;
        let mut update = sources_changed || metadata;
        for cmd in cmds {
            match cmd {
                Cmd::Select(id) => {
                    state.selection = id.filter(|id| state.sessions.contains(*id));
                    update = true;
                }
                Cmd::Control(id, transport) => {
                    if let Some((active, session)) = state.sessions.active(state.selection) {
                        if active == id && !transport::run(session, transport) {
                            let _ = out.send(Msg::ControlRejected(id));
                            waker.wake();
                        }
                    }
                }
                Cmd::Refresh => update = true,
                Cmd::RefreshSources | Cmd::Metadata | Cmd::Preferences | Cmd::Visible | Cmd::Stop => {}
            }
        }
        if !update {
            if fast {
                waker.wake();
            }
            continue;
        }
        let sources = (state.sessions.sources(), state.selection);
        if sources != state.sent_sources {
            if out.send(Msg::Sources { entries: sources.0.clone(), selection: sources.1 }).is_err() {
                break;
            }
            state.sent_sources = sources;
            waker.wake();
        }
        if !refresh(&mut state, metadata, metadata_event, &cmd_tx, &out, &waker) {
            break;
        }
        // Frequent timeline events should never push the safety reconciliation far into the future.
        let interval = if state.retry_quickly(manager_events_ready) { RETRY_EVERY } else { RECONCILE_EVERY };
        let deadline = Instant::now() + interval;
        reconcile_at = if reconcile { deadline } else { reconcile_at.min(deadline) };
    }

    if let Some(sub) = state.sub.take() {
        sub.remove();
    }
    if let Some(token) = manager_token {
        let _ = manager.RemoveCurrentSessionChanged(token);
    }
    if let Some(token) = sessions_token {
        let _ = manager.RemoveSessionsChanged(token);
    }
}

/// Reads the current session and sends updates. Returns false when the page is gone.
fn refresh(state: &mut WorkerState, metadata: bool, metadata_event: bool, cmd_tx: &Sender<Cmd>, out: &Sender<Msg>, waker: &Waker) -> bool {
    let session = state.sessions.active(state.selection).map(|(id, session)| (id, session.clone()));
    let switched = state.sync_subscription(session.as_ref().map(|(id, session)| (*id, session)), cmd_tx);

    let Some((session_id, session)) = session else {
        if !switched {
            return true;
        }
        state.key = None;
        let alive = out.send(Msg::Session(None)).is_ok();
        waker.wake();
        return alive;
    };

    if switched || metadata {
        if let Ok(props) = session.TryGetMediaPropertiesAsync().and_then(|op| op.get()) {
            state.props = Some(props);
        }
    }
    let props = state.props.as_ref();
    let text = |r: windows::core::Result<windows::core::HSTRING>| r.map(|s| s.to_string_lossy()).unwrap_or_default();
    let title = props.map(|p| text(p.Title())).unwrap_or_default();
    let artist = props.map(|p| text(p.Artist())).unwrap_or_default();
    let album = props.map(|p| text(p.AlbumTitle())).unwrap_or_default();
    let source = session.SourceAppUserModelId().map(|s| s.to_string_lossy()).unwrap_or_default();
    let mut playback = Playback::read(&session);
    let (position, duration) = read_timeline(&session, playback);
    playback.seek &= duration > 0.0 && SeekBounds::read(&session).is_some();
    let key = track_key(session_id, &title, &artist, &album);
    let new_track = state.key != Some(key);

    let snapshot = Snapshot {
        session: session_id,
        key,
        title: title.clone(),
        artist: artist.clone(),
        album: album.clone(),
        source,
        playback,
        position,
        duration,
        sampled: Instant::now(),
    };
    if out.send(Msg::Session(Some(snapshot))).is_err() {
        return false;
    }

    if new_track {
        state.key = Some(key);
        state.art_loaded = false;
        state.art_tries = 0;
        start_lyrics(state, key, title, artist, album, duration, out, waker);
        if let Some(cached) = state.art_cache.iter().position(|(cached, _)| *cached == key)
            .and_then(|index| state.art_cache.remove(index))
        {
            state.art_loaded = true;
            if out.send(Msg::Art { key, art: cached.1.clone() }).is_err() {
                return false;
            }
            state.art_cache.push_back(cached);
        }
    }

    if metadata_event || ((new_track || metadata) && !state.art_loaded && state.art_tries < MAX_ART_TRIES) {
        state.art_tries = state.art_tries.saturating_add(1);
        let image = props.and_then(|props| props.Thumbnail().ok())
            .and_then(|cover| images::read_stream(cover, MAX_THUMB_BYTES))
            .and_then(|bytes| images::artwork(&bytes).ok());
        if let Some((image, tint)) = image {
            state.art_loaded = true;
            if !state.art_cache.iter().any(|(cached, art)| *cached == key && art.0.key == image.key) {
                let art = (image, tint.map(pill_shade));
                state.art_cache.retain(|(cached, _)| *cached != key);
                if state.art_cache.len() == ART_CACHE_SIZE {
                    state.art_cache.pop_front();
                }
                state.art_cache.push_back((key, art.clone()));
                if out.send(Msg::Art { key, art }).is_err() {
                    return false;
                }
            }
        }
    }

    waker.wake();
    true
}

/// (position, duration) in seconds. While playing, the position is advanced by
/// the time since the app last reported it.
fn read_timeline(session: &Session, playback: Playback) -> (f32, f32) {
    let Ok(tl) = session.GetTimelineProperties() else { return (0.0, 0.0) };
    let secs = |r: windows::core::Result<TimeSpan>| r.map(|t| t.Duration as f64 / 1e7).unwrap_or(0.0);
    let start = secs(tl.StartTime());
    let end = secs(tl.EndTime());
    let mut pos = secs(tl.Position()) - start;
    let dur = (end - start).max(0.0);
    if playback.playing {
        if let Ok(updated) = tl.LastUpdatedTime() {
            let updated = updated.UniversalTime as f64 / 1e7;
            if updated > 0.0 {
                // FILETIME epoch (1601) is 11 644 473 600 s before the Unix epoch.
                let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
                    + 11_644_473_600.0;
                let age = now - updated;
                if (0.0..=600.0).contains(&age) {
                    pos += age * f64::from(playback.rate);
                }
            }
        }
    }
    pos = if dur > 0.0 { pos.clamp(0.0, dur) } else { pos.max(0.0) };
    (pos as f32, dur as f32)
}

/// Alpha-weighted 4-bit RGB buckets; muted and dark pixels have less influence.
fn dominant_color(pixels: &[u8]) -> Option<Color> {
    let mut buckets = vec![[0.0f32; 5]; 4096];
    let mut total = [0.0f32; 4];
    let mut colorful = false;
    for p in pixels.chunks_exact(4) {
        if p[3] == 0 {
            continue;
        }
        let alpha = p[3] as f32 / 255.0;
        // WIC returns premultiplied BGRA; recover straight RGB before voting.
        let r = (p[2] as f32 / p[3] as f32).min(1.0);
        let g = (p[1] as f32 / p[3] as f32).min(1.0);
        let b = (p[0] as f32 / p[3] as f32).min(1.0);
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let saturation = if max > 0.0 { (max - min) / max } else { 0.0 };
        let brightness = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        colorful |= saturation > 0.15 && brightness >= 0.12;
        let weight = alpha * saturation.powi(2).max(0.01)
            * if brightness < 0.12 { 0.02 } else { 1.0 };
        let index = (((r * 255.0) as usize) >> 4) << 8
            | (((g * 255.0) as usize) >> 4) << 4
            | ((b * 255.0) as usize) >> 4;
        let bucket = &mut buckets[index];
        bucket[0] += weight;
        bucket[1] += r * alpha;
        bucket[2] += g * alpha;
        bucket[3] += b * alpha;
        bucket[4] += alpha;
        total[0] += r * alpha;
        total[1] += g * alpha;
        total[2] += b * alpha;
        total[3] += alpha;
    }
    if total[3] == 0.0 {
        return None;
    }
    if colorful {
        let best = buckets.iter().max_by(|a, b| a[0].total_cmp(&b[0])).unwrap();
        Some(Color::rgba((best[1] / best[4]).clamp(0.0, 1.0), (best[2] / best[4]).clamp(0.0, 1.0), (best[3] / best[4]).clamp(0.0, 1.0), 1.0))
    } else {
        Some(Color::rgba((total[0] / total[3]).clamp(0.0, 1.0), (total[1] / total[3]).clamp(0.0, 1.0), (total[2] / total[3]).clamp(0.0, 1.0), 1.0))
    }
}

/// Preserves hue while clamping HSL lightness and saturation for a pill.
fn pill_shade(c: Color) -> Color {
    let max = c.r.max(c.g).max(c.b);
    let min = c.r.min(c.g).min(c.b);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    let l = lightness.clamp(0.28, 0.42);
    if delta <= f32::EPSILON {
        return Color::rgba(l, l, l, 1.0);
    }
    let saturation = (delta / (1.0 - (2.0 * lightness - 1.0).abs()).max(f32::EPSILON)).min(0.75);
    let chroma = (1.0 - (2.0 * l - 1.0).abs()) * saturation;
    let m = l - chroma / 2.0;
    let channel = |v: f32| (v - min) / delta * chroma + m;
    Color::rgba(channel(c.r), channel(c.g), channel(c.b), 1.0)
}

// ---------------------------------------------------------------------------
// Lyrics (LRCLIB)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn start_lyrics(
    state: &WorkerState,
    key: u64,
    title: String,
    artist: String,
    album: String,
    duration: f32,
    out: &Sender<Msg>,
    waker: &Waker,
) {
    if title.is_empty() {
        let _ = out.send(Msg::Lyrics { key, lyrics: Lyrics::Missing });
        return;
    }
    let cached = state.cache.lock().ok().and_then(|c| c.get(&key).cloned());
    if let Some(lyrics) = cached {
        let _ = out.send(Msg::Lyrics { key, lyrics });
        return;
    }
    let cache = state.cache.clone();
    let out = out.clone();
    let waker = *waker;
    worker::spawn("media-lyrics", move || {
        let (lyrics, cacheable) = fetch_lyrics(&title, &artist, &album, duration);
        if cacheable {
            if let Ok(mut c) = cache.lock() {
                if c.len() > 64 {
                    c.clear();
                }
                c.insert(key, lyrics.clone());
            }
        }
        let _ = out.send(Msg::Lyrics { key, lyrics });
        waker.wake();
    });
}

/// Returns the lyrics and whether the answer is definitive (cacheable).
fn fetch_lyrics(title: &str, artist: &str, album: &str, duration: f32) -> (Lyrics, bool) {
    let mut url = format!(
        "https://lrclib.net/api/get?track_name={}&artist_name={}",
        http::encode(title),
        http::encode(artist)
    );
    if !album.is_empty() {
        url.push_str(&format!("&album_name={}", http::encode(album)));
    }
    if duration >= 1.0 {
        url.push_str(&format!("&duration={}", duration.round() as u32));
    }
    let mut definitive = false;
    if let Ok(value) = http::get_json(&url) {
        definitive = true;
        if let Some(lyrics) = lyrics_from_value(&value) {
            return (lyrics, true);
        }
    }

    let url = format!(
        "https://lrclib.net/api/search?track_name={}&artist_name={}",
        http::encode(title),
        http::encode(artist)
    );
    if let Ok(value) = http::get_json(&url) {
        definitive = true;
        if let Some(items) = value.as_array() {
            // First result with synced lyrics, else the first with plain ones.
            let mut plain = None;
            for item in items {
                match lyrics_from_value(item) {
                    Some(l @ Lyrics::Synced(_)) => return (l, true),
                    Some(l) => {
                        if plain.is_none() {
                            plain = Some(l);
                        }
                    }
                    None => {}
                }
            }
            if let Some(l) = plain {
                return (l, true);
            }
        }
    }
    (Lyrics::Missing, definitive)
}

fn lyrics_from_value(v: &Value) -> Option<Lyrics> {
    if let Some(s) = v.get("syncedLyrics").and_then(Value::as_str) {
        let lines = parse_lrc(s);
        if !lines.is_empty() {
            return Some(Lyrics::Synced(lines));
        }
    }
    if let Some(p) = v.get("plainLyrics").and_then(Value::as_str) {
        let mut lines: Vec<String> = p.lines().map(|l| l.trim().to_string()).collect();
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        let first = lines.iter().position(|l| !l.is_empty()).unwrap_or(lines.len());
        lines.drain(..first);
        if !lines.is_empty() {
            return Some(Lyrics::Plain(lines));
        }
    }
    None
}

/// Parses `[mm:ss.xx] text` lines (several timestamps per line allowed);
/// metadata tags such as `[ar:..]` are skipped.
fn parse_lrc(text: &str) -> Vec<(f32, String)> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            match parse_timestamp(&stripped[..end]) {
                Some(t) => {
                    times.push(t);
                    rest = &stripped[end + 1..];
                }
                None => break,
            }
        }
        if times.is_empty() {
            continue;
        }
        let line = rest.trim().to_string();
        for t in times {
            out.push((t, line.clone()));
        }
    }
    out.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    out
}

fn parse_timestamp(s: &str) -> Option<f32> {
    let (m, sec) = s.split_once(':')?;
    let m: u32 = m.trim().parse().ok()?;
    let sec: f32 = sec.trim().parse().ok()?;
    if !sec.is_finite() || sec < 0.0 {
        return None;
    }
    Some(m as f32 * 60.0 + sec)
}

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    SourcePicker,
    Source(Option<SessionId>),
    Art,
    Prev,
    Play,
    Next,
    Stop,
    Shuffle,
    Repeat,
    Seek,
    LyricsToggle,
}

struct Layout {
    source: Rect,
    art: Rect,
    title: Rect,
    app: Rect,
    artist: Rect,
    bar: Rect,
    bar_hit: Rect,
    times: Rect,
    /// Lyrics replace title/artist/progress in this rect.
    lyrics: Rect,
    prev: Rect,
    play: Rect,
    next: Rect,
    stop: Rect,
    shuffle: Rect,
    repeat: Rect,
    pill: Rect,
}

fn layout(area: Rect) -> Layout {
    let art = Rect::new(area.x, area.y + 21.0, 64.0, 64.0);
    let body = Rect::new(area.x + 76.0, area.y, (area.w - 76.0).max(0.0), area.h);
    let row = Rect::new(body.x, area.y + 60.0, body.w, 24.0);
    let button = |index: f32| Rect::new(body.x + index * 28.0, row.y, 26.0, 24.0);
    Layout {
        source: Rect::new(area.x, area.y, 64.0, 17.0),
        art,
        title: Rect::new(body.x, area.y + 2.0, body.w - 100.0, 18.0),
        app: Rect::new(body.right() - 94.0, area.y + 2.0, 94.0, 18.0),
        artist: Rect::new(body.x, area.y + 20.0, body.w, 16.0),
        bar: Rect::new(body.x, area.y + 42.0, body.w, 3.0),
        bar_hit: Rect::new(body.x, area.y + 36.0, body.w, 16.0),
        times: Rect::new(body.x, area.y + 46.0, body.w, 12.0),
        lyrics: Rect::new(body.x, area.y, body.w, 58.0),
        prev: button(0.0),
        play: button(1.0),
        next: button(2.0),
        stop: button(3.0),
        shuffle: button(4.0),
        repeat: button(5.0),
        pill: Rect::new(body.right() - 44.0, row.y + 3.0, 44.0, 18.0),
    }
}

struct CardLayout {
    art: Rect,
    title: Rect,
    artist: Rect,
    prev: Rect,
    play: Rect,
    next: Rect,
    bar: Rect,
}

fn card_layout(area: Rect) -> CardLayout {
    let art_size = 56.0_f32.min(area.h);
    let art = Rect::new(area.x, area.y + (area.h - art_size) / 2.0, art_size, art_size);
    let bx = art.right() + 10.0;
    let bw = (area.right() - bx).max(0.0);
    let btn_y = area.y + 42.0;
    let btn = |x: f32| Rect::new(x, btn_y, 22.0, 22.0);
    CardLayout {
        art,
        title: Rect::new(bx, area.y + 3.0, bw, 18.0),
        artist: Rect::new(bx, area.y + 21.0, bw, 15.0),
        prev: btn(bx),
        play: btn(bx + 24.0),
        next: btn(bx + 48.0),
        bar: Rect::new(bx, area.bottom() - 5.0, bw, 2.5),
    }
}

pub struct MediaPage {
    rx: Receiver<Msg>,
    cmd_tx: Sender<Cmd>,
    shared: Arc<Shared>,
    snap: Option<Snapshot>,
    sources: Vec<Source>,
    selection: Option<SessionId>,
    source_picker: bool,
    source_scroll: usize,
    art: Option<Artwork>,
    lyrics: Lyrics,
    show_lyrics: bool,
    plain_scroll: usize,
    hover: Option<Hit>,
    scrub: Option<f32>,
    control_error: Option<Instant>,
    /// Set when playback stops; the activity lingers for `PAUSE_HOLD`.
    paused_since: Option<Instant>,
    epoch: Instant,
}

impl MediaPage {
    pub fn new(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            epoch: Instant::now(),
            last_draw_ms: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        });

        {
            let shared = shared.clone();
            let cmd_tx = cmd_tx.clone();
            worker::spawn("media", move || run_worker(cmd_rx, cmd_tx, tx, shared, waker));
        }
        Self {
            rx,
            cmd_tx,
            shared,
            snap: None,
            sources: Vec::new(),
            selection: None,
            source_picker: false,
            source_scroll: 0,
            art: None,
            lyrics: Lyrics::Loading,
            show_lyrics: false,
            plain_scroll: 0,
            hover: None,
            scrub: None,
            control_error: None,
            paused_since: None,
            epoch: Instant::now(),
        }
    }

    fn apply_session(&mut self, new: Option<Snapshot>) -> bool {
        let old = self.snap.take();
        let mut changed = old.is_some() != new.is_some();
        let old_playing = old.as_ref().is_some_and(|s| s.playback.playing);
        let new_playing = new.as_ref().is_some_and(|s| s.playback.playing);
        if old.as_ref().map(|s| s.key) != new.as_ref().map(|s| s.key) {
            self.scrub = None;
            self.control_error = None;
        }

        if let Some(n) = &new {
            match &old {
                Some(o) => {
                    changed |= o.key != n.key
                        || o.title != n.title
                        || o.artist != n.artist
                        || o.album != n.album
                        || o.playback != n.playback
                        || (o.duration - n.duration).abs() > 0.5
                        || (o.position_now() - n.position).abs() > 1.0;
                    if o.key != n.key {
                        self.art = None;
                        self.lyrics = Lyrics::Loading;
                        self.plain_scroll = 0;
                    }
                }
                None => {
                    self.art = None;
                    self.lyrics = Lyrics::Loading;
                    self.plain_scroll = 0;
                }
            }
        } else {
            self.art = None;
            self.lyrics = Lyrics::Loading;
            self.plain_scroll = 0;
            self.hover = None;
        }

        if new_playing {
            self.paused_since = None;
        } else if old_playing {
            self.paused_since = Some(Instant::now());
        } else if new.is_none() {
            self.paused_since = None;
        }
        self.shared.playing.store(new_playing, Ordering::Relaxed);
        if !new.as_ref().is_some_and(|s| s.playback.seek) {
            self.scrub = None;
        }
        self.snap = new;
        changed
    }

    fn has_track(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| !s.title.is_empty() || !s.artist.is_empty())
    }

    fn hit(&self, p: Point, area: Rect) -> Option<Hit> {
        let l = layout(area);
        if self.source_picker {
            return self.source_rows(area).find(|(_, row)| row.contains(p)).map(|(id, _)| Hit::Source(id));
        }
        if !self.sources.is_empty() && l.source.contains(p) {
            return Some(Hit::SourcePicker);
        }
        self.snap.as_ref()?;
        [
            (Hit::LyricsToggle, l.pill), (Hit::Play, l.play), (Hit::Prev, l.prev),
            (Hit::Next, l.next), (Hit::Stop, l.stop), (Hit::Shuffle, l.shuffle),
            (Hit::Repeat, l.repeat), (Hit::Seek, l.bar_hit), (Hit::Art, l.art),
        ].into_iter().find(|(hit, rect)| rect.contains(p) && self.enabled(*hit)).map(|(hit, _)| hit)
    }

    fn card_hit(&self, p: Point, area: Rect) -> Option<Hit> {
        if !self.has_track() {
            return None;
        }
        let l = card_layout(area);
        [(Hit::Play, l.play), (Hit::Prev, l.prev), (Hit::Next, l.next)].into_iter()
            .find(|(hit, rect)| rect.contains(p) && self.enabled(*hit)).map(|(hit, _)| hit)
    }

    fn enabled(&self, hit: Hit) -> bool {
        let Some(s) = &self.snap else { return false };
        match hit {
            Hit::Play => s.playback.can_toggle(),
            Hit::Prev => s.playback.previous,
            Hit::Next => s.playback.next,
            Hit::Stop => s.playback.stop,
            Hit::Shuffle => s.playback.shuffle.is_some(),
            Hit::Repeat => s.playback.repeat.is_some(),
            Hit::Seek => s.playback.seek && !self.show_lyrics,
            _ => true,
        }
    }

    fn seek_fraction(p: Point, area: Rect) -> f32 {
        let bar = layout(area).bar;
        ((p.x - bar.x) / bar.w.max(1.0)).clamp(0.0, 1.0)
    }

    fn control(&self, transport: Transport) -> bool {
        self.snap.as_ref().is_some_and(|s| self.cmd_tx.send(Cmd::Control(s.session, transport)).is_ok())
    }

    fn mark_visible(&self) {
        if self.shared.touch() && self.shared.playing.load(Ordering::Relaxed) {
            let _ = self.cmd_tx.send(Cmd::Visible);
        }
    }

    const SOURCE_VISIBLE: usize = 4;

    fn source_rows(&self, area: Rect) -> impl Iterator<Item = (Option<SessionId>, Rect)> + '_ {
        let height = area.h / (Self::SOURCE_VISIBLE + 1) as f32;
        std::iter::once(None).chain(self.sources.iter().skip(self.source_scroll).take(Self::SOURCE_VISIBLE).map(|entry| Some(entry.id)))
            .enumerate().map(move |(index, id)| (id, Rect::new(area.x, area.y + index as f32 * height, area.w, height)))
    }

    fn draw_sources(&self, ctx: &mut DrawCtx, area: Rect) {
        for (id, row) in self.source_rows(area) {
            let selected = self.selection == id;
            let hovered = self.hover == Some(Hit::Source(id));
            if selected || hovered {
                ctx.fill_rect(row, 5.0, if hovered { theme::CARD_HOVER } else { theme::CARD });
            }
            let label = if let Some(id) = id {
                let Some(source) = self.sources.iter().find(|source| source.id == id) else { continue };
                let duplicates = self.sources.iter().filter(|other| other.label == source.label);
                if duplicates.clone().count() > 1 {
                    let index = duplicates.filter(|other| other.id < id).count() + 1;
                    format!("{} ({index})", source.label)
                } else {
                    source.label.clone()
                }
            } else {
                "Automatic".into()
            };
            let label_x = if let Some(id) = id {
                let icon = Rect::new(row.x + 8.0, row.center().y - 6.0, 12.0, 12.0);
                Self::draw_source_icon(ctx, self.source(id), icon);
                25.0
            } else {
                8.0
            };
            ctx.text(&label, Rect::new(row.x + label_x, row.y, row.w - label_x - 22.0, row.h),
                TextStyle::new(11.0, Weight::Medium, theme::TEXT));
            if selected {
                ctx.text("✓", row.inset(8.0, 0.0), TextStyle::new(11.0, Weight::Bold, theme::TEXT).align(Align::Right));
            }
        }
    }

    /// Album art (or a placeholder) in `r` with rounded corners.
    fn draw_art(&self, ctx: &mut DrawCtx, r: Rect, radius: f32, background: Color) {
        match &self.art {
            Some((image, _)) => {
                ctx.image_dynamic(image.key, &image.bytes, r, 1.0);
                // Round the corners by painting the notch background over them.
                let w = radius * 0.42 + 0.6;
                ctx.stroke_rect(r.inset(-w, -w), radius + w / 2.0, background, w, false);
            }
            None => {
                ctx.fill_rect(r, radius, theme::CARD);
                ctx.text(GLYPH_MUSIC, r, TextStyle::icon((r.h * 0.42).max(8.0), theme::TEXT_FAINT));
            }
        }
    }

    fn source(&self, id: SessionId) -> Option<&Source> {
        self.sources.iter().find(|source| source.id == id)
    }

    fn draw_source_icon(ctx: &mut DrawCtx, source: Option<&Source>, bounds: Rect) {
        if let Some(icon) = source.and_then(|source| source.icon.as_ref()) {
            ctx.image_dynamic(icon.key, &icon.bytes, bounds, 1.0);
        } else {
            ctx.text(GLYPH_MUSIC, bounds, TextStyle::icon(8.0, theme::TEXT_DIM));
        }
    }

    fn draw_lyrics(&self, ctx: &mut DrawCtx, view: Rect, pos: f32) {
        let state_style = TextStyle::new(12.0, Weight::Medium, theme::TEXT_FAINT).align(Align::Center);
        match &self.lyrics {
            Lyrics::Loading => ctx.text("Loading lyrics…", view, state_style),
            Lyrics::Missing => ctx.text("Lyrics not available", view, state_style),
            Lyrics::Synced(lines) => {
                let count = lines.len() as i32;
                let k = lines.partition_point(|(t, _)| *t <= pos) as i32 - 1;
                let since = if k >= 0 { pos - lines[k as usize].0 } else { f32::MAX };
                let e = ease_out_cubic((since / LYRIC_SCROLL_SECS).clamp(0.0, 1.0));
                let scroll = (k - 1) as f32 + e;
                let cy = view.y + view.h / 2.0;
                let lo = (scroll.floor() as i32 - 2).max(0);
                let hi = (scroll.ceil() as i32 + 2).min(count - 1);
                ctx.push_clip(view);
                for i in lo..=hi {
                    let rel = i as f32 - scroll;
                    let d = rel.abs();
                    let alpha = (1.0 - 0.62 * d.min(1.0)) * (1.0 - (d - 1.0).max(0.0) * 0.5).max(0.0);
                    if alpha <= 0.01 {
                        continue;
                    }
                    let text = &lines[i as usize].1;
                    let text = if text.is_empty() { "\u{266A}" } else { text.as_str() };
                    let style = if d < 0.5 {
                        TextStyle::new(13.0, Weight::Bold, theme::TEXT.with_alpha(alpha))
                    } else {
                        TextStyle::new(12.0, Weight::Medium, theme::TEXT.with_alpha(alpha))
                    };
                    ctx.text(text, Rect::new(view.x, cy + rel * LYRIC_LINE_H - 10.0, view.w, 20.0), style);
                }
                ctx.pop_clip();
            }
            Lyrics::Plain(lines) => {
                ctx.push_clip(view);
                for (n, line) in lines.iter().skip(self.plain_scroll).take(4).enumerate() {
                    let r = Rect::new(view.x, view.y + 10.0 + n as f32 * LYRIC_LINE_H - 10.0, view.w, 20.0);
                    ctx.text(line, r, TextStyle::new(12.0, Weight::Medium, theme::TEXT_DIM));
                }
                ctx.pop_clip();
            }
        }
    }

    fn draw_button(&self, ctx: &mut DrawCtx, r: Rect, hit: Hit, glyph: &str, size: f32) {
        let enabled = self.enabled(hit);
        if enabled && self.hover == Some(hit) {
            ctx.fill_rect(r, 12.0, theme::CARD_HOVER);
        }
        let active = self.snap.as_ref().is_some_and(|s| match hit {
            Hit::Shuffle => s.playback.shuffle == Some(true),
            Hit::Repeat => s.playback.repeat.is_some_and(|mode| mode != windows::Media::MediaPlaybackAutoRepeatMode::None),
            _ => false,
        });
        let color = if !enabled { theme::TEXT_FAINT } else if active { theme::BLUE } else { theme::TEXT };
        ctx.text(glyph, r, TextStyle::icon(size, color));
    }
}

impl Drop for MediaPage {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Relaxed);
        let _ = self.cmd_tx.send(Cmd::Stop);
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

fn fmt_time(secs: f32) -> String {
    let t = secs.max(0.0) as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

/// "Spotify.exe" / "Pkg_x!App" -> readable app name.
fn source_label(id: &str) -> String {
    if let Some((_, name)) = browser_app(id) {
        return name.into();
    }
    let filename = id.rsplit(['\\', '/']).next().unwrap_or(id);
    let name = filename.split('!').next().unwrap_or(filename);
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("microsoft.zunemusic_") || lower == "wmplayer.exe" { return "Windows Media Player".into(); }
    if lower.starts_with("spotify") { return "Spotify".into(); }
    if let Some((_, name)) = browser_app(name) { return name.into(); }
    if lower == "vlc.exe" { return "VLC media player".into(); }
    let name = name.strip_suffix(".exe").unwrap_or(name);
    if name.is_empty() { "Media app".into() } else { name.into() }
}

impl Page for MediaPage {
    fn title(&self) -> String {
        "Media".to_string()
    }

    fn settings_changed(&mut self) {
        let _ = self.cmd_tx.send(Cmd::Preferences);
    }

    fn now_playing(&self) -> Option<String> {
        let snapshot = self.snap.as_ref()?;
        let source = self.source(snapshot.session).map_or_else(|| source_label(&snapshot.source), |app| app.label.clone());
        let track = if snapshot.title.is_empty() { &source } else { &snapshot.title };
        Some(match (snapshot.artist.is_empty(), snapshot.playback.playing) {
            (true, true) => track.clone(),
            (true, false) => format!("{track} · paused"),
            (false, true) => format!("{track} · {}", snapshot.artist),
            (false, false) => format!("{track} · {} · paused", snapshot.artist),
        })
    }

    fn poll(&mut self) -> bool {
        let mut redraw = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Sources { entries, selection } => {
                    self.sources = entries;
                    self.selection = selection;
                    self.source_picker &= !self.sources.is_empty();
                    self.source_scroll = self.source_scroll.min(self.sources.len().saturating_sub(Self::SOURCE_VISIBLE));
                    redraw = true;
                }
                Msg::Session(s) => redraw |= self.apply_session(s),
                Msg::Art { key, art } => {
                    if self.snap.as_ref().is_some_and(|s| s.key == key) {
                        self.art = Some(art);
                        redraw = true;
                    }
                }
                Msg::Lyrics { key, lyrics } => {
                    if self.snap.as_ref().is_some_and(|s| s.key == key) {
                        self.lyrics = lyrics;
                        self.plain_scroll = 0;
                        redraw = true;
                    }
                }
                Msg::ControlRejected(session) => {
                    if self.snap.as_ref().is_some_and(|s| s.session == session) {
                        self.control_error = Some(Instant::now());
                        redraw = true;
                    }
                }
            }
        }
        redraw || self.shared.wants_fast_redraw()
    }

    fn tick(&mut self) -> bool {
        if self.control_error.is_some_and(|when| when.elapsed() >= Duration::from_secs(3)) {
            self.control_error = None;
            return true;
        }
        self.snap.as_ref().is_some_and(|s| s.playback.playing)
    }

    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect) {
        self.mark_visible();
        if self.source_picker {
            self.draw_sources(ctx, area);
            return;
        }
        let l = layout(area);
        if !self.sources.is_empty() {
            let bg = if self.hover == Some(Hit::SourcePicker) { theme::CARD_HOVER } else { theme::CARD };
            ctx.fill_rect(l.source, 8.0, bg);
            let label = if self.selection.is_none() { "Auto ▾" } else { "Source ▾" };
            ctx.text(label, l.source, TextStyle::new(10.0, Weight::Semibold, theme::TEXT).align(Align::Center));
        }
        let s = match &self.snap {
            Some(s) => s,
            _ => {
                ctx.text(GLYPH_MUSIC, Rect::new(area.x, area.y + 14.0, area.w, 30.0), TextStyle::icon(24.0, theme::TEXT_FAINT));
                ctx.text(
                    "Nothing playing",
                    Rect::new(area.x, area.y + 46.0, area.w, 22.0),
                    TextStyle::new(13.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center),
                );
                return;
            }
        };
        let pos = self.scrub.map_or_else(|| s.position_now(), |fraction| s.duration * fraction);

        // Art; hover hint for the lyrics toggle.
        self.draw_art(ctx, l.art, 12.0, theme::BG);
        if self.hover == Some(Hit::Art) {
            ctx.stroke_rect(l.art, 12.0, theme::BORDER, 1.0, false);
        }

        if self.show_lyrics {
            self.draw_lyrics(ctx, l.lyrics, pos);
            ctx.text("LRCLIB", Rect::new(l.pill.x - 39.0, l.pill.y, 34.0, l.pill.h), TextStyle::new(9.0, Weight::Medium, theme::TEXT_FAINT).align(Align::Center));
        } else {
            ctx.text(
                if s.title.is_empty() { "Unknown title" } else { &s.title },
                l.title,
                TextStyle::new(14.0, Weight::Bold, theme::TEXT),
            );
            let source = self.source(s.session);
            let fallback = source_label(&s.source);
            Self::draw_source_icon(ctx, source, Rect::new(l.app.x, l.app.y + 2.0, 14.0, 14.0));
            ctx.text(source.map_or(fallback.as_str(), |source| &source.label),
                Rect::new(l.app.x + 18.0, l.app.y, l.app.w - 18.0, l.app.h),
                TextStyle::new(10.0, Weight::Semibold, theme::TEXT_DIM));
            let mut artist = if s.artist.is_empty() { source_label(&s.source) } else { s.artist.clone() };
            if !s.album.is_empty() && s.album != s.title {
                if artist.is_empty() {
                    artist = s.album.clone();
                } else {
                    artist = format!("{artist} · {}", s.album);
                }
            }
            let subtitle = if self.control_error.is_some() { "Playback command unavailable" } else { &artist };
            ctx.text(subtitle, l.artist, TextStyle::new(12.0, Weight::Regular, theme::TEXT_DIM));

            ctx.fill_rect(l.bar, 1.5, theme::CARD_HOVER);
            if s.duration > 0.0 {
                let frac = (pos / s.duration).clamp(0.0, 1.0);
                if frac > 0.0 {
                    ctx.fill_rect(Rect::new(l.bar.x, l.bar.y, (l.bar.w * frac).max(3.0), l.bar.h), 1.5, theme::TEXT);
                }
                let time_style = TextStyle::new(10.0, Weight::Medium, theme::TEXT_FAINT);
                ctx.text(&fmt_time(pos), l.times, time_style);
                ctx.text(&fmt_time(s.duration), l.times, time_style.align(Align::Right));
                if s.playback.seek {
                    let knob = Point { x: l.bar.x + l.bar.w * frac, y: l.bar.center().y };
                    ctx.fill_circle(knob, 3.5, if self.hover == Some(Hit::Seek) || self.scrub.is_some() { theme::BLUE } else { theme::TEXT });
                }
            } else {
                ctx.text(&fmt_time(pos), l.times, TextStyle::new(10.0, Weight::Medium, theme::TEXT_FAINT));
            }
        }

        // Transport controls and the lyrics pill.
        self.draw_button(ctx, l.prev, Hit::Prev, GLYPH_PREV, 12.0);
        self.draw_button(ctx, l.play, Hit::Play, if s.playback.playing { GLYPH_PAUSE } else { GLYPH_PLAY }, 16.0);
        self.draw_button(ctx, l.next, Hit::Next, GLYPH_NEXT, 12.0);
        self.draw_button(ctx, l.stop, Hit::Stop, GLYPH_STOP, 12.0);
        self.draw_button(ctx, l.shuffle, Hit::Shuffle, GLYPH_SHUFFLE, 12.0);
        let repeat = if s.playback.repeat == Some(windows::Media::MediaPlaybackAutoRepeatMode::Track) { GLYPH_REPEAT_ONE } else { GLYPH_REPEAT };
        self.draw_button(ctx, l.repeat, Hit::Repeat, repeat, 12.0);

        let pill_bg = if self.show_lyrics {
            theme::TEXT
        } else if self.hover == Some(Hit::LyricsToggle) {
            theme::CARD_HOVER
        } else {
            theme::CARD
        };
        let pill_fg = if self.show_lyrics { theme::BG } else { theme::TEXT_DIM };
        ctx.fill_rect(l.pill, 9.0, pill_bg);
        ctx.text("Lyrics", l.pill, TextStyle::new(10.0, Weight::Semibold, pill_fg).align(Align::Center));
    }

    fn on_mouse(&mut self, ev: Mouse, area: Rect, _host: &mut Host) -> bool {
        match ev {
            Mouse::Move(p) => {
                if self.scrub.is_some() {
                    self.scrub = Some(Self::seek_fraction(p, area));
                    return true;
                }
                let hit = self.hit(p, area);
                let changed = hit != self.hover;
                self.hover = hit;
                changed
            }
            Mouse::Leave => self.hover.take().is_some() | self.scrub.take().is_some(),
            Mouse::Down(p) => match self.hit(p, area) {
                Some(Hit::SourcePicker) => {
                    self.source_picker = true;
                    self.hover = None;
                    let index = self.sources.iter().position(|source| Some(source.id) == self.selection).unwrap_or(0);
                    self.source_scroll = index.min(self.sources.len().saturating_sub(Self::SOURCE_VISIBLE));
                    true
                }
                Some(Hit::Source(id)) => {
                    let _ = self.cmd_tx.send(Cmd::Select(id));
                    self.source_picker = false;
                    self.hover = None;
                    true
                }
                Some(Hit::Art) | Some(Hit::LyricsToggle) => {
                    self.show_lyrics = !self.show_lyrics;
                    true
                }
                Some(Hit::Play) => self.control(Transport::Toggle),
                Some(Hit::Prev) => self.control(Transport::Prev),
                Some(Hit::Next) => self.control(Transport::Next),
                Some(Hit::Stop) => self.control(Transport::Stop),
                Some(Hit::Shuffle) => self.control(Transport::Shuffle),
                Some(Hit::Repeat) => self.control(Transport::Repeat),
                Some(Hit::Seek) => {
                    self.scrub = Some(Self::seek_fraction(p, area));
                    true
                }
                None => std::mem::take(&mut self.source_picker),
            },
            Mouse::Wheel(p, delta) => {
                if self.source_picker && area.contains(p) {
                    let before = self.source_scroll;
                    let max = self.sources.len().saturating_sub(Self::SOURCE_VISIBLE);
                    self.source_scroll = (before as i32 - delta.signum() as i32).clamp(0, max as i32) as usize;
                    self.hover = self.hit(p, area);
                    return self.source_scroll != before;
                }
                if !self.show_lyrics || !area.contains(p) {
                    return false;
                }
                if let Lyrics::Plain(lines) = &self.lyrics {
                    let max = lines.len().saturating_sub(3);
                    let before = self.plain_scroll;
                    let next = self.plain_scroll as i32 - delta.signum() as i32;
                    self.plain_scroll = next.clamp(0, max as i32) as usize;
                    return self.plain_scroll != before;
                }
                false
            }
            Mouse::Up(p) => {
                if self.scrub.take().is_some() {
                    self.control(Transport::Seek(Self::seek_fraction(p, area)));
                    return true;
                }
                false
            }
            Mouse::DoubleClick(_) => false,
        }
    }

    fn activity(&self) -> Option<Activity> {
        let s = self.snap.as_ref()?;
        if s.title.is_empty() && s.artist.is_empty() {
            return None;
        }
        let active = s.playback.playing || self.paused_since.is_some_and(|t| t.elapsed() < PAUSE_HOLD);
        active.then_some(Activity { priority: 30, width: ACTIVITY_W })
    }

    fn tint(&self) -> Option<Color> {
        self.activity()?;
        self.art.as_ref().and_then(|(_, tint)| *tint)
    }

    fn draw_activity(&mut self, ctx: &mut DrawCtx, notch: Rect) {
        let Some(s) = &self.snap else { return };
        let cy = notch.center().y;

        let art = Rect::new(notch.x + 11.0, cy - 10.0, 20.0, 20.0);
        self.draw_art(ctx, art, 5.0, self.tint().unwrap_or(theme::BG));
        let source = self.source(s.session);
        let badge = Rect::new(art.right() - 7.0, art.bottom() - 8.0, 11.0, 11.0);
        ctx.fill_rect(badge, 3.0, theme::BG);
        Self::draw_source_icon(ctx, source, badge.inset(1.0, 1.0));

        // Four audio bars, flat while paused.
        const BARS: usize = 4;
        const BAR_W: f32 = 2.5;
        const BAR_GAP: f32 = 2.0;
        const MAX_H: f32 = 14.0;
        const MIN_H: f32 = 2.5;
        let bars_w = BARS as f32 * BAR_W + (BARS as f32 - 1.0) * BAR_GAP;
        let bars_x = notch.right() - 14.0 - bars_w;
        let t = self.epoch.elapsed().as_secs_f32();
        const SPEED: [f32; BARS] = [5.3, 6.7, 4.4, 7.5];
        const PHASE: [f32; BARS] = [0.0, 1.7, 3.1, 4.6];
        for i in 0..BARS {
            let h = if s.playback.playing {
                let a = t * SPEED[i] + PHASE[i];
                let v = 0.5 + 0.5 * (0.65 * a.sin() + 0.35 * (a * 1.9 + PHASE[i] * 2.0).sin());
                MIN_H + (MAX_H - MIN_H) * v
            } else {
                MIN_H
            };
            let x = bars_x + i as f32 * (BAR_W + BAR_GAP);
            ctx.fill_rect(Rect::new(x, cy - h / 2.0, BAR_W, h), BAR_W / 2.0, theme::TEXT);
        }

        let title_x = art.right() + 8.0;
        let title_w = bars_x - 8.0 - title_x;
        if title_w > 24.0 {
            let fallback = source_label(&s.source);
            let artist = if s.artist.is_empty() { source.map_or(fallback.as_str(), |source| &source.label) } else { &s.artist };
            ctx.text(
                if s.title.is_empty() { "Unknown title" } else { &s.title },
                Rect::new(title_x, cy - 12.0, title_w, 12.0),
                TextStyle::new(11.0, Weight::Medium, theme::TEXT_DIM),
            );
            ctx.text(artist, Rect::new(title_x, cy, title_w, 11.0), TextStyle::new(9.0, Weight::Regular, theme::TEXT_FAINT));
        }
    }

    fn activity_animating(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| s.playback.playing)
    }

    fn card_accent(&self) -> Option<Color> {
        Some(self.tint().unwrap_or(CARD_ACCENT))
    }

    fn draw_card(&mut self, ctx: &mut DrawCtx, area: Rect) {
        self.mark_visible();
        let s = match &self.snap {
            Some(s) if self.has_track() => s,
            _ => {
                ctx.text(
                    GLYPH_MUSIC,
                    Rect::new(area.x, area.y + 12.0, area.w, 28.0),
                    TextStyle::icon(22.0, theme::TEXT_FAINT),
                );
                ctx.text(
                    "Nothing playing",
                    Rect::new(area.x, area.y + 42.0, area.w, 20.0),
                    TextStyle::new(12.5, Weight::Medium, theme::TEXT_DIM).align(Align::Center),
                );
                return;
            }
        };
        let l = card_layout(area);
        let pos = s.position_now();

        let accent = self.tint().unwrap_or(CARD_ACCENT);
        let corner = Color::rgba(accent.r * 0.42, accent.g * 0.42, accent.b * 0.42, 1.0);
        self.draw_art(ctx, l.art, 10.0, corner);

        ctx.text(
            if s.title.is_empty() { "Unknown title" } else { &s.title },
            l.title,
            TextStyle::new(13.0, Weight::Bold, theme::TEXT),
        );
        let artist = if s.artist.is_empty() { source_label(&s.source) } else { s.artist.clone() };
        ctx.text(&artist, l.artist, TextStyle::new(11.5, Weight::Regular, theme::TEXT_DIM));

        self.draw_button(ctx, l.prev, Hit::Prev, GLYPH_PREV, 11.0);
        self.draw_button(ctx, l.play, Hit::Play, if s.playback.playing { GLYPH_PAUSE } else { GLYPH_PLAY }, 14.0);
        self.draw_button(ctx, l.next, Hit::Next, GLYPH_NEXT, 11.0);

        if s.duration > 0.0 {
            ctx.fill_rect(l.bar, 1.25, theme::TEXT.with_alpha(0.22));
            let frac = (pos / s.duration).clamp(0.0, 1.0);
            if frac > 0.0 {
                ctx.fill_rect(Rect::new(l.bar.x, l.bar.y, (l.bar.w * frac).max(2.5), l.bar.h), 1.25, theme::TEXT);
            }
        }
    }

    fn on_card_mouse(&mut self, ev: Mouse, area: Rect) -> Option<bool> {
        match ev {
            Mouse::Move(p) => {
                let hit = self.card_hit(p, area);
                let changed = hit != self.hover;
                self.hover = hit;
                if changed {
                    Some(true)
                } else if hit.is_some() {
                    Some(false)
                } else {
                    None
                }
            }
            Mouse::Leave => self.hover.take().is_some().then_some(true),
            Mouse::Down(p) => match self.card_hit(p, area) {
                Some(Hit::Play) => Some(self.control(Transport::Toggle)),
                Some(Hit::Prev) => Some(self.control(Transport::Prev)),
                Some(Hit::Next) => Some(self.control(Transport::Next)),
                _ => None,
            },
            Mouse::Up(_) | Mouse::Wheel(_, _) | Mouse::DoubleClick(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_tint_decodes_bmp_after_invalid_input() {
        assert!(images::artwork(&[]).is_err());
        let mut bmp = vec![0u8; 70];
        bmp[..2].copy_from_slice(b"BM");
        bmp[2..6].copy_from_slice(&70u32.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&2i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&2i32.to_le_bytes());
        bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        bmp[34..38].copy_from_slice(&16u32.to_le_bytes());
        for offset in [54, 57, 62, 65] {
            bmp[offset + 2] = 255;
        }
        let (image, tint) = images::artwork(&bmp).unwrap();
        assert_eq!(&image.bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(tint, Some(Color::rgba(1.0, 0.0, 0.0, 1.0)));
    }

    #[test]
    fn tint_follows_activity_lifetime() {
        let (_, rx) = mpsc::channel();
        let (cmd_tx, _) = mpsc::channel();
        let now = Instant::now();
        let tint = Color::rgba(0.5, 0.2, 0.2, 1.0);
        let mut playback = Playback::default();
        playback.playing = true;
        let mut page = MediaPage {
            rx,
            cmd_tx,
            shared: Arc::new(Shared {
                epoch: now,
                last_draw_ms: AtomicU64::new(0),
                playing: AtomicBool::new(true),
                closed: AtomicBool::new(false),
            }),
            snap: Some(Snapshot {
                session: 1,
                key: 1,
                title: "Track".to_string(),
                artist: String::new(),
                album: String::new(),
                source: String::new(),
                playback,
                position: 0.0,
                duration: 60.0,
                sampled: now,
            }),
            sources: Vec::new(),
            selection: None,
            source_picker: false,
            source_scroll: 0,
            art: Some((images::Image { key: 1, bytes: Arc::from([]) }, Some(tint))),
            lyrics: Lyrics::Missing,
            show_lyrics: false,
            plain_scroll: 0,
            hover: None,
            scrub: None,
            control_error: None,
            paused_since: None,
            epoch: now,
        };
        assert_eq!(page.tint(), Some(tint));
        page.snap.as_mut().unwrap().playback.playing = false;
        page.paused_since = Some(now);
        assert_eq!(page.tint(), Some(tint));
        page.paused_since = Some(now - PAUSE_HOLD);
        assert!(page.activity().is_none());
        assert_eq!(page.tint(), None);
        page.paused_since = None;
        assert_eq!(page.tint(), None);
        page.snap.as_mut().unwrap().playback.playing = true;
        assert_eq!(page.tint(), Some(tint));
        page.snap.as_mut().unwrap().title.clear();
        assert_eq!(page.tint(), None);
        page.snap = None;
        assert_eq!(page.tint(), None);
    }

    #[test]
    fn pill_shade_clamps_lightness_and_saturation() {
        for c in [
            Color::rgba(1.0, 1.0, 0.9, 1.0),
            Color::rgba(0.01, 0.02, 0.03, 1.0),
            Color::rgba(0.5, 0.5, 0.5, 1.0),
            Color::rgba(1.0, 0.0, 0.0, 1.0),
            Color::rgba(0.0, 0.0, 0.0, 1.0),
            Color::rgba(1.0, 1.0, 1.0, 1.0),
            Color::rgba(1.0 + f32::EPSILON, 1.0, 1.0 - f32::EPSILON, 1.0),
        ] {
            let shade = pill_shade(c);
            let max = shade.r.max(shade.g).max(shade.b);
            let min = shade.r.min(shade.g).min(shade.b);
            let l = (max + min) / 2.0;
            let s = (max - min) / (1.0 - (2.0 * l - 1.0).abs());
            assert!((0.28 - 1e-6..=0.42 + 1e-6).contains(&l));
            assert!(s <= 0.75 + 1e-6);
            assert!([shade.r, shade.g, shade.b].iter().all(|v| (0.0..=1.0).contains(v)));
            assert_eq!(shade.a, 1.0);
        }
        let red = pill_shade(Color::rgba(1.0, 0.0, 0.0, 1.0));
        assert!(red.r > red.g && red.g == red.b);
    }

    #[test]
    fn dominant_color_prefers_red_over_dark_gray() {
        let mut pixels = [24, 24, 24, 255].repeat(60);
        pixels.extend([0, 0, 255, 255].repeat(40));
        assert_eq!(dominant_color(&pixels), Some(Color::rgba(1.0, 0.0, 0.0, 1.0)));
    }

    #[test]
    fn dominant_color_falls_back_to_average_and_ignores_transparency() {
        let pixels = [40, 40, 40, 255, 80, 80, 80, 255, 0, 0, 0, 0];
        let gray = dominant_color(&pixels).unwrap();
        assert!((gray.r - 60.0 / 255.0).abs() < 1e-6);
        assert_eq!(gray.r, gray.g);
        assert_eq!(gray.g, gray.b);
        assert_eq!(dominant_color(&[]), None);
        assert_eq!(dominant_color(&[0, 0, 0, 0]), None);
        assert_eq!(dominant_color(&[0, 0, 128, 128]), Some(Color::rgba(1.0, 0.0, 0.0, 1.0)));
    }

    #[test]
    fn dominant_color_channels_stay_in_range() {
        for colorful in [false, true] {
            let mut pixels = Vec::new();
            for alpha in 1..=255u8 {
                for _ in 0..8 {
                    pixels.extend_from_slice(&[if colorful { alpha / 2 } else { alpha }, if colorful { 0 } else { alpha }, alpha, alpha]);
                }
            }
            let color = dominant_color(&pixels).unwrap();
            assert!([color.r, color.g, color.b].iter().all(|v| (0.0..=1.0).contains(v)));
        }
    }
}
