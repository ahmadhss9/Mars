use std::collections::BTreeMap;
use std::io;

use ada_core::pages::{self, Choice, Flag};
use ada_core::store::{self, SETTINGS_FILE};

pub const BACKGROUND_KEY: &str = "background";
pub const CARDS_KEY: &str = "overview_cards";
pub const WIDGET_ORDER: &str = "widget_order";
pub const PRIVACY_WIDGETS: [&str; 3] = ["clipboard", "notifications", "privacy"];

const MASCOT: Flag = Flag { label: "Mascot", key: "mascot", default_on: true };
const MINIMAL: Flag = Flag { label: "Minimal notch", key: "minimal", default_on: false };
const DESKTOP_CLOCK: Flag = Flag { label: "Desktop clock", key: "desktopclock", default_on: false };
const HIDE_FROM_CAPTURE: Flag = Flag { label: "Hide from screen sharing", key: "nocapture", default_on: true };
const CHECK_FOR_UPDATES: Flag = Flag { label: "Check for updates", key: "updates", default_on: true };
const EXPAND_ON_HOVER: Flag = Flag { label: "Expand on hover", key: "expand_on_hover", default_on: false };
const ALWAYS_ON_TOP: Flag = Flag { label: "Always on top", key: "always_on_top", default_on: true };
const HIDE_IN_FULLSCREEN: Flag = Flag { label: "Hide in fullscreen", key: "hide_in_fullscreen", default_on: true };
const GLASS_EFFECTS: Flag = Flag { label: "Glass effects", key: "glass_effects", default_on: true };
const ACCENT_GLOW: Flag = Flag { label: "Accent glow", key: "accent_glow", default_on: true };
const REDUCE_MOTION: Flag = Flag { label: "Reduce motion", key: "reduce_motion", default_on: false };
const ISLAND_ENABLED: Flag = Flag { label: "Enable island", key: "island_enabled", default_on: true };
const SHOW_ON_LAUNCH: Flag = Flag { label: "Show island on launch", key: "show_island_on_launch", default_on: true };
const START_MINIMIZED: Flag = Flag { label: "Start minimized at sign-in", key: "start_minimized", default_on: true };
const RUN_BACKGROUND: Flag = Flag { label: "Run in background", key: "run_background", default_on: true };
const CLOSE_TO_TRAY: Flag = Flag { label: "Close to tray", key: "close_to_tray", default_on: true };
const SHOW_TRAY: Flag = Flag { label: "Show tray icon", key: "show_tray", default_on: true };
const PAUSE_WIDGETS: Flag = Flag { label: "Pause optional widgets", key: "pause_widgets", default_on: false };
const ISLAND_CLOCK: Flag = Flag { label: "Island clock and date", key: "island_clock", default_on: true };
const ISLAND_BATTERY: Flag = Flag { label: "Island battery status", key: "island_battery", default_on: true };
const LOW_RESOURCE: Flag = Flag { label: "Low-resource mode", key: "low_resource", default_on: false };
const MONITOR_USAGE: Flag = Flag { label: "Show live resource usage", key: "monitor_usage", default_on: true };
const LOGGING: Flag = Flag { label: "Keep a local diagnostic log", key: "logging", default_on: false };

pub const FLAGS: &[Flag] = &[
    EXPAND_ON_HOVER, ALWAYS_ON_TOP, HIDE_IN_FULLSCREEN, MASCOT, MINIMAL, DESKTOP_CLOCK,
    HIDE_FROM_CAPTURE, CHECK_FOR_UPDATES, GLASS_EFFECTS, ACCENT_GLOW, REDUCE_MOTION,
    ISLAND_ENABLED, SHOW_ON_LAUNCH, START_MINIMIZED, RUN_BACKGROUND, CLOSE_TO_TRAY, SHOW_TRAY,
    PAUSE_WIDGETS, ISLAND_CLOCK, ISLAND_BATTERY,
    LOW_RESOURCE, MONITOR_USAGE, LOGGING,
];

