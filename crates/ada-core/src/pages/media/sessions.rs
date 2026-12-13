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
}

#[derive(Default)]
pub(super) struct Sessions {
    entries: Vec<Entry>,
    next_id: SessionId,
    current: Option<SessionId>,
    apps: HashMap<String, (String, Option<images::Image>)>,
}

impl Sessions {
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
                self.next_id += 1;
                let app = session.SourceAppUserModelId().unwrap_or_default();
                if self.apps.len() >= 32 && !self.apps.contains_key(&app.to_string_lossy()) {
                    self.apps.clear();
                }
                let (label, icon) = self.apps.entry(app.to_string_lossy()).or_insert_with(|| app_identity(&app)).clone();
                self.entries.push(Entry { source: Source { id: self.next_id, label, icon }, session });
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
        let id = selection.filter(|id| self.contains(*id)).or(self.current)
            .or_else(|| self.entries.first().map(|entry| entry.source.id))?;
        self.entries.iter().find(|entry| entry.source.id == id).map(|entry| (id, &entry.session))
    }

    pub fn contains(&self, id: SessionId) -> bool {
        self.entries.iter().any(|entry| entry.source.id == id)
    }
}

fn app_identity(id: &HSTRING) -> (String, Option<images::Image>) {
    let app_id = id.to_string_lossy();
    if app_id.is_empty() || app_id.contains(['\\', '/']) {
        return (source_label(&app_id), None);
    }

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

    (name.filter(|name| !name.is_empty()).unwrap_or_else(|| source_label(&app_id)), icon)
}
