//! Steam downloads sampled off the UI thread.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime};

use windows::core::w;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};

use crate::gfx::{Align, DrawCtx, Rect, TextStyle, Weight};
use crate::pages::{Activity, Host, Mouse, Page};
use crate::theme;
use crate::worker::{self, Waker};

#[derive(Debug, PartialEq)]
enum Vdf {
    Text(String),
    Object(Vec<(String, Vdf)>),
}

impl Vdf {
    fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v),
            Self::Text(_) => None,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s),
            Self::Object(_) => None,
        }
    }
}

fn parse_vdf(input: &str) -> Option<Vdf> {
    fn whitespace(s: &mut &str) {
        loop {
            *s = s.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            if s.starts_with("//") {
                *s = s.find('\n').map(|i| &s[i + 1..]).unwrap_or("");
            } else {
                break;
            }
        }
    }
    fn quoted(s: &mut &str) -> Option<String> {
        whitespace(s);
        *s = s.strip_prefix('"')?;
        let mut out = String::new();
        while let Some(c) = s.chars().next() {
            *s = &s[c.len_utf8()..];
            match c {
                '"' => return Some(out),
                '\\' => {
                    let next = s.chars().next()?;
                    if next == '\\' || next == '"' {
                        out.push(next);
                        *s = &s[next.len_utf8()..];
                    } else {
                        out.push(c);
                    }
                }
                _ => out.push(c),
            }
        }
        None
    }
    fn object(s: &mut &str, depth: usize) -> Option<Vdf> {
        if depth > 32 {
            return None;
        }
        let mut entries = Vec::new();
        loop {
            whitespace(s);
            if s.is_empty() {
                return (depth == 0).then_some(Vdf::Object(entries));
            }
            if let Some(rest) = s.strip_prefix('}') {
                *s = rest;
                return (depth > 0).then_some(Vdf::Object(entries));
            }
            let key = quoted(s)?;
            whitespace(s);
            let value = if let Some(rest) = s.strip_prefix('{') {
                *s = rest;
                object(s, depth + 1)?
            } else {
                Vdf::Text(quoted(s)?)
            };
            entries.push((key, value));
        }
    }
    object(&mut input.trim(), 0)
}

fn library_paths(root: &Path, text: &str) -> Vec<PathBuf> {
    fn collect(value: &Vdf, paths: &mut Vec<PathBuf>) {
        if let Vdf::Object(entries) = value {
            for (key, value) in entries {
                if key.eq_ignore_ascii_case("path") {
                    if let Some(path) = value.text() {
                        let path = PathBuf::from(path);
                        if !paths.contains(&path) {
                            paths.push(path);
                        }
                    }
                }
                collect(value, paths);
            }
        }
    }
    let mut paths = vec![root.to_path_buf()];
    if let Some(value) = parse_vdf(text) {
        collect(&value, &mut paths);
    }
    paths
}

#[derive(Clone, Debug, PartialEq)]
struct Download {
    name: String,
    state_flags: u64,
    total: u64,
    downloaded: u64,
    paused: bool,
    speed: Option<f64>,
}

fn manifest(text: &str) -> Option<Download> {
    let value = parse_vdf(text)?;
    let app = value.get("AppState")?;
    let number = |key| app.get(key).and_then(Vdf::text).and_then(|s| s.parse().ok()).unwrap_or(0);
    Some(Download {
        name: app.get("name")?.text()?.to_string(),
        state_flags: number("StateFlags"),
        total: number("BytesToDownload"),
        downloaded: number("BytesDownloaded"),
        paused: false,
        speed: None,
    })
}

fn status(download: &Download, age: Duration) -> Option<bool> {
    let paused = download.state_flags & 32 != 0;
    if download.total == 0 || download.downloaded >= download.total || (!paused && age >= Duration::from_secs(600)) {
        None
    } else {
        Some(paused || age > Duration::from_secs(90))
    }
}

fn speed(previous: u64, current: u64, elapsed: Duration) -> Option<f64> {
    (current >= previous && !elapsed.is_zero()).then(|| (current - previous) as f64 / elapsed.as_secs_f64())
}

fn eta(remaining: u64, speed: Option<f64>) -> Option<u64> {
    speed.filter(|s| s.is_finite() && *s > 0.0).map(|s| (remaining as f64 / s).ceil() as u64)
}

fn format_size(bytes: f64) -> String {
    if bytes >= 1_000_000_000.0 {
        format!("{:.1} GB", bytes / 1_000_000_000.0)
    } else if bytes >= 1_000_000.0 {
        format!("{:.0} MB", bytes / 1_000_000.0)
    } else if bytes >= 1_000.0 {
        format!("{:.0} KB", bytes / 1_000.0)
    } else {
        format!("{:.0} B", bytes)
    }
}