pub const CHOICES: &[Choice] = &[
    Choice {
        label: "Background",
        key: BACKGROUND_KEY,
        options: &[Background::Solid.choice(), Background::Translucent.choice(), Background::Glass.choice()],
        default: Background::DEFAULT.key(),
    },
    Choice {
        label: "Startup position",
        key: "island_position",
        options: &[("left", "Top left"), ("center", "Top center"), ("right", "Top right")],
        default: "center",
    },
    Choice {
        label: "Top margin",
        key: "island_margin",
        options: &[("0", "None"), ("8", "8"), ("16", "16"), ("24", "24"), ("40", "40")],
        default: "8",
    },
    Choice {
        label: "Island width",
        key: "island_width",
        options: &[("auto", "Auto"), ("124", "124"), ("150", "150"), ("190", "190"), ("240", "240")],
        default: "auto",
    },
    Choice {
        label: "Island height",
        key: "island_height",
        options: &[("auto", "Auto"), ("24", "24"), ("30", "30"), ("36", "36"), ("44", "44")],
        default: "auto",
    },
    Choice {
        label: "Accent color",
        key: "island_accent",
        options: &[("cyan", "Cyan"), ("blue", "Blue"), ("violet", "Violet")],
        default: "cyan",
    },
    Choice {
        label: "Glass opacity",
        key: "glass_opacity",
        options: &[("auto", "Auto"), ("50", "50%"), ("65", "65%"), ("80", "80%"), ("95", "95%")],
        default: "auto",
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Position {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IslandGeometry {
    pub position: Position,
    pub top_margin: u16,
    pub width: Option<u16>,
    pub height: Option<u16>,
}

impl Default for IslandGeometry {
    fn default() -> Self {
        Self { position: Position::Center, top_margin: 8, width: None, height: None }
    }
}

#[derive(Clone, Copy)]
pub enum Accent {
    Cyan,
    Blue,
    Violet,
}

#[derive(Clone, Copy)]
pub struct Appearance {
    pub glass: bool,
    pub glow: bool,
    pub reduce_motion: bool,
    pub accent: Accent,
    pub opacity: Option<u16>,
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            glass: GLASS_EFFECTS.default_on,
            glow: ACCENT_GLOW.default_on,
            reduce_motion: REDUCE_MOTION.default_on,
            accent: Accent::Cyan,
            opacity: None,
        }
    }
}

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
    pub always_on_top: bool,
    pub hide_in_fullscreen: bool,
    pub geometry: IslandGeometry,
    pub runtime: Runtime,
    pub widgets_paused: bool,
    pub island_clock: bool,
    pub island_battery: bool,
    pub widget_order: Vec<&'static str>,
    pub low_resource: bool,
    pub logging: bool,
    pub appearance: Appearance,
    pub background: Option<Background>,
    pub disabled: Vec<String>,
    pub overview_cards: Option<Vec<String>>,
    pub monitor: Option<String>,
}

#[derive(Clone, Copy)]
pub struct Runtime {
    pub island_enabled: bool,
    pub show_on_launch: bool,
    pub start_minimized: bool,
    pub background: bool,
    pub close_to_tray: bool,
    pub show_tray: bool,
}

impl Default for Runtime {
    fn default() -> Self {
        Self { island_enabled: ISLAND_ENABLED.default_on, show_on_launch: SHOW_ON_LAUNCH.default_on,
            start_minimized: START_MINIMIZED.default_on, background: RUN_BACKGROUND.default_on,
            close_to_tray: CLOSE_TO_TRAY.default_on, show_tray: SHOW_TRAY.default_on }
    }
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
        let number = |key: &str, min, max| {
            values.get(key).and_then(|value| value.parse::<u16>().ok()).map(|n| n.clamp(min, max))
        };

        Self {
            mascot: flag(MASCOT),
            minimal: flag(MINIMAL),
            desktop_clock: flag(DESKTOP_CLOCK),
            hide_from_capture: flag(HIDE_FROM_CAPTURE),
            check_for_updates: flag(CHECK_FOR_UPDATES),
            expand_on_hover: flag(EXPAND_ON_HOVER),
            always_on_top: flag(ALWAYS_ON_TOP),
            hide_in_fullscreen: flag(HIDE_IN_FULLSCREEN),
            runtime: Runtime { island_enabled: flag(ISLAND_ENABLED), show_on_launch: flag(SHOW_ON_LAUNCH),
                start_minimized: flag(START_MINIMIZED), background: flag(RUN_BACKGROUND),
                close_to_tray: flag(CLOSE_TO_TRAY), show_tray: flag(SHOW_TRAY) },
            widgets_paused: flag(PAUSE_WIDGETS),
            island_clock: flag(ISLAND_CLOCK),
            island_battery: flag(ISLAND_BATTERY),
            widget_order: ordered_widgets(values),
            low_resource: flag(LOW_RESOURCE),
            logging: flag(LOGGING),
            geometry: IslandGeometry {
                position: match values.get("island_position").map(String::as_str) {
                    Some("left") => Position::Left,
                    Some("right") => Position::Right,
                    _ => Position::Center,
                },
                top_margin: number("island_margin", 0, 100).unwrap_or(IslandGeometry::default().top_margin),
                width: number("island_width", 104, 360),
                height: number("island_height", 24, 52),
            },
            appearance: Appearance {
                glass: flag(GLASS_EFFECTS),
                glow: flag(ACCENT_GLOW),
                reduce_motion: flag(REDUCE_MOTION),
                accent: match values.get("island_accent").map(String::as_str) {
                    Some("blue") => Accent::Blue,
                    Some("violet") => Accent::Violet,
                    _ => Accent::Cyan,
                },
                opacity: number("glass_opacity", 45, 100),
            },
            background: values.get(BACKGROUND_KEY).and_then(|value| Background::ALL.into_iter().find(|bg| bg.key() == value)),
            disabled: disabled_features(values),
            overview_cards: list(CARDS_KEY),
            monitor: values.get("monitor").cloned(),
        }
    }
}

