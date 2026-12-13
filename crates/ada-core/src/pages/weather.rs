//! Current weather and short-term hourly forecast for the IP-detected location.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::gfx::{Align, Color, DrawCtx, Point, Rect, TextStyle, Weight};
use crate::http;
use crate::pages::{Activity, Host, Mouse, Page};
use crate::theme;
use crate::worker::{self, Waker};

const REFRESH_INTERVAL: Duration = Duration::from_secs(15 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(60);
const OFFLINE_AFTER: Duration = Duration::from_secs(60 * 60);
const HOURLY_COUNT: usize = 5;
const CARD_ACCENT: Color = Color::rgba(0.30, 0.62, 1.0, 1.0);

// Color emoji (Segoe UI Emoji); kept for `symbol_info`.
const GLYPH_CLEAR_DAY: &str = "\u{2600}\u{FE0F}";
const GLYPH_CLEAR_NIGHT: &str = "\u{1F319}";
const GLYPH_PARTLY_CLOUDY: &str = "\u{26C5}";
const GLYPH_CLOUDY: &str = "\u{2601}\u{FE0F}";
const GLYPH_FOG: &str = "\u{1F32B}\u{FE0F}";
const GLYPH_DRIZZLE: &str = "\u{1F326}\u{FE0F}";
const GLYPH_RAIN: &str = "\u{1F327}\u{FE0F}";
const GLYPH_SNOW: &str = "\u{2744}\u{FE0F}";
const GLYPH_THUNDERSTORM: &str = "\u{26C8}\u{FE0F}";

// 3D Fluent Emoji weather icons (96x96 PNGs).
const IMG_CLOUD: &[u8] = include_bytes!("../../assets/weather/cloud_96.png");
const IMG_CLOUD_LIGHTNING_RAIN: &[u8] = include_bytes!("../../assets/weather/cloud_with_lightning_and_rain_96.png");
const IMG_CLOUD_RAIN: &[u8] = include_bytes!("../../assets/weather/cloud_with_rain_96.png");
const IMG_CLOUD_SNOW: &[u8] = include_bytes!("../../assets/weather/cloud_with_snow_96.png");
const IMG_CRESCENT_MOON: &[u8] = include_bytes!("../../assets/weather/crescent_moon_96.png");
const IMG_FOG: &[u8] = include_bytes!("../../assets/weather/fog_96.png");
const IMG_SNOWFLAKE: &[u8] = include_bytes!("../../assets/weather/snowflake_96.png");
const IMG_SUN: &[u8] = include_bytes!("../../assets/weather/sun_96.png");
const IMG_SUN_BEHIND_CLOUD: &[u8] = include_bytes!("../../assets/weather/sun_behind_cloud_96.png");
const IMG_SUN_BEHIND_RAIN_CLOUD: &[u8] = include_bytes!("../../assets/weather/sun_behind_rain_cloud_96.png");
const IMG_SUN_BEHIND_SMALL_CLOUD: &[u8] = include_bytes!("../../assets/weather/sun_behind_small_cloud_96.png");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeatherIcon {
    ClearDay,
    ClearNight,
    PartlyCloudy,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Thunderstorm,
    Unknown,
}

fn parse_symbol(code: &str) -> (&str, bool) {
    if let Some(b) = code.strip_suffix("_night") {
        (b, true)
    } else if let Some(b) = code.strip_suffix("_day") {
        (b, false)
    } else if let Some(b) = code.strip_suffix("_polartwilight") {
        (b, true)
    } else {
        (code, false)
    }
}

fn classify_symbol(code: &str) -> (WeatherIcon, &'static str) {
    let (base, is_night) = parse_symbol(code);
    if base.starts_with("clearsky") {
        (if is_night { WeatherIcon::ClearNight } else { WeatherIcon::ClearDay }, "Clear")
    } else if base.starts_with("fair") {
        (if is_night { WeatherIcon::ClearNight } else { WeatherIcon::ClearDay }, "Fair")
    } else if base.starts_with("partlycloudy") {
        (if is_night { WeatherIcon::ClearNight } else { WeatherIcon::PartlyCloudy }, "Partly cloudy")
    } else if base.starts_with("cloudy") {
        (WeatherIcon::Cloudy, "Cloudy")
    } else if base.starts_with("fog") {
        (WeatherIcon::Fog, "Fog")
    } else if base.contains("thunder") {
        (WeatherIcon::Thunderstorm, "Thunderstorm")
    } else if base.contains("drizzle") {
        (WeatherIcon::Drizzle, "Drizzle")
    } else if base.contains("snow") {
        (WeatherIcon::Snow, "Snow")
    } else if base.contains("sleet") {
        (WeatherIcon::Snow, "Sleet")
    } else if base.contains("rain") {
        (WeatherIcon::Rain, "Rain")
    } else {
        (WeatherIcon::Unknown, "")
    }
}

fn symbol_info(code: &str) -> (&'static str, &'static str) {
    let (icon, label) = classify_symbol(code);
    let glyph = match icon {
        WeatherIcon::ClearDay => GLYPH_CLEAR_DAY,
        WeatherIcon::ClearNight => GLYPH_CLEAR_NIGHT,
        WeatherIcon::PartlyCloudy => GLYPH_PARTLY_CLOUDY,
        WeatherIcon::Cloudy | WeatherIcon::Unknown => GLYPH_CLOUDY,
        WeatherIcon::Fog => GLYPH_FOG,
        WeatherIcon::Drizzle => GLYPH_DRIZZLE,
        WeatherIcon::Rain => GLYPH_RAIN,
        WeatherIcon::Snow => GLYPH_SNOW,
        WeatherIcon::Thunderstorm => GLYPH_THUNDERSTORM,
    };
    (glyph, label)
}

fn weather_icon_bytes(code: &str) -> &'static [u8] {
    let (base, is_night) = parse_symbol(code);
    match classify_symbol(code).0 {
        WeatherIcon::ClearDay => {
            if base.starts_with("fair") { IMG_SUN_BEHIND_SMALL_CLOUD } else { IMG_SUN }
        }
        WeatherIcon::ClearNight => IMG_CRESCENT_MOON,
        WeatherIcon::PartlyCloudy => IMG_SUN_BEHIND_CLOUD,
        WeatherIcon::Cloudy | WeatherIcon::Unknown => IMG_CLOUD,
        WeatherIcon::Fog => IMG_FOG,
        WeatherIcon::Drizzle | WeatherIcon::Rain => {
            if !is_night && base.contains("showers") {
                IMG_SUN_BEHIND_RAIN_CLOUD
            } else {
                IMG_CLOUD_RAIN
            }
        }
        WeatherIcon::Snow => {
            if base.contains("heavysnow") { IMG_SNOWFLAKE } else { IMG_CLOUD_SNOW }
        }
        WeatherIcon::Thunderstorm => IMG_CLOUD_LIGHTNING_RAIN,
    }
}