fn format_eta(seconds: u64) -> String {
    if seconds >= 3600 {
        format!("{} h left", seconds.div_ceil(3600))
    } else if seconds >= 60 {
        format!("{} min left", seconds.div_ceil(60))
    } else {
        format!("{} sec left", seconds)
    }
}

fn steam_path() -> Option<PathBuf> {
    let mut data = [0u16; 32768];
    let mut bytes = (data.len() * 2) as u32;
    let result = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w!("Software\\Valve\\Steam"), w!("SteamPath"),
            RRF_RT_REG_SZ, None, Some(data.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if result.is_err() {
        return None;
    }
    let len = data.iter().position(|c| *c == 0)?;
    (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&data[..len])))
}

struct Cached {
    modified: SystemTime,
    download: Download,
    sampled: Instant,
    previous: u64,
}

impl Cached {
    fn update(&mut self, modified: SystemTime, mut download: Download, sampled: Instant) {
        if self.modified == modified && self.previous == download.downloaded {
            return;
        }
        if self.download.total == download.total {
            download.speed = speed(self.previous, download.downloaded, sampled.duration_since(self.sampled));
        }
        self.previous = download.downloaded;
        self.sampled = sampled;
        self.modified = modified;
        self.download = download;
    }
}

fn scan(paths: &[PathBuf], cache: &mut HashMap<PathBuf, Cached>) -> Vec<Download> {
    let now = SystemTime::now();
    let sampled = Instant::now();
    let mut seen = HashSet::new();
    let mut downloads = Vec::new();
    for library in paths {
        let Ok(entries) = fs::read_dir(library.join("steamapps")) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("appmanifest_") || !name.ends_with(".acf") || !seen.insert(path.clone()) {
                continue;
            }
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
            if cache.get(&path).map(|c| c.modified) != Some(modified) {
                let Some(download) = fs::read_to_string(&path).ok().and_then(|s| manifest(&s)) else {
                    cache.remove(&path);
                    continue;
                };
                if let Some(cached) = cache.get_mut(&path) {
                    cached.update(modified, download, sampled);
                } else {
                    let previous = download.downloaded;
                    cache.insert(path.clone(), Cached { modified, download, sampled, previous });
                }
            }
            if let Some(cached) = cache.get_mut(&path) {
                let mut download = cached.download.clone();
                if let Some(paused) = status(&download, now.duration_since(modified).unwrap_or_default()) {
                    download.paused = paused;
                    if paused {
                        download.speed = None;
                    }
                    downloads.push(download);
                }
            }
        }
    }
    cache.retain(|path, _| seen.contains(path));
    downloads.sort_by(|a, b| a.paused.cmp(&b.paused).then_with(|| a.name.cmp(&b.name)));
    downloads
}

fn send_changed(tx: &Sender<Vec<Download>>, last: &mut Vec<Download>, downloads: Vec<Download>) -> Result<bool, mpsc::SendError<Vec<Download>>> {
    if *last == downloads {
        return Ok(false);
    }
    tx.send(downloads.clone())?;
    *last = downloads;
    Ok(true)
}

pub struct GamesPage {
    rx: Receiver<Vec<Download>>,
    downloads: Vec<Download>,
    scroll: f32,
    _stop: Sender<()>,
}

impl GamesPage {
    pub fn new(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let (stop, stopped) = mpsc::channel::<()>();
        worker::spawn("steam-downloads", move || {
            let mut cache = HashMap::new();
            let mut library_cache = None;
            let mut paths = Vec::new();
            let mut last_sent = Vec::new();
            loop {
                let root = steam_path();
                if let Some(root) = &root {
                    let file = root.join("steamapps/libraryfolders.vdf");
                    let stamp = fs::metadata(&file).and_then(|m| m.modified()).ok();
                    let key = (root.clone(), stamp);
                    if library_cache.as_ref() != Some(&key) {
                        paths = library_paths(root, &fs::read_to_string(file).unwrap_or_default());
                        library_cache = Some(key);
                    }
                } else {
                    paths.clear();
                    library_cache = None;
                }
                let downloads = scan(&paths, &mut cache);
                let interval = if root.is_none() { 300 } else if downloads.iter().any(|d| !d.paused) { 3 } else { 30 };
                match send_changed(&tx, &mut last_sent, downloads) {
                    Ok(true) => waker.wake(),
                    Ok(false) => {},
                    Err(_) => break,
                }
                if stopped.recv_timeout(Duration::from_secs(interval)) != Err(mpsc::RecvTimeoutError::Timeout) {
                    break;
                }
            }
        });
        Self { rx, downloads: Vec::new(), scroll: 0.0, _stop: stop }
    }
}

impl Page for GamesPage {
    fn title(&self) -> String {
        "Games".to_string()
    }

    fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(downloads) = self.rx.try_recv() {
            changed |= self.downloads != downloads;
            self.downloads = downloads;
        }
        changed
    }

    fn activity(&self) -> Option<Activity> {
        (!self.downloads.is_empty()).then_some(Activity { priority: 25, width: 210.0 })
    }

    fn draw_activity(&mut self, ctx: &mut DrawCtx, band: Rect) {
        let Some(download) = self.downloads.first() else { return };
        let x = band.x + 8.0;
        let y = band.y + (band.h - 24.0) / 2.0;
        ctx.text("\u{E896}", Rect::new(x, y, 20.0, 20.0), TextStyle::icon(15.0, theme::ACCENT));
        let width = (band.w - 44.0).max(0.0);
        if width >= 40.0 {
            let percent = format!("{:.0}%", download.downloaded as f64 / download.total as f64 * 100.0);
            if width >= 90.0 {
                ctx.text(&download.name, Rect::new(x + 26.0, y, width - 40.0, 20.0), TextStyle::new(11.0, Weight::Medium, theme::TEXT));
            }
            ctx.text(&percent, Rect::new(x + 26.0 + width - 40.0, y, 40.0, 20.0), TextStyle::new(11.0, Weight::Medium, theme::TEXT).align(Align::Right));
        }
        progress(ctx, Rect::new(x, y + 22.0, (band.w - 16.0).max(0.0), 3.0), download);
    }

    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect) {
        if self.downloads.is_empty() {
            ctx.text("No downloads", area, TextStyle::new(13.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center));
            return;
        }
        self.scroll = self.scroll.clamp(0.0, (self.downloads.len() as f32 * 58.0 - area.h).max(0.0));
        ctx.push_clip(area);
        for (index, download) in self.downloads.iter().enumerate() {
            let y = area.y + index as f32 * 58.0 - self.scroll;
            if y + 58.0 <= area.y || y >= area.bottom() {
                continue;
            }
            ctx.text(&download.name, Rect::new(area.x, y, (area.w - 70.0).max(0.0), 20.0), TextStyle::new(13.0, Weight::Medium, theme::TEXT));
            let label = if download.paused { "Paused".to_string() } else {
                format!("{:.0}%", download.downloaded as f64 / download.total as f64 * 100.0)
            };
            ctx.text(&label, Rect::new(area.right() - 70.0, y, 70.0, 20.0), TextStyle::new(11.0, Weight::Medium, theme::TEXT_DIM).align(Align::Right));
            progress(ctx, Rect::new(area.x, y + 23.0, area.w, 3.0), download);
            let mut detail = format!("{} / {}", format_size(download.downloaded as f64), format_size(download.total as f64));
            if let Some(speed) = download.speed {
                detail.push_str(&format!(" · {}/s", format_size(speed)));
            }
            if let Some(seconds) = eta(download.total - download.downloaded, download.speed) {
                detail.push_str(&format!(" · {}", format_eta(seconds)));
            }
            ctx.text(&detail, Rect::new(area.x, y + 29.0, area.w, 20.0), TextStyle::new(11.0, Weight::Regular, theme::TEXT_DIM));
        }
        ctx.pop_clip();
    }

    fn on_mouse(&mut self, ev: Mouse, area: Rect, _host: &mut Host) -> bool {
        if let Mouse::Wheel(p, delta) = ev {
            if area.contains(p) {
                let before = self.scroll;
                self.scroll = (self.scroll - delta * 58.0).clamp(0.0, (self.downloads.len() as f32 * 58.0 - area.h).max(0.0));
                return before != self.scroll;
            }
        }
        false
    }
}

