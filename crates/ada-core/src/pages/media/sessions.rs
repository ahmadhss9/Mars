use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
};

use super::source_label;

pub(super) type SessionId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    pub id: SessionId,
    pub label: String,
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
}

impl Sessions {
    pub fn refresh(&mut self, manager: &Manager) {
        let current = manager.GetCurrentSession().ok();
        if let Ok((list, count)) = manager.GetSessions().and_then(|list| Ok((list.clone(), list.Size()?))) {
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
                let label = session.SourceAppUserModelId().map(|id| source_label(&id.to_string_lossy()))
                    .unwrap_or_else(|_| "Media app".into());
                self.entries.push(Entry { source: Source { id: self.next_id, label }, session });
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
