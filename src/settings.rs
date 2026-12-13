use std::collections::BTreeMap;
use std::io;

use ada_core::pages::{self, Choice, Flag};
use ada_core::store::{self, SETTINGS_FILE};

pub const BACKGROUND_KEY: &str = "background";
pub const CARDS_KEY: &str = "overview_cards";

const MASCOT: Flag = Flag { label: "Mascot", key: "mascot", default_on: true };
const MINIMAL: Flag = Flag { label: "Minimal notch", key: "minimal", default_on: false };
const DESKTOP_CLOCK: Flag = Flag { label: "Desktop clock", key: "desktopclock", default_on: false };
const HIDE_FROM_CAPTURE: Flag = Flag { label: "Hide from screen sharing", key: "nocapture", default_on: true };
const CHECK_FOR_UPDATES: Flag = Flag { label: "Check for updates", key: "updates", default_on: true };
const EXPAND_ON_HOVER: Flag = Flag { label: "Expand on hover", key: "expand_on_hover", default_on: false };

pub const FLAGS: &[Flag] = &[EXPAND_ON_HOVER, MASCOT, MINIMAL, DESKTOP_CLOCK, HIDE_FROM_CAPTURE, CHECK_FOR_UPDATES];

pub const CHOICES: &[Choice] = &[Choice {
    label: "Background",
    key: BACKGROUND_KEY,
    options: &[Background::Solid.choice(), Background::Translucent.choice(), Background::Glass.choice()],
    default: Background::DEFAULT.key(),
}];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Background {
    Solid,
    Translucent,
    Glass,
}

impl Background {
    pub const ALL: [Self; 3] = [Self::Solid, Self::Translucent, Self::Glass];
    pub const DEFAULT: Self = Self::Translucent;

    const fn choice(self) -> (&'static str, &'static str) {
        match self {
            Self::Solid => ("solid", "Solid"),
            Self::Translucent => ("translucent", "Translucent"),
            Self::Glass => ("glass", "Glass"),
        }
    }

    pub const fn key(self) -> &'static str {
        self.choice().0
    }

    pub fn label(self) -> &'static str {
        self.choice().1
    }

    pub fn opacity(self) -> f32 {
        match self {
            Self::Solid => 1.0,
            Self::Translucent => 0.72,
            Self::Glass => 0.5,
        }
    }
}

pub struct Settings {
    pub mascot: bool,
    pub minimal: bool,
    pub desktop_clock: bool,
    pub hide_from_capture: bool,
    pub check_for_updates: bool,
    pub expand_on_hover: bool,
    pub background: Option<Background>,
    pub disabled: Vec<String>,
    pub overview_cards: Option<Vec<String>>,
    pub monitor: Option<String>,
}

impl Settings {
    pub fn load() -> Self {
        Self::from_map(&store::read_kv(SETTINGS_FILE))
    }

    fn from_map(values: &BTreeMap<String, String>) -> Self {
        let flag = |setting: Flag| match values.get(setting.key).map(String::as_str) {
            Some("1") => true,
            Some("0") => false,
            _ => setting.default_on,
        };
        let list = |key: &str| {
            values.get(key).map(|value| {
                value.split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_owned).collect()
            })
        };

        Self {
            mascot: flag(MASCOT),
            minimal: flag(MINIMAL),
            desktop_clock: flag(DESKTOP_CLOCK),
            hide_from_capture: flag(HIDE_FROM_CAPTURE),
            check_for_updates: flag(CHECK_FOR_UPDATES),
            expand_on_hover: flag(EXPAND_ON_HOVER),
            background: values.get(BACKGROUND_KEY).and_then(|value| Background::ALL.into_iter().find(|bg| bg.key() == value)),
            disabled: list(pages::DISABLED_KEY).unwrap_or_default(),
            overview_cards: list(CARDS_KEY),
            monitor: values.get("monitor").cloned(),
        }
    }
}

pub fn set(key: &str, value: &str) -> io::Result<()> {
    store::update_kv(SETTINGS_FILE, |settings| {
        settings.insert(key.into(), value.into());
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_legacy_preference_values() {
        let values = BTreeMap::from([
            ("background".into(), "glass".into()),
            ("disabled".into(), "weather, shelf,".into()),
            ("minimal".into(), "1".into()),
            ("mascot".into(), "0".into()),
            ("overview_cards".into(), "-".into()),
            ("monitor".into(), r"\\.\DISPLAY2".into()),
        ]);
        let settings = Settings::from_map(&values);
        assert_eq!(settings.background, Some(Background::Glass));
        assert_eq!(settings.disabled, ["weather", "shelf"]);
        assert!(settings.minimal);
        assert!(!settings.mascot);
        assert_eq!(settings.overview_cards, Some(vec!["-".into()]));
        assert_eq!(settings.monitor.as_deref(), Some(r"\\.\DISPLAY2"));
    }

    #[test]
    fn falls_back_to_defaults_for_unknown_settings() {
        let values = BTreeMap::from([("background".into(), "unknown".into()), ("updates".into(), "wrong".into())]);
        let settings = Settings::from_map(&values);
        assert!(settings.check_for_updates);
        assert!(settings.hide_from_capture);
        assert!(!settings.desktop_clock);
        assert!(settings.disabled.is_empty());
        assert_eq!(settings.background.unwrap_or(Background::DEFAULT), Background::Translucent);
        assert!(settings.overview_cards.is_none());
    }
}
