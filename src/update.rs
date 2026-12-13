//! Checks GitHub for newer stable Ada releases.

use std::sync::Mutex;

use ada_core::worker::{self, Peek};
use ada_core::{http, store, theme};

const LATEST_RELEASE: &str = "https://api.github.com/repos/Yemresalcan/ada-notch/releases/latest";
const RELEASES_PAGE: &str = "https://github.com/Yemresalcan/ada-notch/releases";
const ANNOUNCED_FILE: &str = "update.txt";

#[derive(Clone)]
pub struct Update {
    pub version: String,
    pub url: String,
}

static AVAILABLE: Mutex<Option<Update>> = Mutex::new(None);

/// Parses a stable release tag or version.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    fn component(s: &str) -> Option<u32> {
        if !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        s.parse().ok()
    }

    let mut parts = s.strip_prefix('v').unwrap_or(s).split('.');
    let version = (component(parts.next()?)?, component(parts.next()?)?, component(parts.next()?)?);
    parts.next().is_none().then_some(version)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(latest), Some(current)) if latest > current)
}

pub fn available() -> Option<Update> {
    AVAILABLE.lock().ok()?.clone()
}

/// Checks in the background and announces each new release once.
pub fn check_now() {
    worker::spawn("update", || {
        let Ok(release) = http::get_json(LATEST_RELEASE) else { return };
        if release["draft"].as_bool() != Some(false) || release["prerelease"].as_bool() != Some(false) {
            return;
        }
        let Some((major, minor, patch)) = release["tag_name"].as_str().and_then(parse_version) else { return };
        // Normalized text, and a URL built here rather than trusting the response.
        let version = format!("{major}.{minor}.{patch}");
        if !is_newer(&version, env!("CARGO_PKG_VERSION")) {
            // e.g. the newer release was pulled again: drop the stale tray item.
            if let Ok(mut available) = AVAILABLE.lock() {
                *available = None;
            }
            return;
        }
        let url = format!("{RELEASES_PAGE}/tag/v{version}");
        let already_available = {
            let Ok(mut available) = AVAILABLE.lock() else { return };
            let seen = available.as_ref().is_some_and(|update| update.version == version);
            *available = Some(Update { version: version.clone(), url });
            seen
        };
        if already_available || store::read_text(ANNOUNCED_FILE).is_some_and(|v| v.trim() == version) {
            return;
        }
        let _ = store::write_text(ANNOUNCED_FILE, &version);
        worker::peek(Peek {
            icon: "\u{2B06}\u{FE0F}".to_string(),
            emoji: true,
            accent: theme::ACCENT,
            title: format!("Update available: Ada {version}"),
            body: format!("Tray menu > Download Ada {version}"),
            seconds: 8.0,
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stable_versions() {
        assert_eq!(parse_version("v0.2.1"), Some((0, 2, 1)));
        assert_eq!(parse_version("0.2.1"), Some((0, 2, 1)));
        for invalid in ["0.2.1-beta", "v0.1.13-preview.1", "garbage", "1.2", "1.2.3.4", "1.+2.3", "4294967296.0.0"] {
            assert_eq!(parse_version(invalid), None);
        }
    }

    #[test]
    fn compares_versions_numerically() {
        assert!(!is_newer("v0.2.0", "0.2.0"));
        assert!(!is_newer("v0.1.9", "0.2.0"));
        assert!(is_newer("v0.2.1", "0.2.0"));
        assert!(is_newer("1.10.0", "1.9.9"));
        assert!(!is_newer("v0.2.1-beta", "0.2.0"));
        assert!(!is_newer("v0.2.1", "garbage"));
    }
}
