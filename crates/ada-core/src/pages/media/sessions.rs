use std::collections::HashMap;

use windows::core::{HSTRING, Interface};
use windows::ApplicationModel::AppInfo;
use windows::Foundation::Size;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
};
use windows::Win32::Foundation::SIZE;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, IShellItem, IShellItemImageFactory, KF_FLAG_DEFAULT, SHCreateItemInKnownFolder,
    SIGDN_NORMALDISPLAY, SIIGBF_ICONONLY,
};

use super::{images, source_label};
use crate::store::{self, SETTINGS_FILE};

pub(super) type SessionId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    pub id: SessionId,
    pub label: String,
    pub icon: Option<images::Image>,
}

struct Entry {
    source: Source,
    session: Session,
    app_id: String,
}

#[derive(Default)]
pub(super) struct Sessions {
    entries: Vec<Entry>,
    next_id: SessionId,
    current: Option<SessionId>,
    apps: HashMap<String, (String, Option<images::Image>)>,
    policy: Policy,
}

impl Sessions {
    pub fn load() -> Self {
        Self { policy: Policy::load(), ..Self::default() }
    }

    pub fn reload_policy(&mut self) -> bool {
        let policy = Policy::load();
        if policy == self.policy { return false; }
        self.entries.retain(|entry| !policy.excludes(&entry.app_id, &entry.source.label));
        self.policy = policy;
        true
    }

    pub fn refresh(&mut self, manager: &Manager) {
        let current = manager.GetCurrentSession().ok();
        if let Ok((list, count)) = manager.GetSessions().and_then(|list| list.Size().map(|count| (list, count))) {
            let mut sessions: Vec<_> = (0..count).filter_map(|index| list.GetAt(index).ok()).collect();
            if let Some(current) = &current {
                if !sessions.contains(current) {
                    sessions.push(current.clone());
                }
            }
            self.entries.retain(|entry| sessions.contains(&entry.session));
            for session in sessions {
                // WinRT identity distinguishes simultaneous sessions from the same application.
                if self.entries.iter().any(|entry| entry.session == session) {
                    continue;
                }
                let app = session.SourceAppUserModelId().unwrap_or_default();
                let app_id = app.to_string_lossy();
                if self.policy.excludes(&app_id, &source_label(&app_id)) {
                    continue;
                }
                if self.apps.len() >= 32 && !self.apps.contains_key(&app_id) {
                    self.apps.clear();
                }
                let (label, icon) = self.apps.entry(app_id.clone()).or_insert_with(|| app_identity(&app)).clone();
                if self.policy.excludes(&app_id, &label) {
                    continue;
                }
                self.next_id += 1;
                self.entries.push(Entry { source: Source { id: self.next_id, label, icon }, session, app_id });
            }
        }
        self.current = current.and_then(|current| {
            self.entries.iter().find(|entry| entry.session == current).map(|entry| entry.source.id)
        });
    }

    pub fn sources(&self) -> Vec<Source> {
        self.entries.iter().map(|entry| entry.source.clone()).collect()
    }

    pub fn active(&self, selection: Option<SessionId>) -> Option<(SessionId, &Session)> {
        let entry = selection.and_then(|id| self.entries.iter().find(|entry| entry.source.id == id))
            .or_else(|| self.automatic())?;
        Some((entry.source.id, &entry.session))
    }

    fn automatic(&self) -> Option<&Entry> {
        let current = self.current.and_then(|id| self.entries.iter().find(|entry| entry.source.id == id));
        if let Some(preferred) = &self.policy.preferred {
            let matches = |entry: &&Entry| Policy::matches(preferred, &entry.app_id, &entry.source.label);
            if let Some(entry) = current.filter(matches).or_else(|| self.entries.iter().find(matches)) {
                return Some(entry);
            }
        }
        current.or_else(|| self.entries.first())
    }

    pub fn contains(&self, id: SessionId) -> bool {
        self.entries.iter().any(|entry| entry.source.id == id)
    }
}

#[derive(Default, PartialEq, Eq)]
struct Policy {
    preferred: Option<String>,
    excluded: Vec<String>,
}

