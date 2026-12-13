//! Debounced local file signals. Confirmed hashes stay owned by the workspace store.

use crate::{fs_guard::AuthorizedPath, model::DiskVersion};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    num::NonZeroUsize,
    path::PathBuf,
    sync::mpsc,
    thread,
    time::Duration,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    ExternalChange,
    BaseUpdated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEvent {
    pub target_id: String,
    pub kind: EventKind,
    pub version: DiskVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Change {
    ExternalChange {
        target_id: String,
        observed_version: DiskVersion,
    },
    BaseUpdated {
        target_id: String,
        observed_version: DiskVersion,
    },
    WorkspaceChanged,
}

impl From<FileEvent> for Change {
    fn from(event: FileEvent) -> Self {
        match event.kind {
            EventKind::ExternalChange => Self::ExternalChange {
                target_id: event.target_id,
                observed_version: event.version,
            },
            EventKind::BaseUpdated => Self::BaseUpdated {
                target_id: event.target_id,
                observed_version: event.version,
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SequencedEvent {
    pub event_id: String,
    pub revision: u64,
    #[serde(flatten)]
    pub change: Change,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Replay<'a> {
    Events(Vec<&'a SequencedEvent>),
    ResyncRequired,
}

/// Process-local replay history. An unknown cursor requires a fresh workspace snapshot.
pub struct EventLog {
    epoch: String,
    sequence: u64,
    capacity: NonZeroUsize,
    cursor_before_history: String,
    events: VecDeque<SequencedEvent>,
}

impl EventLog {
    pub fn new(capacity: NonZeroUsize) -> io::Result<Self> {
        let epoch = crate::snapshot::new_id()?;
        Ok(Self {
            cursor_before_history: format!("{epoch}:0"),
            epoch,
            sequence: 0,
            capacity,
            events: VecDeque::new(),
        })
    }

    pub fn publish(&mut self, revision: u64, change: Change) {
        self.sequence += 1;
        if self.events.len() == self.capacity.get() {
            self.cursor_before_history = self.events.pop_front().expect("a full log").event_id;
        }
        self.events.push_back(SequencedEvent {
            event_id: format!("{}:{}", self.epoch, self.sequence),
            revision,
            change,
        });
    }

    pub fn cursor(&self) -> &str {
        self.events
            .back()
            .map_or(&self.cursor_before_history, |event| event.event_id.as_str())
    }

    pub fn replay_after(&self, cursor: &str) -> Replay<'_> {
        if cursor == self.cursor_before_history {
            return Replay::Events(self.events.iter().collect());
        }
        match self
            .events
            .iter()
            .position(|event| event.event_id == cursor)
        {
            Some(index) => Replay::Events(self.events.iter().skip(index + 1).collect()),
            None => Replay::ResyncRequired,
        }
    }
}

#[derive(Clone)]
struct Entry {
    path: AuthorizedPath,
    kind: EventKind,
    last_seen: DiskVersion,
}

pub struct FileMonitor {
    watcher: RecommendedWatcher,
    wakeups: mpsc::Receiver<notify::Result<notify::Event>>,
    entries: BTreeMap<String, Entry>,
    parents: BTreeMap<PathBuf, RecursiveMode>,
}

impl FileMonitor {
    pub fn new() -> notify::Result<Self> {
        let (send, wakeups) = mpsc::channel();
        let watcher = notify::recommended_watcher(move |event| {
            let _ = send.send(event);
        })?;
        Ok(Self {
            watcher,
            wakeups,
            entries: BTreeMap::new(),
            parents: BTreeMap::new(),
        })
    }

    pub fn watch(
        &mut self,
        id: String,
        path: AuthorizedPath,
        kind: EventKind,
        baseline: DiskVersion,
    ) -> notify::Result<()> {
        let parent = path
            .path()
            .parent()
            .ok_or_else(|| notify::Error::generic("missing watch parent"))?;
        let ancestor = parent
            .ancestors()
            .find(|path| path.is_dir())
            .ok_or_else(|| notify::Error::generic("missing watch directory"))?;
        let mode = if parent == ancestor {
            RecursiveMode::NonRecursive
        } else {
            RecursiveMode::Recursive
        };
        let previous = self.parents.get(ancestor).copied();
        if previous.is_none()
            || (previous == Some(RecursiveMode::NonRecursive) && mode == RecursiveMode::Recursive)
        {
            self.watcher.watch(ancestor, mode)?;
            self.parents.insert(ancestor.to_owned(), mode);
        }
        self.entries.insert(
            id,
            Entry {
                path,
                kind,
                last_seen: baseline,
            },
        );
        Ok(())
    }

    /// Call after a durable local commit, before consuming the debounced external events.
    pub fn note_committed(&mut self, id: &str, version: DiskVersion) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.last_seen = version;
        }
    }

    pub(crate) fn forget(&mut self, id: &str) {
        self.entries.remove(id);
    }

    /// Wait on the filesystem watcher and return each newly observed hash once.
    pub fn wait(&mut self, timeout: Duration) -> io::Result<Vec<FileEvent>> {
        match self.wakeups.recv_timeout(timeout) {
            Ok(event) => {
                event.map_err(io::Error::other)?;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(Vec::new()),
            Err(error) => return Err(io::Error::other(error)),
        }
        thread::sleep(Duration::from_millis(300));
        while let Ok(event) = self.wakeups.try_recv() {
            event.map_err(io::Error::other)?;
        }
        let mut events = Vec::new();
        for (id, entry) in &mut self.entries {
            let current = entry.path.inspect_same_parents()?;
            let version = DiskVersion::from_bytes(current.read_guarded()?.as_deref());
            if version != entry.last_seen {
                entry.last_seen = version.clone();
                events.push(FileEvent {
                    target_id: id.clone(),
                    kind: entry.kind,
                    version,
                });
            }
        }
        Ok(events)
    }
}
