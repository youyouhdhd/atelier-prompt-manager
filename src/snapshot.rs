//! Raw-byte file snapshots and versioned configuration checkpoints.

use crate::model::{BoardItem, DiskVersion, Piece, StoreError, Workspace, WorkspaceStore};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone)]
pub struct Snapshots {
    root: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotKind {
    Origin,
    Automatic,
    Manual,
    Rescue,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileSnapshot {
    pub id: String,
    pub note: String,
    pub created_at_ms: u128,
    pub kind: SnapshotKind,
    pub version: DiskVersion,
    pub bytes: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) managed: Option<crate::compiler::ManagedRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GlobalCheckpoint {
    items: Vec<BoardItem>,
    pieces: BTreeMap<String, Piece>,
    #[serde(default)]
    model_patches: crate::patches::ModelPatches,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    imported_sources: BTreeMap<String, crate::rule_import::Source>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckpointMetadata {
    pub id: String,
    pub note: String,
    pub created_at_ms: u128,
    pub kind: SnapshotKind,
}

#[derive(Serialize, Deserialize)]
struct Checkpoint<T> {
    metadata: CheckpointMetadata,
    payload: T,
}

impl Snapshots {
    pub fn new(data: &Path) -> Self {
        Self {
            root: data.join("snapshots"),
        }
    }

    pub fn freeze_origin(&self, id: &str, bytes: Option<&[u8]>) -> io::Result<FileSnapshot> {
        let path = self.file_dir(id)?.join("origin.json");
        match read_snapshot(&path) {
            Ok(snapshot) => Ok(snapshot),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let origin = file_snapshot(
                    "origin".to_owned(),
                    SnapshotKind::Origin,
                    bytes,
                    "original target",
                );
                match save_new(&path, &origin) {
                    Ok(()) => Ok(origin),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        read_snapshot(&path)
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    pub fn save_file(
        &self,
        id: &str,
        kind: SnapshotKind,
        bytes: Option<&[u8]>,
        note: &str,
    ) -> io::Result<FileSnapshot> {
        self.save_file_with_range(id, kind, bytes, note, None)
    }

    pub(crate) fn save_file_with_range(
        &self,
        id: &str,
        kind: SnapshotKind,
        bytes: Option<&[u8]>,
        note: &str,
        managed: Option<crate::compiler::ManagedRange>,
    ) -> io::Result<FileSnapshot> {
        if kind == SnapshotKind::Origin {
            return Err(invalid("use freeze_origin for permanent snapshots"));
        }
        let directory = self.file_dir(id)?;
        let mut snapshot = file_snapshot(new_id()?, kind, bytes, note);
        snapshot.managed = managed;
        save_new(&directory.join(format!("{}.json", snapshot.id)), &snapshot)?;
        if matches!(kind, SnapshotKind::Automatic | SnapshotKind::Rescue) {
            let mut automatic: Vec<_> = self
                .list_files(id)?
                .into_iter()
                .filter(|item| matches!(item.kind, SnapshotKind::Automatic | SnapshotKind::Rescue))
                .collect();
            automatic.sort_by(|a, b| b.id.cmp(&a.id));
            for record in automatic.into_iter().skip(50) {
                if record.id != snapshot.id {
                    fs::remove_file(directory.join(format!("{}.json", record.id)))?;
                }
            }
        }
        Ok(snapshot)
    }

    pub fn read_file(&self, target: &str, id: &str) -> io::Result<FileSnapshot> {
        check_id(id)?;
        read_snapshot(&self.file_dir(target)?.join(format!("{id}.json")))
    }

    pub fn list_files(&self, id: &str) -> io::Result<Vec<FileSnapshot>> {
        list_json(&self.file_dir(id)?)?
            .into_iter()
            .map(|path| read_snapshot(&path))
            .collect()
    }

    pub fn save_global(&self, workspace: &Workspace) -> io::Result<String> {
        self.save_global_as(workspace, SnapshotKind::Manual, "")
    }

    pub(crate) fn save_global_as(
        &self,
        workspace: &Workspace,
        kind: SnapshotKind,
        note: &str,
    ) -> io::Result<String> {
        let mut pieces = BTreeMap::new();
        for item in &workspace.global_items {
            if let Some(id) = &item.piece_id {
                let piece = workspace
                    .pieces
                    .get(id)
                    .ok_or_else(|| invalid("missing global reference"))?;
                pieces.insert(id.clone(), piece.clone());
            }
        }
        self.save_configuration(
            "global",
            &GlobalCheckpoint {
                items: workspace.global_items.clone(),
                model_patches: workspace
                    .model_patches
                    .for_pieces(|id| pieces.contains_key(id)),
                imported_sources: workspace
                    .imported_sources
                    .iter()
                    .filter(|(id, _)| pieces.contains_key(*id))
                    .map(|(id, source)| (id.clone(), source.clone()))
                    .collect(),
                pieces,
            },
            kind,
            note,
        )
    }

    pub fn restore_global(&self, store: &mut WorkspaceStore, id: &str) -> Result<u64, StoreError> {
        let checkpoint: GlobalCheckpoint = self.read_configuration("global", id)?;
        let mut draft = store.view()?.clone();
        self.save_global_as(&draft, SnapshotKind::Rescue, "恢复前的全局基线")?;
        let current_guards = draft.model_patches.clone();
        let mut restored_ids = BTreeMap::new();
        for (id, mut historical) in checkpoint.pieces {
            let current = draft.pieces.get(&id);
            let mapped = match current {
                Some(piece) if piece == &historical => id.clone(),
                None => {
                    draft.pieces.insert(id.clone(), historical);
                    id.clone()
                }
                Some(_) => {
                    let new = new_id()?;
                    historical.id = new.clone();
                    draft.pieces.insert(new.clone(), historical);
                    new
                }
            };
            if !draft.model_patches.patches.contains_key(&mapped) {
                let source = if current_guards.patches.contains_key(&id) {
                    &current_guards
                } else {
                    &checkpoint.model_patches
                };
                draft.model_patches.copy_guard_from(source, &id, &mapped)?;
            }
            if let Some(source) = draft
                .imported_sources
                .get(&id)
                .or_else(|| checkpoint.imported_sources.get(&id))
                .cloned()
            {
                draft.imported_sources.insert(mapped.clone(), source);
            }
            restored_ids.insert(id, mapped);
        }
        draft.global_items = checkpoint.items;
        for item in &mut draft.global_items {
            if let Some(id) = item.piece_id.as_mut() {
                *id = restored_ids
                    .get(id)
                    .ok_or_else(|| invalid("invalid global checkpoint"))?
                    .clone();
            }
        }
        store.restore_checkpoint(draft.revision, draft)
    }

    pub fn save_workspace(&self, workspace: &Workspace) -> io::Result<String> {
        self.save_workspace_as(workspace, SnapshotKind::Manual, "")
    }

    pub(crate) fn save_workspace_as(
        &self,
        workspace: &Workspace,
        kind: SnapshotKind,
        note: &str,
    ) -> io::Result<String> {
        self.save_configuration("workspace", workspace, kind, note)
    }

    pub(crate) fn list_configuration(&self, scope: &str) -> io::Result<Vec<String>> {
        list_json(&self.root.join(scope))?
            .into_iter()
            .map(|path| {
                path.file_stem()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("invalid checkpoint filename"))
            })
            .collect()
    }

    pub(crate) fn configuration_body(
        &self,
        scope: &str,
        id: &str,
    ) -> io::Result<serde_json::Value> {
        self.read_configuration(scope, id)
    }

    pub(crate) fn configuration_metadata(
        &self,
        scope: &str,
        id: &str,
    ) -> io::Result<CheckpointMetadata> {
        check_id(id)?;
        let value: serde_json::Value =
            read_json(&self.root.join(scope).join(format!("{id}.json")))?;
        if let Some(metadata) = value.get("metadata") {
            let metadata: CheckpointMetadata = serde_json::from_value(metadata.clone())?;
            if metadata.id != id {
                return Err(invalid("configuration snapshot identity mismatch"));
            }
            return Ok(metadata);
        }
        let ms = id
            .split('-')
            .next()
            .and_then(|n| n.parse::<u128>().ok())
            .unwrap_or_default()
            / 1_000_000;
        Ok(CheckpointMetadata {
            id: id.to_owned(),
            note: String::new(),
            created_at_ms: ms,
            kind: SnapshotKind::Manual,
        })
    }

    pub fn restore_workspace(
        &self,
        store: &mut WorkspaceStore,
        id: &str,
    ) -> Result<u64, StoreError> {
        let mut historical: Workspace = self.read_configuration("workspace", id)?;
        if let Ok(current) = store.view() {
            self.save_workspace_as(current, SnapshotKind::Rescue, "恢复前的全库配置")?;
            if historical.schema_version == 1 {
                historical.model_patches = current
                    .model_patches
                    .for_pieces(|id| historical.pieces.contains_key(id));
            }
            // The current local authorization remains the authority for a historical draft.
            for (id, config) in &mut historical.agent_configs {
                if let Some(live) = current.agent_configs.get(id) {
                    config.verified_cli.clone_from(&live.verified_cli);
                    config.capability.clone_from(&live.capability);
                    config.user_file.clone_from(&live.user_file);
                    if live.custom {
                        config.project_file.clone_from(&live.project_file);
                    }
                }
            }
            for (id, live) in current
                .agent_configs
                .iter()
                .filter(|(_, config)| config.custom)
            {
                // Configuration restore cannot revoke an extant target's owning profile.
                if !historical.agent_configs.contains_key(id)
                    && store
                        .registry()?
                        .owned_targets()
                        .any(|target| target.owner.rsplit(':').next() == Some(id))
                {
                    historical.agent_configs.insert(id.clone(), live.clone());
                    historical
                        .agent_states
                        .insert(id.clone(), Default::default());
                }
            }
            store.restore_checkpoint(current.revision, historical)
        } else {
            store.recover_corrupt(historical)?;
            Ok(store.view()?.revision)
        }
    }

    fn save_configuration(
        &self,
        scope: &str,
        value: &impl Serialize,
        kind: SnapshotKind,
        note: &str,
    ) -> io::Result<String> {
        let id = new_id()?;
        let metadata = CheckpointMetadata {
            id: id.clone(),
            note: note.to_owned(),
            created_at_ms: elapsed().as_millis(),
            kind,
        };
        let document = Checkpoint {
            metadata,
            payload: value,
        };
        save_new(&self.root.join(scope).join(format!("{id}.json")), &document)?;
        Ok(id)
    }

    fn read_configuration<T: DeserializeOwned>(&self, scope: &str, id: &str) -> io::Result<T> {
        check_id(id)?;
        let value: serde_json::Value =
            read_json(&self.root.join(scope).join(format!("{id}.json")))?;
        if value.get("metadata").is_some() {
            let configuration: Checkpoint<T> = serde_json::from_value(value)?;
            if configuration.metadata.id != id {
                return Err(invalid("configuration snapshot identity mismatch"));
            }
            Ok(configuration.payload)
        } else {
            Ok(serde_json::from_value(value)?)
        }
    }

    fn file_dir(&self, id: &str) -> io::Result<PathBuf> {
        check_id(id)?;
        Ok(self.root.join("files").join(id))
    }
}

fn file_snapshot(id: String, kind: SnapshotKind, bytes: Option<&[u8]>, note: &str) -> FileSnapshot {
    FileSnapshot {
        id,
        managed: None,
        kind,
        note: note.to_owned(),
        created_at_ms: elapsed().as_millis(),
        version: DiskVersion::from_bytes(bytes),
        bytes: bytes.map(<[u8]>::to_vec),
    }
}

fn read_snapshot(path: &Path) -> io::Result<FileSnapshot> {
    let value: FileSnapshot = read_json(path)?;
    if value.version != DiskVersion::from_bytes(value.bytes.as_deref()) {
        return Err(invalid("snapshot hash mismatch"));
    }
    Ok(value)
}

pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_reader(io::BufReader::new(fs::File::open(path)?)).map_err(io::Error::other)
}

pub(crate) fn save_new(path: &Path, value: &impl Serialize) -> io::Result<()> {
    save_json(path, value, false)
}

pub(crate) fn save_json(path: &Path, value: &impl Serialize, replace: bool) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("no parent for application data"))?;
    fs::create_dir_all(parent)?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(stage.as_file_mut(), value).map_err(io::Error::other)?;
    stage.write_all(b"\n")?;
    stage.as_file().sync_all()?;
    if replace {
        stage.persist(path)
    } else {
        stage.persist_noclobber(path)
    }
    .map_err(|error| error.error)?;
    Ok(())
}

pub(crate) fn list_json(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|value| value == "json") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

pub(crate) fn check_id(id: &str) -> io::Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(invalid("invalid snapshot or operation ID"));
    }
    Ok(())
}

pub(crate) fn new_id() -> io::Result<String> {
    let mut entropy = [0; 16];
    getrandom::fill(&mut entropy).map_err(|error| io::Error::other(error.to_string()))?;
    let random = entropy
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("{:030}-{random}", elapsed().as_nanos()))
}

fn elapsed() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