impl Policy {
    fn load() -> Self {
        let settings = store::read_kv(SETTINGS_FILE);
        let preferred = settings.get("media_preferred_app").filter(|value| !value.trim().is_empty())
            .map(|value| value.trim().to_lowercase());
        let excluded = settings.get("media_excluded_apps").map_or_else(Vec::new, |list| {
            list.split(',').map(str::trim).filter(|value| !value.is_empty()).map(str::to_lowercase).collect()
        });
        Self { preferred, excluded }
    }

    fn excludes(&self, app_id: &str, app_name: &str) -> bool {
        self.excluded.iter().any(|excluded| Self::matches(excluded, app_id, app_name))
    }

    fn matches(value: &str, app_id: &str, app_name: &str) -> bool {
        value == app_id.to_lowercase() || value == app_name.to_lowercase()
            || value == source_label(app_id).to_lowercase()
    }
}

pub(super) fn browser_app(id: &str) -> Option<(&'static str, &'static str)> {
    let id = id.to_ascii_lowercase();
    if id == "msedge" || id.starts_with("msedge.") || id.starts_with("microsoft.microsoftedge_") {
        Some(("MSEdge", "Microsoft Edge"))
    } else if id == "chrome" || id.starts_with("chrome.") {
        Some(("Chrome", "Google Chrome"))
    } else {
        None
    }
}

fn app_identity(id: &HSTRING) -> (String, Option<images::Image>) {
    let app_id = id.to_string_lossy();
    let (mut name, mut icon) = if app_id.is_empty() || app_id.contains(['\\', '/']) {
        (None, None)
    } else {
        registered_identity(id)
    };
    // Chromium uses per-site/profile IDs for web apps. Use the browser's registered icon
    // when that more specific identity has no entry in the Windows Apps folder.
    if let Some((canonical, _)) = browser_app(&app_id) {
        if icon.is_none() && !app_id.eq_ignore_ascii_case(canonical) {
            let (fallback_name, fallback_icon) = registered_identity(&HSTRING::from(canonical));
            name = name.or(fallback_name);
            icon = fallback_icon;
        }
    }
    (name.unwrap_or_else(|| source_label(&app_id)), icon)
}

fn registered_identity(id: &HSTRING) -> (Option<String>, Option<images::Image>) {
    let display = AppInfo::GetFromAppUserModelId(id).and_then(|app| app.DisplayInfo()).ok();
    let mut name = display.as_ref().and_then(|info| info.DisplayName().ok()).map(|value| value.to_string_lossy());
    let mut icon = display.as_ref()
        .and_then(|info| info.GetLogo(Size { Width: 48.0, Height: 48.0 }).ok())
        .and_then(|logo| logo.cast().ok())
        .and_then(|logo| images::read_stream(logo, 128 * 1024))
        .and_then(|bytes| images::logo(&bytes).ok());

    if name.as_ref().is_none_or(|name| name.is_empty()) || icon.is_none() {
        unsafe {
            let item = SHCreateItemInKnownFolder::<_, IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, id);
            if let Ok(item) = item {
                if name.as_ref().is_none_or(|name| name.is_empty()) {
                    if let Ok(value) = item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                        name = value.to_string().ok();
                        CoTaskMemFree(Some(value.0.cast()));
                    }
                }
                if icon.is_none() {
                    icon = item.cast::<IShellItemImageFactory>()
                        .and_then(|factory| factory.GetImage(SIZE { cx: 48, cy: 48 }, SIIGBF_ICONONLY))
                        .and_then(images::shell_icon).ok();
                }
            }
        }
    }

    (name.filter(|name| !name.is_empty()), icon)
}

#[cfg(test)]
mod tests {
    use super::Policy;

    #[test]
    fn rules_match_app_ids_and_readable_names() {
        let policy = Policy { preferred: None, excluded: vec!["spotify.exe".into(), "google chrome".into()] };
        assert!(policy.excludes("Spotify.exe", "Spotify"));
        assert!(policy.excludes("Chrome.App.123", "Chrome"));
        assert!(!policy.excludes("MSEdge", "Microsoft Edge"));
    }

    #[test]
    fn names_profile_specific_browser_sessions() {
        use super::source_label;
        assert_eq!(source_label("MSEdge.127.0.0.1_/.edgeprofile.Default"), "Microsoft Edge");
        assert_eq!(source_label("Chrome._crx_local/profile.Default"), "Google Chrome");
        assert_eq!(source_label(r"C:\Apps\Spotify.exe"), "Spotify");
    }
}