fn progress(ctx: &mut DrawCtx, area: Rect, download: &Download) {
    ctx.fill_rect(area, 1.5, theme::CARD);
    let fraction = (download.downloaded as f64 / download.total as f64).clamp(0.0, 1.0) as f32;
    ctx.fill_rect(Rect::new(area.x, area.y, area.w * fraction, area.h), 1.5,
        if download.paused { theme::TEXT_FAINT } else { theme::ACCENT });
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#""AppState" { "name" "Portal 2" "StateFlags" "1026"
        "BytesToDownload" "5400000000" "BytesDownloaded" "1200000000"
        "BytesToStage" "6000000000" "BytesStaged" "1000000000" }"#;

    #[test]
    fn parses_libraries_and_manifest() {
        let paths = library_paths(Path::new("C:/Steam"), r#""libraryfolders" {
            "0" { "path" "C:/Steam" "apps" { "620" "123" } }
            "1" { "path" "D:\\Games" } }"#);
        assert_eq!(paths, vec![PathBuf::from("C:/Steam"), PathBuf::from(r"D:\Games")]);
        let app = manifest(MANIFEST).unwrap();
        assert_eq!(app.name, "Portal 2");
        assert_eq!((app.state_flags, app.total, app.downloaded), (1026, 5_400_000_000, 1_200_000_000));
    }

    #[test]
    fn rejects_malformed_vdf_and_handles_escapes() {
        for text in ["\"a\" {", "\"a\"", "}", "\"a\" \"unterminated", "\"a\" { \"b\" \"c\""] {
            assert!(parse_vdf(text).is_none(), "{text}");
        }
        let parsed = parse_vdf("// comment\n\"a\" \"a\\\"b\"").unwrap();
        assert_eq!(parsed.get("a").and_then(Vdf::text), Some("a\"b"));
    }

    #[test]
    fn active_paused_and_expired() {
        let mut app = manifest(MANIFEST).unwrap();
        assert_eq!(status(&app, Duration::from_secs(90)), Some(false));
        assert_eq!(status(&app, Duration::from_secs(91)), Some(true));
        assert_eq!(status(&app, Duration::from_secs(599)), Some(true));
        assert_eq!(status(&app, Duration::from_secs(600)), None);
        app.state_flags |= 32;
        assert_eq!(status(&app, Duration::ZERO), Some(true));
        assert_eq!(status(&app, Duration::from_secs(3600)), Some(true));
        app.downloaded = app.total;
        assert_eq!(status(&app, Duration::ZERO), None);
        app.total = 0;
        assert_eq!(status(&app, Duration::ZERO), None);
    }

    #[test]
    fn unchanged_samples_preserve_speed_and_elapsed_time() {
        let sampled = Instant::now();
        let modified = SystemTime::UNIX_EPOCH;
        let mut app = manifest(MANIFEST).unwrap();
        let previous = app.downloaded;
        let mut cached = Cached { modified, download: app.clone(), sampled, previous };
        cached.update(modified, app.clone(), sampled + Duration::from_secs(3));
        assert_eq!(cached.sampled, sampled);
        assert_eq!(cached.download.speed, None);
        app.downloaded += 300;
        cached.update(modified + Duration::from_secs(30), app.clone(), sampled + Duration::from_secs(30));
        assert_eq!(cached.download.speed, Some(10.0));
        for seconds in [33, 36, 39] {
            cached.update(cached.modified, app.clone(), sampled + Duration::from_secs(seconds));
            assert_eq!(cached.download.speed, Some(10.0));
            assert_eq!(cached.previous, previous + 300);
            assert_eq!(cached.sampled, sampled + Duration::from_secs(30));
        }
        app.downloaded += 600;
        cached.update(modified + Duration::from_secs(60), app.clone(), sampled + Duration::from_secs(60));
        assert_eq!(cached.download.speed, Some(20.0));
        app.downloaded += 60;
        cached.update(cached.modified, app.clone(), sampled + Duration::from_secs(63));
        assert_eq!(cached.download.speed, Some(20.0));
        app.total += 100;
        cached.update(modified + Duration::from_secs(66), app, sampled + Duration::from_secs(66));
        assert_eq!(cached.download.speed, None);
    }

    #[test]
    fn sends_only_changed_downloads() {
        let (tx, rx) = mpsc::channel();
        let mut last = Vec::new();
        assert!(!send_changed(&tx, &mut last, Vec::new()).unwrap());
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        let downloads = vec![manifest(MANIFEST).unwrap()];
        assert!(send_changed(&tx, &mut last, downloads.clone()).unwrap());
        assert_eq!(rx.try_recv().unwrap(), downloads);
        assert!(!send_changed(&tx, &mut last, downloads).unwrap());
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert!(send_changed(&tx, &mut last, Vec::new()).unwrap());
        assert!(rx.try_recv().unwrap().is_empty());
        assert!(!send_changed(&tx, &mut last, Vec::new()).unwrap());
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    }

    #[test]
    fn speed_eta_and_sizes() {
        assert_eq!(speed(100, 400, Duration::from_secs(3)), Some(100.0));
        assert_eq!(speed(400, 100, Duration::from_secs(3)), None);
        assert_eq!(speed(100, 100, Duration::ZERO), None);
        assert_eq!(eta(420, None), None);
        assert_eq!(eta(420, Some(0.0)), None);
        assert_eq!(eta(420, Some(100.0)), Some(5));
        assert_eq!(format_size(1_200_000_000.0), "1.2 GB");
        assert_eq!(format_size(24_000_000.0), "24 MB");
        assert_eq!(format_size(1200.0), "1 KB");
        assert_eq!(format_size(0.0), "0 B");
        assert_eq!(format_eta(180), "3 min left");
        assert_eq!(format_eta(20), "20 sec left");
        assert_eq!(format_eta(3600), "1 h left");
    }
}