/// Draws the 3D Fluent Emoji weather icon for `code`, centered in `r`, at `size` DIP.
fn draw_weather_icon(ctx: &mut DrawCtx, r: Rect, code: &str, size: f32) {
    if size <= 0.0 {
        return;
    }
    let c = r.center();
    let square = Rect::new(c.x - size * 0.5, c.y - size * 0.5, size, size);
    ctx.image(weather_icon_bytes(code), square, 1.0);
}

#[derive(Clone)]
struct Location {
    city: String,
    latitude: f64,
    longitude: f64,
}

#[derive(Clone)]
struct HourForecast {
    hour: String,
    temp: f32,
    symbol: String,
}

#[derive(Clone, Debug)]
struct Conditions {
    time: i64,
    temp: f32,
    wind: f32,
    precipitation: f32,
    symbol: String,
    thunder: bool,
    thunder_6_hours: bool,
}

impl Conditions {
    fn wet(&self) -> bool {
        self.precipitation >= 0.3
            || ["rain", "snow", "sleet"].iter().any(|s| self.symbol.contains(s))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AlertKind {
    Thunderstorm,
    Precipitation,
    Wind,
    Heat,
    Frost,
}

#[derive(Clone, Debug, PartialEq)]
struct Alert {
    kind: AlertKind,
    text: String,
}

impl Alert {
    fn color(&self) -> Color {
        if self.kind == AlertKind::Thunderstorm { theme::DANGER } else { theme::WARN }
    }
}

fn alert_candidates(current: &Conditions, hourly: &[Conditions]) -> Vec<Alert> {
    let soon: Vec<_> = hourly.iter()
        .filter(|h| h.time > current.time && h.time <= current.time + 6 * 3_600)
        .collect();
    let mut alerts = Vec::new();
    if current.thunder || current.thunder_6_hours || soon.iter().any(|h| h.thunder) {
        alerts.push(Alert { kind: AlertKind::Thunderstorm, text: "Thunderstorm".to_string() });
    }
    if !current.wet() {
        if let Some(h) = soon.iter().filter(|h| h.time <= current.time + 2 * 3_600 && h.wet()).min_by_key(|h| h.time) {
            let minutes = (h.time - current.time + 59) / 60;
            let delay = if minutes % 60 == 0 { format!("{} h", minutes / 60) } else { format!("{minutes} min") };
            let kind = if h.symbol.contains("snow") { "Snow" } else if h.symbol.contains("sleet") { "Sleet" } else { "Rain" };
            alerts.push(Alert { kind: AlertKind::Precipitation, text: format!("{kind} in {delay}") });
        }
    }
    let wind = soon.iter().fold(current.wind, |wind, h| wind.max(h.wind));
    if wind >= 14.0 {
        alerts.push(Alert { kind: AlertKind::Wind, text: format!("Strong wind {} m/s", wind.round() as i32) });
    }
    let heat = soon.iter().fold(current.temp, |temp, h| temp.max(h.temp));
    if heat >= 35.0 {
        alerts.push(Alert { kind: AlertKind::Heat, text: format!("Extreme heat {}°", round_deg(heat)) });
    }
    if current.temp > 0.0 && soon.iter().any(|h| h.temp <= 0.0) {
        alerts.push(Alert { kind: AlertKind::Frost, text: "Frost tonight".to_string() });
    }
    alerts
}

#[cfg(test)]
fn alert(current: &Conditions, hourly: &[Conditions]) -> Option<Alert> {
    alert_candidates(current, hourly).into_iter().next()
}

fn dismiss_rect(area: Rect) -> Rect {
    Rect::new((area.right() - 52.0).max(area.x), area.y, 52.0_f32.min(area.w), 22.0)
}

const SUMMARY_PARTICLES: usize = 7;
const FLASH_PERIOD: f32 = 3.6;
const FLASH_DURATION: f32 = 0.12;

const fn rgb(hex: u32) -> Color {
    Color::rgba(
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
        1.0,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SummaryAnim {
    None,
    Rain,
    Snow,
    Thunderstorm,
}

fn summary_anim(code: &str) -> SummaryAnim {
    let (base, _) = parse_symbol(code);
    if base.contains("thunder") || base.contains("storm") {
        SummaryAnim::Thunderstorm
    } else if base.contains("snow") || base.contains("sleet") {
        SummaryAnim::Snow
    } else if base.contains("drizzle") || base.contains("rain") {
        SummaryAnim::Rain
    } else {
        SummaryAnim::None
    }
}

fn symbol_tint(code: &str) -> Color {
    let (base, is_night) = parse_symbol(code);

    if base.starts_with("clearsky") || base.starts_with("fair") {
        if is_night { rgb(0x26346E) } else { rgb(0xC8742A) }
    } else if base.starts_with("partlycloudy") {
        if is_night { rgb(0x2E4470) } else { rgb(0x3C6E9E) }
    } else if base.starts_with("cloudy") {
        rgb(0x4E5A68)
    } else if base.starts_with("fog") {
        rgb(0x5A626B)
    } else if base.contains("thunder") || base.contains("storm") {
        rgb(0x45387F)
    } else if base.contains("snow") || base.contains("sleet") {
        rgb(0x4F7896)
    } else if base.contains("drizzle") || base.contains("rain") {
        rgb(0x2C5F96)
    } else {
        rgb(0x4E5A68)
    }
}

fn tint_for(symbol: &str, alert: Option<AlertKind>) -> Color {
    match alert {
        Some(AlertKind::Thunderstorm) => rgb(0x8A2E2E),
        Some(_) => rgb(0x8A5A1E),
        None => symbol_tint(symbol),
    }
}

fn particle_phase(t: f32, index: usize, speed: f32) -> f32 {
    let offset = index as f32 * 0.37;
    let rate = speed * (1.0 + (index % 3) as f32 * 0.12);
    (t * rate + offset).rem_euclid(1.0)
}

fn storm_flash(t: f32) -> bool {
    let cycle = t.rem_euclid(FLASH_PERIOD);
    cycle >= 1.0 && cycle < 1.0 + FLASH_DURATION
}

fn draw_summary_anim(ctx: &mut DrawCtx, band: Rect, anim: SummaryAnim, t: f32) {
    if anim == SummaryAnim::None || band.w <= 0.0 || band.h <= 0.0 {
        return;
    }
    let color = Color::rgba(1.0, 1.0, 1.0, 0.35);
    let slot_w = band.w / SUMMARY_PARTICLES as f32;
    ctx.push_clip(band);
    match anim {
        SummaryAnim::Rain | SummaryAnim::Thunderstorm => {
            let drop_h = 6.0;
            for i in 0..SUMMARY_PARTICLES {
                let phase = particle_phase(t, i, 1.3);
                let x = band.x + (i as f32 + 0.5) * slot_w - (phase - 0.5) * 3.0;
                let y = band.y - drop_h + phase * (band.h + drop_h);
                ctx.line(Point { x, y }, Point { x: x - 2.0, y: y + drop_h }, color, 1.2);
            }
            if anim == SummaryAnim::Thunderstorm && storm_flash(t) {
                ctx.fill_rect(band, 0.0, Color::rgba(1.0, 1.0, 1.0, 0.15));
            }
        }
        SummaryAnim::Snow => {
            for i in 0..SUMMARY_PARTICLES {
                let phase = particle_phase(t, i, 0.45);
                let r = 1.2 + (i % 3) as f32 * 0.3;
                let sway = (t * 2.2 + i as f32 * 1.3).sin() * 3.0;
                let x = band.x + (i as f32 + 0.5) * slot_w + sway;
                let y = band.y - r + phase * (band.h + 2.0 * r);
                ctx.fill_circle(Point { x, y }, r, color);
            }
        }
        SummaryAnim::None => {}
    }
    ctx.pop_clip();
}

#[derive(Clone)]
struct Weather {
    city: String,
    temp: f32,
    feels_like: f32,
    symbol: String,
    high: f32,
    low: f32,
    hourly: Vec<HourForecast>,
    fetched_at: Instant,
    conditions: Vec<Conditions>,
}

enum State {
    Locating,
    Failed,
    Ready(Weather),
}

pub struct WeatherPage {
    rx: Receiver<Result<Weather, String>>,
    _stop: Sender<()>,
    state: State,
    offline: bool,
    alert: Option<Alert>,
    dismissed: Vec<AlertKind>,
    epoch: Instant,
}

impl WeatherPage {
    pub fn new(waker: Waker) -> Self {
        let (tx, rx) = mpsc::channel();
        let (stop, stopped) = mpsc::channel();
        worker::spawn("weather", move || {
            static CACHE: OnceLock<Mutex<Option<(Location, Weather)>>> = OnceLock::new();
            let cache = CACHE.get_or_init(|| Mutex::new(None));
            let cached = cache.lock().ok().and_then(|entry| entry.clone());
            let mut location = cached.as_ref().map(|(loc, _)| loc.clone());
            if let Some((_, weather)) = cached {
                let age = weather.fetched_at.elapsed();
                if age < REFRESH_INTERVAL {
                    if tx.send(Ok(weather)).is_err() { return; }
                    waker.wake();
                    if stopped.recv_timeout(REFRESH_INTERVAL - age) != Err(RecvTimeoutError::Timeout) { return; }
                }
            }
            loop {
                if stopped.try_recv() != Err(mpsc::TryRecvError::Empty) { break; }
                let res = fetch_weather(&mut location);
                let ok = res.is_ok();
                if let (Ok(weather), Some(loc), Ok(mut entry)) = (&res, &location, cache.lock()) {
                    *entry = Some((loc.clone(), weather.clone()));
                }
                if tx.send(res).is_err() {
                    break;
                }
                waker.wake();
                if stopped.recv_timeout(if ok { REFRESH_INTERVAL } else { RETRY_INTERVAL }) != Err(RecvTimeoutError::Timeout) { break; }
            }
        });
        Self { rx, _stop: stop, state: State::Locating, offline: false, alert: None, dismissed: Vec::new(), epoch: Instant::now() }
    }

    fn update_alert(&mut self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        self.update_alert_at(now)
    }

    fn update_alert_at(&mut self, now: i64) -> bool {
        let State::Ready(w) = &self.state else { return false };
        let current = w.conditions.iter().rev().find(|h| h.time <= now)
            .or_else(|| w.conditions.first())
            .filter(|h| !self.offline && (now - h.time).abs() <= 3_600);
        let next = if let Some(current) = current {
            let mut current = current.clone();
            current.time = now;
            let candidates = alert_candidates(&current, &w.conditions);
            self.dismissed.retain(|kind| candidates.iter().any(|a| a.kind == *kind));
            candidates.into_iter().find(|a| !self.dismissed.contains(&a.kind))
        } else {
            None
        };
        if next == self.alert { return false; }
        self.alert = next;
        true
    }
}

impl Page for WeatherPage {
    fn title(&self) -> String {
        "Weather".to_string()
    }

    fn poll(&mut self) -> bool {
        let mut redraw = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Ok(weather) => {
                    self.offline = weather.fetched_at.elapsed() > OFFLINE_AFTER;
                    self.state = State::Ready(weather);
                    self.update_alert();
                    redraw = true;
                }
                Err(_) => {
                    if matches!(self.state, State::Locating) {
                        self.state = State::Failed;
                        redraw = true;
                    }
                }
            }
        }
        redraw
    }

    fn tick(&mut self) -> bool {
        let mut changed = false;
        if let State::Ready(w) = &self.state {
            let offline = w.fetched_at.elapsed() > OFFLINE_AFTER;
            if offline != self.offline {
                self.offline = offline;
                changed = true;
            }
        }
        self.update_alert() || changed
    }

    fn draw(&mut self, ctx: &mut DrawCtx, area: Rect) {
        let weather = match &self.state {
            State::Locating => {
                ctx.text("Locating…", area, TextStyle::new(13.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center));
                return;
            }
            State::Failed => {
                ctx.text("Weather unavailable", area, TextStyle::new(13.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center));
                return;
            }
            State::Ready(w) => w,
        };

        let body = if self.alert.is_some() { area.split_top(22.0).1 } else { area };
        let scale = body.h / area.h.max(1.0);
        let (left, rest) = body.split_left(162.0);
        let (_, card) = rest.split_left(8.0);

        let (_, label) = symbol_info(&weather.symbol);
        draw_weather_icon(ctx, Rect::new(left.x, left.y + 2.0, 42.0, 42.0 * scale), &weather.symbol, 38.0 * scale);

        let temp_str = format!("{}°", round_deg(weather.temp));
        ctx.text(
            &temp_str,
            Rect::new(left.x + 46.0, left.y + 1.0, (left.w - 46.0).max(0.0), 42.0 * scale),
            TextStyle::new(28.0 * scale, Weight::Bold, theme::TEXT),
        );

        let text_w = (left.w - 2.0).max(0.0);
        let sub_rect = Rect::new(left.x + 2.0, left.y + 46.0 * scale, text_w, 20.0 * scale);
        let sub_style = TextStyle::new(12.0 * scale, Weight::Medium, theme::TEXT_DIM);
        let cond_line = if label.is_empty() {
            weather.city.clone()
        } else {
            format!("{label} · {}", weather.city)
        };
        if self.offline {
            let off_str = " · offline";
            let off_style = TextStyle::new(12.0 * scale, Weight::Regular, theme::TEXT_FAINT);
            let off_w = (ctx.measure_text(off_str, &off_style) + 1.0).min(sub_rect.w);
            let max_cond_w = (sub_rect.w - off_w).max(0.0);
            let raw_cond_w = ctx.measure_text(&cond_line, &sub_style);
            let draw_cond_w = if raw_cond_w <= max_cond_w {
                (raw_cond_w + 2.0).min(sub_rect.w)
            } else {
                max_cond_w
            };
            let cond_advance = raw_cond_w.min(max_cond_w);
            ctx.text(&cond_line, Rect::new(sub_rect.x, sub_rect.y, draw_cond_w, sub_rect.h), sub_style);
            ctx.text(off_str, Rect::new(sub_rect.x + cond_advance, sub_rect.y, off_w, sub_rect.h), off_style);
        } else {
            ctx.text(&cond_line, sub_rect, sub_style);
        }

        let meta_line = format!(
            "H {}° L {}° · Feels {}°",
            round_deg(weather.high),
            round_deg(weather.low),
            round_deg(weather.feels_like),
        );
        ctx.text(
            &meta_line,
            Rect::new(left.x + 2.0, left.y + 67.0 * scale, text_w, 20.0 * scale),
            TextStyle::new(11.5 * scale, Weight::Regular, theme::TEXT_DIM),
        );

        ctx.fill_rect(card, 10.0, theme::CARD);
        if weather.hourly.is_empty() {
            ctx.text(
                "No hourly data",
                card,
                TextStyle::new(11.5 * scale, Weight::Medium, theme::TEXT_DIM).align(Align::Center),
            );
        } else {
            let inner = card.inset(4.0, 8.0 * scale);
            let col_w = inner.w / HOURLY_COUNT as f32;
            for (i, entry) in weather.hourly.iter().take(HOURLY_COUNT).enumerate() {
                let x = inner.x + i as f32 * col_w;
                ctx.text(
                    &entry.hour,
                    Rect::new(x, inner.y, col_w, 20.0 * scale),
                    TextStyle::new(11.0 * scale, Weight::Medium, theme::TEXT_DIM).align(Align::Center),
                );
                draw_weather_icon(
                    ctx,
                    Rect::new(x, inner.center().y - 14.0 * scale, col_w, 28.0 * scale),
                    &entry.symbol,
                    20.0 * scale,
                );
                let h_temp = format!("{}°", round_deg(entry.temp));
                ctx.text(
                    &h_temp,
                    Rect::new(x, inner.bottom() - 20.0 * scale, col_w, 20.0 * scale),
                    TextStyle::new(12.0 * scale, Weight::Semibold, theme::TEXT).align(Align::Center),
                );
            }
        }
        if let Some(a) = &self.alert {
            let strip = area.split_top(22.0).0;
            ctx.fill_rect(strip, 5.0, theme::CARD);
            let button = dismiss_rect(area);
            ctx.text("!", Rect::new(strip.x + 4.0, strip.y, 16.0, strip.h), TextStyle::new(13.0, Weight::Bold, a.color()));
            ctx.text(&a.text, Rect::new(strip.x + 22.0, strip.y, (button.x - strip.x - 26.0).max(0.0), strip.h), TextStyle::new(11.5, Weight::Semibold, a.color()));
            ctx.text("Dismiss", button, TextStyle::new(10.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center));
        }
    }

    fn on_mouse(&mut self, ev: Mouse, area: Rect, _host: &mut Host) -> bool {
        if let Mouse::Up(p) = ev {
            if dismiss_rect(area).contains(p) {
                if let Some(a) = self.alert.take() {
                    self.dismissed.push(a.kind);
                    self.update_alert();
                    return true;
                }
            }
        }
        false
    }

    fn activity(&self) -> Option<Activity> {
        self.alert.as_ref().map(|_| Activity { priority: 35, width: 200.0 })
    }

    fn tint(&self) -> Option<Color> {
        let State::Ready(w) = &self.state else { return None };
        Some(tint_for(&w.symbol, self.alert.as_ref().map(|a| a.kind)))
    }

    fn draw_summary(&mut self, ctx: &mut DrawCtx, band: Rect) -> bool {
        let State::Ready(weather) = &self.state else { return false };
        let anim = summary_anim(&weather.symbol);
        draw_summary_anim(ctx, band, anim, self.epoch.elapsed().as_secs_f32());

        let (_, label) = symbol_info(&weather.symbol);
        draw_weather_icon(ctx, Rect::new(band.x + 8.0, band.y, 22.0, band.h), &weather.symbol, 20.0);

        let temp_str = format!("{}°", round_deg(weather.temp));
        let temp_style = TextStyle::new(13.0, Weight::Bold, theme::TEXT);
        let temp_x = band.x + 34.0;
        let max_temp_w = (band.right() - temp_x - 6.0).max(0.0);
        let temp_w = (ctx.measure_text(&temp_str, &temp_style) + 2.0).max(24.0).min(max_temp_w);
        ctx.text(&temp_str, Rect::new(temp_x, band.y, temp_w, band.h), temp_style);

        if band.w >= 120.0 {
            let status = self.alert.as_ref().map_or(label, |a| a.text.as_str());
            let status_x = temp_x + temp_w + 6.0;
            let status_w = (band.right() - status_x - 8.0).max(0.0);
            if !status.is_empty() && status_w > 0.0 {
                ctx.text(
                    status,
                    Rect::new(status_x, band.y, status_w, band.h),
                    TextStyle::new(11.0, Weight::Medium, Color::rgba(1.0, 1.0, 1.0, 0.70)),
                );
            }
        }
        true
    }

    fn summary_animating(&self) -> bool {
        matches!(&self.state, State::Ready(w) if summary_anim(&w.symbol) != SummaryAnim::None)
    }

    fn draw_activity(&mut self, ctx: &mut DrawCtx, band: Rect) {
        if let Some(a) = &self.alert {
            let y = band.center().y - 10.0;
            ctx.text("!", Rect::new(band.x + 8.0, y, 20.0, 20.0), TextStyle::new(16.0, Weight::Bold, a.color()).align(Align::Center));
            let style = TextStyle::new(12.0, Weight::Semibold, a.color());
            if ctx.measure_text(&a.text, &style) + 2.0 <= band.w - 40.0 {
                ctx.text(&a.text, Rect::new(band.x + 32.0, y, band.w - 40.0, 20.0), style);
            }
        }
    }

    fn card_accent(&self) -> Option<Color> {
        Some(self.tint().unwrap_or(CARD_ACCENT))
    }

    fn draw_card(&mut self, ctx: &mut DrawCtx, area: Rect) {
        ctx.push_clip(area);
        let (header, rest) = area.split_top(18.0);
        let title_style = TextStyle::new(12.5, Weight::Bold, theme::TEXT);

        match &self.state {
            State::Ready(weather) => {
                if weather.city.is_empty() {
                    ctx.text("Weather", header, title_style);
                } else {
                    let title_w = (ctx.measure_text("Weather", &title_style) + 2.0).min(header.w);
                    ctx.text("Weather", Rect::new(header.x, header.y, title_w, header.h), title_style);
                    let city_x = header.x + title_w + 6.0;
                    let city_w = (header.right() - city_x).max(0.0);
                    if city_w > 0.0 {
                        ctx.text(
                            &weather.city,
                            Rect::new(city_x, header.y, city_w, header.h),
                            TextStyle::new(11.0, Weight::Medium, theme::TEXT_DIM).align(Align::Right),
                        );
                    }
                }

                let (_, label) = symbol_info(&weather.symbol);
                let mid_y = area.y + 22.0;
                let mid_h = 34.0;
                draw_weather_icon(ctx, Rect::new(area.x, mid_y, 34.0, mid_h), &weather.symbol, 30.0);
                let temp_str = format!("{}°", round_deg(weather.temp));
                ctx.text(
                    &temp_str,
                    Rect::new(area.x + 38.0, mid_y, (area.w - 38.0).max(0.0), mid_h),
                    TextStyle::new(22.0, Weight::Bold, theme::TEXT),
                );

                let hl = format!("H {}° L {}°", round_deg(weather.high), round_deg(weather.low));
                let bottom_style = TextStyle::new(11.0, Weight::Medium, theme::TEXT_DIM);
                let bottom_line = if !label.is_empty() {
                    let full = format!("{label} · {hl}");
                    if ctx.measure_text(&full, &bottom_style) <= area.w {
                        full
                    } else {
                        hl
                    }
                } else {
                    hl
                };
                ctx.text(
                    &bottom_line,
                    Rect::new(area.x, area.bottom() - 15.0, area.w, 15.0),
                    bottom_style,
                );
            }
            State::Locating => {
                ctx.text("Weather", header, title_style);
                ctx.text(
                    "Loading…",
                    rest,
                    TextStyle::new(11.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center),
                );
            }
            State::Failed => {
                ctx.text("Weather", header, title_style);
                ctx.text(
                    "Weather unavailable",
                    rest,
                    TextStyle::new(11.0, Weight::Medium, theme::TEXT_DIM).align(Align::Center),
                );
            }
        }
        ctx.pop_clip();
    }
}

fn round_deg(t: f32) -> i32 {
    t.round() as i32
}

fn as_f32(v: &Value) -> Option<f32> {
    v.as_f64().map(|n| n as f32).filter(|n| n.is_finite())
}

fn feels_like_c(temp: f32, wind_ms: Option<f32>) -> f32 {
    if let Some(w) = wind_ms {
        if temp <= 10.0 && w > 1.3 {
            let t = temp as f64;
            let v_pow = (w as f64 * 3.6).powf(0.16);
            return (13.12 + 0.6215 * t - 11.37 * v_pow + 0.3965 * t * v_pow) as f32;
        }
    }
    temp
}

/// Civil date (proleptic Gregorian) to days since 1970-01-01.
fn ymd_to_days(year: i32, month: u32, day: u32) -> i64 {
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Local UTC offset in seconds, rounded to the nearest 15 minutes.
fn local_offset_secs() -> i64 {
    let utc_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let st = unsafe { GetLocalTime() };
    let local_days = ymd_to_days(st.wYear as i32, st.wMonth as u32, st.wDay as u32);
    let local_secs = local_days * 86_400
        + st.wHour as i64 * 3_600
        + st.wMinute as i64 * 60
        + st.wSecond as i64;
    let raw = local_secs - utc_secs;
    let q = 900_i64;
    if raw >= 0 {
        ((raw + q / 2) / q) * q
    } else {
        ((raw - q / 2) / q) * q
    }
}

fn parse_local_hour(iso_utc: &str, offset_secs: i64) -> Option<String> {
    let hh: i64 = iso_utc.get(11..13)?.parse().ok()?;
    let mm: i64 = iso_utc.get(14..16)?.parse().ok()?;
    if !(0..24).contains(&hh) || !(0..60).contains(&mm) {
        return None;
    }
    let local_secs = (hh * 3_600 + mm * 60 + offset_secs).rem_euclid(86_400);
    Some(format!("{:02}", local_secs / 3_600))
}

fn entry_details(entry: &Value) -> Option<&Value> {
    entry.get("data")?.get("instant")?.get("details")
}

fn parse_timestamp(iso: &str) -> Option<i64> {
    let year = iso.get(0..4)?.parse().ok()?;
    let month = iso.get(5..7)?.parse().ok()?;
    let day = iso.get(8..10)?.parse().ok()?;
    let hour: i64 = iso.get(11..13)?.parse().ok()?;
    let minute: i64 = iso.get(14..16)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..24).contains(&hour) || !(0..60).contains(&minute) {
        return None;
    }
    Some(ymd_to_days(year, month, day) * 86_400 + hour * 3_600 + minute * 60)
}

fn entry_conditions(entry: &Value) -> Option<Conditions> {
    let data = entry.get("data")?;
    let symbol = entry_symbol(entry).to_string();
    let thunder = |period: &str| {
        data.get(period).and_then(|p| p.get("summary"))
            .and_then(|s| s.get("symbol_code")).and_then(Value::as_str)
            .is_some_and(|s| s.contains("thunder"))
    };
    Some(Conditions {
        time: parse_timestamp(entry.get("time")?.as_str()?)?,
        temp: entry_temp(entry)?,
        wind: entry_details(entry)?.get("wind_speed").and_then(as_f32).unwrap_or(0.0),
        precipitation: data.get("next_1_hours").and_then(|p| p.get("details"))
            .and_then(|d| d.get("precipitation_amount")).and_then(as_f32).unwrap_or(0.0),
        symbol,
        thunder: thunder("next_1_hours"),
        thunder_6_hours: thunder("next_6_hours"),
    })
}

fn entry_temp(entry: &Value) -> Option<f32> {
    entry_details(entry)?.get("air_temperature").and_then(as_f32)
}

fn entry_symbol(entry: &Value) -> &str {
    let Some(data) = entry.get("data") else { return "" };
    let from = |period: &str| data.get(period)?.get("summary")?.get("symbol_code")?.as_str();
    from("next_1_hours")
        .or_else(|| from("next_6_hours"))
        .or_else(|| from("next_12_hours"))
        .unwrap_or("")
}

fn fetch_weather(location: &mut Option<Location>) -> Result<Weather, String> {
    if location.is_none() {
        *location = Some(fetch_location()?);
    }
    let loc = location.as_ref().ok_or_else(|| "missing location".to_string())?;
    fetch_forecast(loc)
}

fn fetch_location() -> Result<Location, String> {
    let json = http::get_json("https://ipwho.is/")?;
    if json.get("success").and_then(Value::as_bool) != Some(true) {
        let msg = json.get("message").and_then(Value::as_str).unwrap_or("location lookup failed");
        return Err(msg.to_string());
    }
    let latitude = json
        .get("latitude")
        .and_then(Value::as_f64)
        .filter(|&n| n >= -90.0 && n <= 90.0)
        .ok_or_else(|| "invalid latitude".to_string())?;
    let longitude = json
        .get("longitude")
        .and_then(Value::as_f64)
        .filter(|&n| n >= -180.0 && n <= 180.0)
        .ok_or_else(|| "invalid longitude".to_string())?;
    let city = ["city", "region", "country"]
        .into_iter()
        .find_map(|k| json.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("Local")
        .to_string();
    Ok(Location { city, latitude, longitude })
}

fn fetch_forecast(loc: &Location) -> Result<Weather, String> {
    let url = format!(
        "https://api.met.no/weatherapi/locationforecast/2.0/compact?lat={:.4}&lon={:.4}",
        loc.latitude + 0.0,
        loc.longitude + 0.0,
    );
    let json = http::get_json(&url)?;
    let series = json
        .get("properties")
        .and_then(|p| p.get("timeseries"))
        .and_then(Value::as_array)
        .ok_or_else(|| "missing properties.timeseries".to_string())?;
    let first = series.first().ok_or_else(|| "empty timeseries".to_string())?;

    let temp = entry_temp(first).ok_or_else(|| "missing air_temperature".to_string())?;
    let wind_speed = entry_details(first).and_then(|d| d.get("wind_speed")).and_then(as_f32);
    let feels_like = feels_like_c(temp, wind_speed);
    let symbol = entry_symbol(first).to_string();

    let mut high = temp;
    let mut low = temp;
    for entry in series.iter().take(24) {
        if let Some(t) = entry_temp(entry) {
            high = high.max(t);
            low = low.min(t);
        }
    }

    let offset_secs = local_offset_secs();
    let mut hourly = Vec::with_capacity(HOURLY_COUNT);
    for entry in series.iter().skip(1).take(HOURLY_COUNT) {
        let Some(time_str) = entry.get("time").and_then(Value::as_str) else { continue };
        let Some(hour) = parse_local_hour(time_str, offset_secs) else { continue };
        let Some(h_temp) = entry_temp(entry) else { continue };
        hourly.push(HourForecast {
            hour,
            temp: h_temp,
            symbol: entry_symbol(entry).to_string(),
        });
    }

    Ok(Weather {
        city: loc.city.clone(),
        temp,
        feels_like,
        symbol,
        high,
        low,
        hourly,
        fetched_at: Instant::now(),
        conditions: series.iter().filter_map(entry_conditions).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clear(time: i64) -> Conditions {
        Conditions { time, temp: 20.0, wind: 0.0, precipitation: 0.0, symbol: "clearsky_day".to_string(), thunder: false, thunder_6_hours: false }
    }

    #[test]
    fn thunderstorm_wins_and_uses_danger() {
        let mut current = clear(0);
        current.thunder = true;
        current.wind = 15.0;
        current.temp = 36.0;
        let mut rain = clear(2_400);
        rain.precipitation = 0.3;
        let a = alert(&current, &[rain]).unwrap();
        assert_eq!(a.text, "Thunderstorm");
        assert_eq!(a.color(), theme::DANGER);
    }

    #[test]
    fn precipitation_timing_types_and_priority() {
        let mut current = clear(0);
        current.wind = 15.0;
        current.temp = 36.0;
        let mut future = clear(2_400);
        future.precipitation = 0.3;
        assert_eq!(alert(&current, &[future.clone()]).unwrap().text, "Rain in 40 min");
        future.time = 3_600;
        future.precipitation = 0.0;
        future.symbol = "snow".to_string();
        assert_eq!(alert(&current, &[future.clone()]).unwrap().text, "Snow in 1 h");
        future.symbol = "sleet".to_string();
        assert_eq!(alert(&current, &[future]).unwrap().text, "Sleet in 1 h");
    }

    #[test]
    fn already_wet_does_not_alert_for_precipitation() {
        for symbol in ["rain", "snow", "sleet"] {
            let mut current = clear(0);
            current.symbol = symbol.to_string();
            let mut future = clear(3_600);
            future.precipitation = 1.0;
            assert_eq!(alert(&current, &[future]), None);
        }
        let mut current = clear(0);
        current.precipitation = 0.3;
        assert_eq!(alert(&current, &[current.clone()]), None);
    }

    #[test]
    fn wind_threshold_and_priority_over_temperature() {
        let mut current = clear(0);
        current.wind = 14.0;
        current.temp = 35.0;
        assert_eq!(alert(&current, &[]).unwrap().kind, AlertKind::Wind);
        current.wind = 15.0;
        assert_eq!(alert(&current, &[]).unwrap().text, "Strong wind 15 m/s");
        current.wind = 13.9;
        assert_eq!(alert(&current, &[]).unwrap().kind, AlertKind::Heat);
    }

    #[test]
    fn heat_and_frost_thresholds() {
        let mut current = clear(0);
        current.temp = 35.0;
        assert_eq!(alert(&current, &[]).unwrap().text, "Extreme heat 35°");
        current.temp = 36.0;
        assert_eq!(alert(&current, &[]).unwrap().text, "Extreme heat 36°");
        current.temp = 1.0;
        let mut future = clear(6 * 3_600);
        future.temp = 0.0;
        assert_eq!(alert(&current, &[future.clone()]).unwrap().text, "Frost tonight");
        future.time += 1;
        assert_eq!(alert(&current, &[future.clone()]), None);
        current.temp = 0.0;
        future.time = 3_600;
        assert_eq!(alert(&current, &[future]), None);
    }

    #[test]
    fn precipitation_window_and_dry_weather() {
        let current = clear(0);
        let mut future = clear(7_200);
        future.precipitation = 0.3;
        assert_eq!(alert(&current, &[future.clone()]).unwrap().text, "Rain in 2 h");
        future.time += 1;
        assert_eq!(alert(&current, &[future.clone()]), None);
        future.time = 3_600;
        future.precipitation = 0.29;
        assert_eq!(alert(&current, &[future]), None);
        assert_eq!(alert(&current, &[]), None);
    }

    #[test]
    fn parses_precipitation_and_six_hour_thunder() {
        let entry = serde_json::json!({
            "time": "2026-11-15T12:00:00Z",
            "data": {
                "instant": { "details": { "air_temperature": 20.0, "wind_speed": 15.0 } },
                "next_1_hours": { "summary": { "symbol_code": "rain" }, "details": { "precipitation_amount": 0.3 } },
                "next_6_hours": { "summary": { "symbol_code": "rainandthunder" } }
            }
        });
        let current = entry_conditions(&entry).unwrap();
        assert!(current.wet());
        assert!(!current.thunder);
        assert!(current.thunder_6_hours);
        assert_eq!(alert(&current, &[]).unwrap().kind, AlertKind::Thunderstorm);
        let mut future = current.clone();
        future.time += 6 * 3_600;
        future.wind = 0.0;
        assert_eq!(alert(&clear(current.time), &[future.clone()]), None);
        future.thunder = true;
        assert_eq!(alert(&clear(current.time), &[future]).unwrap().kind, AlertKind::Thunderstorm);
        assert_eq!(current.wind, 15.0);
        assert_eq!(current.time, ymd_to_days(2026, 11, 15) * 86_400 + 12 * 3_600);
    }

    #[test]
    fn alert_freshness_and_future_fallback_preserve_dismissals() {
        let (_, rx) = mpsc::channel();
        let now = 10_000;
        let mut current = clear(now + 60);
        current.wind = 15.0;
        current.temp = 36.0;
        let mut page = WeatherPage {
            rx,
            _stop: mpsc::channel().0,
            state: State::Ready(Weather {
                city: String::new(), temp: 20.0, feels_like: 20.0, symbol: String::new(),
                high: 20.0, low: 20.0, hourly: Vec::new(), fetched_at: Instant::now(),
                conditions: vec![current],
            }),
            offline: false,
            alert: None,
            dismissed: Vec::new(),
            epoch: Instant::now(),
        };
        assert!(page.update_alert_at(now));
        assert_eq!(page.alert.as_ref().unwrap().kind, AlertKind::Wind);
        page.dismissed.push(AlertKind::Wind);
        assert!(page.update_alert_at(now));
        assert_eq!(page.alert.as_ref().unwrap().kind, AlertKind::Heat);
        assert_eq!(page.dismissed, vec![AlertKind::Wind]);
        assert!(!page.update_alert_at(now + 60 + 3_600));
        assert!(page.update_alert_at(now + 60 + 3_601));
        assert!(page.alert.is_none());
        assert_eq!(page.dismissed, vec![AlertKind::Wind]);
        assert!(page.update_alert_at(now));
        page.offline = true;
        assert!(page.update_alert_at(now));
        assert!(page.alert.is_none());
        assert_eq!(page.dismissed, vec![AlertKind::Wind]);
        page.offline = false;
        if let State::Ready(w) = &mut page.state { w.conditions[0].time = now + 3_601; }
        assert!(!page.update_alert_at(now));
        assert!(page.alert.is_none());
    }

    #[test]
    fn tick_hides_alert_as_soon_as_data_goes_offline() {
        let (_, rx) = mpsc::channel();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let mut current = clear(now - 60);
        current.wind = 15.0;
        let mut page = WeatherPage {
            rx,
            _stop: mpsc::channel().0,
            state: State::Ready(Weather {
                city: String::new(), temp: 20.0, feels_like: 20.0, symbol: String::new(),
                high: 20.0, low: 20.0, hourly: Vec::new(),
                fetched_at: Instant::now() - OFFLINE_AFTER - Duration::from_secs(1),
                conditions: vec![current],
            }),
            offline: false,
            alert: None,
            dismissed: Vec::new(),
            epoch: Instant::now(),
        };
        assert!(page.update_alert());
        assert!(page.tick());
        assert!(page.offline);
        assert!(page.alert.is_none());
        assert!(!page.tick());
    }

    #[test]
    fn dismissal_survives_updates_and_resets_when_condition_ends() {
        let (_, rx) = mpsc::channel();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
        let mut current = clear(now - 60);
        current.wind = 15.0;
        let mut page = WeatherPage {
            rx,
            _stop: mpsc::channel().0,
            state: State::Ready(Weather {
                city: String::new(), temp: 20.0, feels_like: 20.0, symbol: String::new(),
                high: 20.0, low: 20.0, hourly: Vec::new(), fetched_at: Instant::now(),
                conditions: vec![current],
            }),
            offline: false,
            alert: None,
            dismissed: Vec::new(),
            epoch: Instant::now(),
        };
        assert!(page.update_alert());
        assert_eq!(page.activity(), Some(Activity { priority: 35, width: 200.0 }));
        let area = Rect::new(0.0, 0.0, 344.0, 88.0);
        let mut host = Host { hwnd: Default::default(), want_keyboard: false };
        assert!(page.on_mouse(Mouse::Up(dismiss_rect(area).center()), area, &mut host));
        assert_eq!(page.activity(), None);
        if let State::Ready(w) = &mut page.state { w.conditions[0].wind = 16.0; }
        assert!(!page.update_alert());
        assert_eq!(page.activity(), None);
        if let State::Ready(w) = &mut page.state { w.conditions[0].wind = 0.0; }
        page.update_alert();
        assert!(page.dismissed.is_empty());
        if let State::Ready(w) = &mut page.state { w.conditions[0].wind = 15.0; }
        assert!(page.update_alert());
        assert!(page.activity().is_some());
    }

    #[test]
    fn symbol_icons_and_night_variants() {
        assert_eq!(symbol_info("clearsky_night"), (GLYPH_CLEAR_NIGHT, "Clear"));
        assert_eq!(symbol_info("fair_night"), (GLYPH_CLEAR_NIGHT, "Fair"));
        assert_eq!(symbol_info("partlycloudy_night"), (GLYPH_CLEAR_NIGHT, "Partly cloudy"));
        assert_eq!(symbol_info("partlycloudy_polartwilight"), (GLYPH_CLEAR_NIGHT, "Partly cloudy"));
        assert_eq!(symbol_info("clearsky_day"), (GLYPH_CLEAR_DAY, "Clear"));
        assert_eq!(symbol_info("fair_day"), (GLYPH_CLEAR_DAY, "Fair"));
        assert_eq!(symbol_info("partlycloudy_day"), (GLYPH_PARTLY_CLOUDY, "Partly cloudy"));
        assert_eq!(symbol_info("rain"), (GLYPH_RAIN, "Rain"));

        assert_eq!(classify_symbol("clearsky_day").0, WeatherIcon::ClearDay);
        assert_eq!(classify_symbol("fair_day").0, WeatherIcon::ClearDay);
        assert_eq!(classify_symbol("clearsky_night").0, WeatherIcon::ClearNight);
        assert_eq!(classify_symbol("partlycloudy_night").0, WeatherIcon::ClearNight);
        assert_eq!(classify_symbol("partlycloudy_day").0, WeatherIcon::PartlyCloudy);
        assert_eq!(classify_symbol("cloudy").0, WeatherIcon::Cloudy);
        assert_eq!(classify_symbol("lightdrizzle").0, WeatherIcon::Drizzle);
        assert_eq!(classify_symbol("rain").0, WeatherIcon::Rain);
        assert_eq!(classify_symbol("heavyrainandthunder").0, WeatherIcon::Thunderstorm);
        assert_eq!(classify_symbol("snow_night").0, WeatherIcon::Snow);
        assert_eq!(classify_symbol("sleet").0, WeatherIcon::Snow);
        assert_eq!(classify_symbol("fog").0, WeatherIcon::Fog);
        assert_eq!(classify_symbol("mystery").0, WeatherIcon::Unknown);
    }

    #[test]
    fn weather_icon_image_mapping() {
        assert!(weather_icon_bytes("clearsky_day") == IMG_SUN);
        assert!(weather_icon_bytes("fair_day") == IMG_SUN_BEHIND_SMALL_CLOUD);
        assert!(weather_icon_bytes("clearsky_night") == IMG_CRESCENT_MOON);
        assert!(weather_icon_bytes("fair_night") == IMG_CRESCENT_MOON);
        assert!(weather_icon_bytes("partlycloudy_night") == IMG_CRESCENT_MOON);
        assert!(weather_icon_bytes("partlycloudy_day") == IMG_SUN_BEHIND_CLOUD);
        assert!(weather_icon_bytes("cloudy") == IMG_CLOUD);
        assert!(weather_icon_bytes("fog") == IMG_FOG);
        assert!(weather_icon_bytes("rain") == IMG_CLOUD_RAIN);
        assert!(weather_icon_bytes("lightdrizzle") == IMG_CLOUD_RAIN);
        assert!(weather_icon_bytes("rainshowers_night") == IMG_CLOUD_RAIN);
        assert!(weather_icon_bytes("rainshowers_day") == IMG_SUN_BEHIND_RAIN_CLOUD);
        assert!(weather_icon_bytes("heavyrainandthunder") == IMG_CLOUD_LIGHTNING_RAIN);
        assert!(weather_icon_bytes("snow_night") == IMG_CLOUD_SNOW);
        assert!(weather_icon_bytes("sleet") == IMG_CLOUD_SNOW);
        assert!(weather_icon_bytes("heavysnow") == IMG_SNOWFLAKE);
        assert!(weather_icon_bytes("mystery") == IMG_CLOUD);
    }

    #[test]
    fn tint_colors_by_symbol_and_alert_priority() {
        assert_eq!(tint_for("clearsky_day", None), rgb(0xC8742A));
        assert_eq!(tint_for("fair_day", None), rgb(0xC8742A));
        assert_eq!(tint_for("clearsky_night", None), rgb(0x26346E));
        assert_eq!(tint_for("fair_night", None), rgb(0x26346E));
        assert_eq!(tint_for("partlycloudy_day", None), rgb(0x3C6E9E));
        assert_eq!(tint_for("partlycloudy_night", None), rgb(0x2E4470));
        assert_eq!(tint_for("partlycloudy_polartwilight", None), rgb(0x2E4470));
        assert_eq!(tint_for("cloudy", None), rgb(0x4E5A68));
        assert_eq!(tint_for("rain", None), rgb(0x2C5F96));
        assert_eq!(tint_for("lightdrizzle_day", None), rgb(0x2C5F96));
        assert_eq!(tint_for("heavyrainandthunder", None), rgb(0x45387F));
        assert_eq!(tint_for("snow_night", None), rgb(0x4F7896));
        assert_eq!(tint_for("sleet", None), rgb(0x4F7896));
        assert_eq!(tint_for("fog", None), rgb(0x5A626B));

        assert_eq!(tint_for("clearsky_day", Some(AlertKind::Thunderstorm)), rgb(0x8A2E2E));
        assert_eq!(tint_for("clearsky_day", Some(AlertKind::Wind)), rgb(0x8A5A1E));
        assert_eq!(tint_for("rain", Some(AlertKind::Precipitation)), rgb(0x8A5A1E));

        let (_, rx) = mpsc::channel();
        let mut page = WeatherPage {
            rx,
            _stop: mpsc::channel().0,
            state: State::Locating,
            offline: false,
            alert: None,
            dismissed: Vec::new(),
            epoch: Instant::now(),
        };
        assert_eq!(page.tint(), None);
        assert!(!page.summary_animating());

        page.state = State::Ready(Weather {
            city: String::new(), temp: 18.0, feels_like: 18.0, symbol: "rain_day".to_string(),
            high: 18.0, low: 18.0, hourly: Vec::new(), fetched_at: Instant::now(),
            conditions: Vec::new(),
        });
        assert_eq!(page.tint(), Some(rgb(0x2C5F96)));
        assert!(page.summary_animating());
        page.alert = Some(Alert { kind: AlertKind::Thunderstorm, text: "Thunderstorm".to_string() });
        assert_eq!(page.tint(), Some(rgb(0x8A2E2E)));
    }

    #[test]
    fn summary_animation_states_and_deterministic_phases() {
        assert_eq!(summary_anim("clearsky_day"), SummaryAnim::None);
        assert_eq!(summary_anim("partlycloudy_night"), SummaryAnim::None);
        assert_eq!(summary_anim("fog"), SummaryAnim::None);
        assert_eq!(summary_anim("rain_day"), SummaryAnim::Rain);
        assert_eq!(summary_anim("drizzle"), SummaryAnim::Rain);
        assert_eq!(summary_anim("snow"), SummaryAnim::Snow);
        assert_eq!(summary_anim("sleet_night"), SummaryAnim::Snow);
        assert_eq!(summary_anim("rainandthunder"), SummaryAnim::Thunderstorm);

        for i in 0..SUMMARY_PARTICLES {
            let p0 = particle_phase(0.0, i, 1.3);
            let p1 = particle_phase(0.25, i, 1.3);
            assert!((0.0..1.0).contains(&p0));
            assert!((0.0..1.0).contains(&p1));
            assert_ne!(p0, p1);
            assert_eq!(p1, particle_phase(0.25, i, 1.3));
        }
        assert!(!storm_flash(0.5));
        assert!(storm_flash(1.05));
        assert!(!storm_flash(1.20));
    }
}