pub fn ordered_widgets(values: &BTreeMap<String, String>) -> Vec<&'static str> {
    let mut order = Vec::new();
    let saved = values.get(WIDGET_ORDER).map(String::as_str).unwrap_or_default();
    let widgets = pages::ALL_FEATURES.iter().filter(|feature| feature.id != "media");
    for id in saved.split(',').map(str::trim) {
        if let Some(feature) = widgets.clone().find(|feature| feature.id == id) {
            if !order.contains(&feature.id) { order.push(feature.id); }
        }
    }
    for feature in widgets { if !order.contains(&feature.id) { order.push(feature.id); } }
    order
}

pub fn disabled_features(values: &BTreeMap<String, String>) -> Vec<String> {
    let mut disabled: Vec<_> = values.get(pages::DISABLED_KEY).map(String::as_str).unwrap_or_default()
        .split(',').map(str::trim).filter(|id| !id.is_empty()).map(str::to_owned).collect();
    if !values.contains_key("widget_privacy_configured") {
        for id in PRIVACY_WIDGETS {
            if !disabled.iter().any(|key| key == id) { disabled.push(id.into()); }
        }
    }
    disabled
}

pub fn initialize_privacy() {
    if store::read_kv(SETTINGS_FILE).contains_key("widget_privacy_configured") { return; }
    let _ = store::update_kv(SETTINGS_FILE, |values| {
        let disabled = disabled_features(values);
        values.insert(pages::DISABLED_KEY.into(), disabled.join(","));
        values.insert("widget_privacy_configured".into(), "1".into());
    });
}

pub fn set(key: &str, value: &str) -> io::Result<()> {
    store::update_kv(SETTINGS_FILE, |settings| {
        settings.insert(key.into(), value.into());
    })
}

pub const BACKUP_FILE: &str = "settings-backup.ini";

pub fn backup() -> io::Result<()> {
    let current = store::try_read_kv(SETTINGS_FILE)?;
    store::write_kv(BACKUP_FILE, &current)
}

pub fn restore() -> io::Result<()> {
    if !store::data_dir().join(BACKUP_FILE).is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Create a settings backup first."));
    }
    let backup = store::try_read_kv(BACKUP_FILE)?;
    if backup.is_empty() { return Err(io::Error::new(io::ErrorKind::InvalidData, "The backup has no settings.")); }
    store::write_kv(SETTINGS_FILE, &backup)?;
    initialize_privacy();
    Ok(())
}

pub fn reset() -> io::Result<()> {
    let defaults = BTreeMap::from([
        (pages::DISABLED_KEY.into(), PRIVACY_WIDGETS.join(",")),
        ("widget_privacy_configured".into(), "1".into()),
    ]);
    store::write_kv(SETTINGS_FILE, &defaults)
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
        assert_eq!(&settings.disabled[..2], ["weather", "shelf"]);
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
        assert_eq!(settings.disabled, PRIVACY_WIDGETS);
        assert_eq!(settings.background.unwrap_or(Background::DEFAULT), Background::Translucent);
        assert!(settings.overview_cards.is_none());
        assert_eq!(settings.geometry, IslandGeometry::default());
        assert!(settings.always_on_top && settings.hide_in_fullscreen);
    }

    #[test]
    fn clamps_custom_island_dimensions() {
        let values = BTreeMap::from([
            ("island_position".into(), "right".into()),
            ("island_width".into(), "888".into()),
            ("island_height".into(), "1".into()),
            ("island_margin".into(), "24".into()),
        ]);
        assert_eq!(Settings::from_map(&values).geometry, IslandGeometry {
            position: Position::Right, top_margin: 24, width: Some(360), height: Some(24),
        });
    }

    #[test]
    fn widget_order_ignores_unknown_ids_and_avoids_duplicates() {
        let values = BTreeMap::from([(WIDGET_ORDER.into(), "weather,unknown,media,weather,focus".into())]);
        let order = ordered_widgets(&values);
        assert_eq!(&order[..2], ["weather", "focus"]);
        assert_eq!(order.len(), pages::ALL_FEATURES.len() - 1);
        assert!(!order.contains(&"media"));
    }
}
