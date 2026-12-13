use windows::Media::{
    Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    },
    MediaPlaybackAutoRepeatMode as RepeatMode,
};

#[derive(Clone, Copy)]
pub(super) enum Transport {
    Toggle,
    Next,
    Prev,
    Stop,
    Seek(f32),
    Shuffle,
    Repeat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Playback {
    pub playing: bool,
    pub rate: f32,
    play: bool,
    pause: bool,
    toggle: bool,
    pub next: bool,
    pub previous: bool,
    pub stop: bool,
    pub seek: bool,
    pub shuffle: Option<bool>,
    pub repeat: Option<RepeatMode>,
}

impl Playback {
    pub fn read(session: &Session) -> Self {
        let Ok(info) = session.GetPlaybackInfo() else { return Self::default() };
        let playing = info.PlaybackStatus().is_ok_and(|status| status == Status::Playing);
        let rate = info.PlaybackRate().and_then(|rate| rate.Value()).ok()
            .filter(|rate| rate.is_finite() && *rate >= 0.0).map_or(1.0, |rate| rate as f32);
        let Ok(controls) = info.Controls() else { return Self { playing, rate, ..Self::default() } };
        Self {
            playing,
            rate,
            play: controls.IsPlayEnabled().unwrap_or(false),
            pause: controls.IsPauseEnabled().unwrap_or(false),
            toggle: controls.IsPlayPauseToggleEnabled().unwrap_or(false),
            next: controls.IsNextEnabled().unwrap_or(false),
            previous: controls.IsPreviousEnabled().unwrap_or(false),
            stop: controls.IsStopEnabled().unwrap_or(false),
            seek: controls.IsPlaybackPositionEnabled().unwrap_or(false),
            shuffle: controls.IsShuffleEnabled().unwrap_or(false).then(|| info.IsShuffleActive().and_then(|value| value.Value()).ok()).flatten(),
            repeat: controls.IsRepeatEnabled().unwrap_or(false).then(|| info.AutoRepeatMode().and_then(|value| value.Value()).ok()).flatten(),
        }
    }

    pub fn can_toggle(self) -> bool {
        self.toggle || if self.playing { self.pause } else { self.play }
    }
}

pub(super) struct SeekBounds {
    pub start: i64,
    pub end: i64,
    pub min: i64,
    pub max: i64,
}

impl SeekBounds {
    pub fn read(session: &Session) -> Option<Self> {
        let timeline = session.GetTimelineProperties().ok()?;
        let start = timeline.StartTime().ok()?.Duration;
        let end = timeline.EndTime().ok()?.Duration;
        let min = timeline.MinSeekTime().ok()?.Duration.max(start);
        let max = timeline.MaxSeekTime().ok()?.Duration.min(end);
        (end > start && max > min).then_some(Self { start, end, min, max })
    }

    fn position(&self, fraction: f32) -> Option<i64> {
        if !fraction.is_finite() {
            return None;
        }
        let fraction = f64::from(fraction.clamp(0.0, 1.0));
        let target = (self.start as f64 + (self.end as f64 - self.start as f64) * fraction).round() as i64;
        Some(target.clamp(self.min, self.max))
    }
}

pub(super) fn run(session: &Session, action: Transport) -> bool {
    // Recheck the live flags, since an app can change its supported commands between clicks and dispatch.
    let playback = Playback::read(session);
    let operation = match action {
        Transport::Toggle if playback.playing && playback.pause => session.TryPauseAsync(),
        Transport::Toggle if !playback.playing && playback.play => session.TryPlayAsync(),
        Transport::Toggle if playback.toggle => session.TryTogglePlayPauseAsync(),
        Transport::Next if playback.next => session.TrySkipNextAsync(),
        Transport::Prev if playback.previous => session.TrySkipPreviousAsync(),
        Transport::Stop if playback.stop => session.TryStopAsync(),
        Transport::Seek(fraction) if playback.seek => {
            let Some(position) = SeekBounds::read(session).and_then(|bounds| bounds.position(fraction)) else { return false };
            session.TryChangePlaybackPositionAsync(position)
        }
        Transport::Shuffle => {
            let Some(enabled) = playback.shuffle else { return false };
            session.TryChangeShuffleActiveAsync(!enabled)
        }
        Transport::Repeat => {
            let Some(mode) = playback.repeat else { return false };
            let next = match mode {
                RepeatMode::None => RepeatMode::List,
                RepeatMode::List => RepeatMode::Track,
                _ => RepeatMode::None,
            };
            session.TryChangeAutoRepeatModeAsync(next)
        }
        _ => return false,
    };
    operation.and_then(|result| result.get()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_uses_absolute_ticks_and_respects_provider_limits() {
        let bounds = SeekBounds { start: 100_000_000, end: 700_000_000, min: 200_000_000, max: 600_000_000 };
        assert_eq!(bounds.position(0.0), Some(200_000_000));
        assert_eq!(bounds.position(0.5), Some(400_000_000));
        assert_eq!(bounds.position(1.5), Some(600_000_000));
        assert_eq!(bounds.position(f32::NAN), None);
    }

    #[test]
    fn play_pause_depends_on_current_state_and_supported_actions() {
        let ready = Playback { play: true, ..Playback::default() };
        assert!(ready.can_toggle());
        assert!(!Playback { playing: true, ..ready }.can_toggle());
        assert!(Playback { playing: true, toggle: true, ..ready }.can_toggle());
    }
}
