//! Confirmation-bound rule-file writes, recovery, and explicit conflict resolution.

use crate::{
    compiler::{
        self, CompileError, FileAction, FileInput, Inclusion, ManagedRange, Preview, ProjectInputs,
        Source,
    },
    conflict::{self, ConflictReview, DiffLine, ManagedSection},
    fs_guard::{ApprovedRoot, AuthorizedPath, persist_staged},
    git_exclude::{GitError, GitExclude},
    model::{
        BoardItem, DiskVersion, Piece, PieceLayer, ProjectMode, RegisteredTarget, StoreError,
        Workspace, WorkspaceStore,
    },
    snapshot::{self, SnapshotKind, Snapshots},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub enum FileError {
    Io(io::Error),
    Store(StoreError),
    Git(GitError),
    Compile(CompileError),
    ExternalModified {
        actual: DiskVersion,
        diff: Vec<DiffLine>,
    },
    BaseChanged,
    PreviewStale,
    DependencyPending,
    OperationReused,
    UnresolvedJournal,
    PathOutOfScope,
    SharedPathUnavailable,
    ConflictAmbiguous,
    UnsafeDelete,
}

impl FileError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ExternalModified { .. } => "EXTERNAL_MODIFIED",
            Self::BaseChanged => "BASE_CHANGED",
            Self::PreviewStale => "PREVIEW_STALE",
            Self::Store(StoreError::Stale) => "WORKSPACE_STALE",
            Self::Store(StoreError::AdapterShadowed) => "ADAPTER_SHADOWED",
            Self::Git(GitError::Tracked) => "TARGET_TRACKED",
            Self::Git(GitError::Unavailable) => "GIT_UNAVAILABLE",
            Self::Git(_) => "GIT_PROTECTION_FAILED",
            Self::Compile(CompileError::MarkerCorrupted) => "MARKER_CORRUPTED",
            Self::DependencyPending => "DEPENDENCY_PENDING",
            Self::OperationReused => "OPERATION_REUSED",
            Self::UnresolvedJournal => "RECOVERY_REQUIRED",
            Self::PathOutOfScope => "PATH_OUT_OF_SCOPE",
            Self::SharedPathUnavailable => "SHARED_PATH_UNAVAILABLE",
            Self::ConflictAmbiguous => "CONFLICT_AMBIGUOUS",
            Self::UnsafeDelete => "TARGET_PROTECTED",
            Self::Compile(_) => "INVALID_RULE_CONTENT",
            Self::Store(_) => "TARGET_PROTECTED",
            Self::Io(_) => "FILE_IO",
        }
    }
}
impl std::fmt::Display for FileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{}: {e}", self.code()),
            Self::Store(e) => write!(f, "{}: {e}", self.code()),
            Self::Compile(e) => write!(f, "{}: {e}", self.code()),
            Self::Git(e) => write!(f, "{}: {e}", self.code()),
            _ => f.write_str(self.code()),
        }
    }
}
impl std::error::Error for FileError {}

impl From<io::Error> for FileError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<StoreError> for FileError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}
impl From<GitError> for FileError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}
impl From<CompileError> for FileError {
    fn from(value: CompileError) -> Self {
        Self::Compile(value)
    }
}

pub enum Request<'a> {
    Compile,
    ReplaceExternal(&'a DiskVersion),
    MergeTeam(&'a DiskVersion),
    Repair {
        reviewed: &'a DiskVersion,
        corrected: &'a [u8],
    },
    Restore {
        snapshot: &'a str,
        reviewed: &'a DiskVersion,
    },
    Detach {
        reviewed: &'a DiskVersion,
    },
    Absorb {
        reviewed: &'a DiskVersion,
    },
    Reconcile {
        reviewed: &'a DiskVersion,
        edits: &'a [ReviewedEdit],
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedEdit {
    pub uid: String,
    /// A missing body disables the local reference; a replacement becomes a private piece.
    pub body: Option<String>,
}

#[derive(Debug)]
pub struct Plan {
    id: String,
    expires: Instant,
    revision: u64,
    target_id: String,
    target: AuthorizedPath,
    before: DiskVersion,
    base: Option<(AuthorizedPath, DiskVersion)>,
    confirmed_base: Option<DiskVersion>,
    dependencies: Vec<(AuthorizedPath, DiskVersion)>,
    projected_dependencies: Vec<String>,
    output: Option<Vec<u8>>,
    managed: Option<ManagedRange>,
    sections: Vec<(String, String)>,
    managed_ids: Vec<String>,
    draft: Option<Workspace>,
    detach: bool,
    exclusive: bool,
    changes: Vec<DiffLine>,
    preview: Option<Preview>,
    before_text: Option<String>,
    had_managed_rules: bool,
}

impl Plan {
    pub fn had_managed_rules(&self) -> bool {
        self.had_managed_rules
    }
    pub fn changes(&self) -> &[DiffLine] {
        &self.changes
    }
    pub fn target_version(&self) -> &DiskVersion {
        &self.before
    }
    pub fn result_version(&self) -> DiskVersion {
        DiskVersion::from_bytes(self.output.as_deref())
    }
    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }
    pub fn before_text(&self) -> Option<&str> {
        self.before_text.as_deref()
    }
    pub fn result_text(&self) -> Option<&str> {
        self.output
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
    }
    pub fn target_id(&self) -> &str {
        &self.target_id
    }
    pub(crate) fn projected_dependencies(&self) -> &[String] {
        &self.projected_dependencies
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Receipt {
    pub target_id: String,
    pub version: DiskVersion,
    pub snapshot_id: String,
    pub changed: bool,
    pub recovered: bool,
    pub ignore_cleanup_pending: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum State {
    Prepared,
    Committed,
    Aborted,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Journal {
    stamp: String,
    plan: String,
    revision: u64,
    before: DiskVersion,
    base: Option<DiskVersion>,
    output: Option<Vec<u8>>,
    #[serde(default)]
    managed: Option<ManagedRange>,
    sections: Vec<(String, String)>,
    managed_ids: Vec<String>,
    draft: Option<Workspace>,
    detach: bool,
    exclusive: bool,
    receipt: Receipt,
    state: State,
}

impl Journal {
    fn locate(&self, observed: &[u8]) -> Result<Option<ManagedRange>, FileError> {
        let Some(range) = self.managed else {
            return Ok(None);
        };
        let old = self.output.as_deref().ok_or(FileError::ConflictAmbiguous)?;
        Ok(Some(
            range
                .locate(old, observed)
                .map_err(|_| FileError::ConflictAmbiguous)?,
        ))
    }
}

pub struct FileEngine {
    snapshots: Snapshots,
    journals: PathBuf,
    locks: PathBuf,
    isolated: Option<ApprovedRoot>,
}

struct Scope<'a> {
    agent: &'a str,
    project: Option<(&'a str, ApprovedRoot)>,
}

impl FileEngine {
    pub fn new(data: &Path) -> Self {
        Self {
            snapshots: Snapshots::new(data),
            journals: data.join("file-journal"),
            locks: data.join("file-locks"),
            isolated: None,
        }
    }

    /// Explicit test mode is bounded to an existing local root, including the state directory.
    pub fn isolated(data: &Path, root: ApprovedRoot) -> Result<Self, FileError> {
        let data = ApprovedRoot::approve(data)?;
        if !data.path().starts_with(root.path()) {
            return Err(FileError::PathOutOfScope);
        }
        let mut engine = Self::new(data.path());
        engine.isolated = Some(root);
        Ok(engine)
    }

    pub fn snapshots(&self) -> &Snapshots {
        &self.snapshots
    }

    pub(crate) fn owns_generated_file(
        &self,
        store: &WorkspaceStore,
        id: &str,
        observed: &DiskVersion,
    ) -> bool {
        store
            .registry()
            .ok()
            .and_then(|registry| registry.get(id))
            .is_some_and(|entry| {
                !entry.originally_existed
                    && entry.confirmed.as_ref() == Some(observed)
                    && self
                        .last_confirmed(entry)
                        .ok()
                        .flatten()
                        .is_some_and(|record| record.exclusive && record.output.is_some())
            })
    }

    pub fn capture_file(
        &self,
        store: &WorkspaceStore,
        id: &str,
        note: &str,
    ) -> Result<String, FileError> {
        let target = store.registry()?.inspect_target(id)?;
        self.check_isolated(&target)?;
        let current = target.read_guarded()?;
        let registered = store.registry()?.get(id).ok_or(StoreError::UnknownTarget)?;
        let managed = self
            .current_range(registered, current.as_deref())
            .ok()
            .flatten();
        Ok(self
            .snapshots
            .save_file_with_range(id, SnapshotKind::Manual, current.as_deref(), note, managed)?
            .id)
    }

    pub fn inspect_conflict(
        &self,
        store: &WorkspaceStore,
        id: &str,
    ) -> Result<(DiskVersion, ConflictReview), FileError> {
        let registered = store.registry()?.get(id).ok_or(StoreError::UnknownTarget)?;
        let target = store.registry()?.inspect_target(id)?;
        self.check_isolated(&target)?;
        let observed = target.read_guarded()?;
        let baseline = self.last_confirmed(registered)?;
        let old = baseline
            .as_ref()
            .and_then(|entry| entry.output.as_deref())
            .unwrap_or_default();
        let sections: Vec<_> = baseline
            .as_ref()
            .map(|entry| {
                entry
                    .sections
                    .iter()
                    .map(|(uid, text)| ManagedSection {
                        uid: uid.clone(),
                        text: text.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let current = observed.as_deref().unwrap_or_default();
        let observed_range = baseline
            .as_ref()
            .map(|entry| entry.locate(current))
            .transpose()?
            .flatten();
        let report = conflict::review_with_ranges(
            old,
            current,
            &sections,
            baseline.as_ref().and_then(|entry| entry.managed),
            observed_range,
        )?;
        Ok((DiskVersion::from_bytes(observed.as_deref()), report))
    }

    pub fn plan(
        &self,
        store: &WorkspaceStore,
        id: &str,
        request: Request<'_>,
    ) -> Result<Plan, FileError> {
        self.plan_projected(store, id, request, &BTreeMap::new())
    }

    /// Existing project instructions also load alongside the user file for this Agent.
    pub(crate) fn project_native_sources(
        &self,
        store: &WorkspaceStore,
        workspace: &crate::model::Workspace,
        agent: &str,
    ) -> Result<Vec<(AuthorizedPath, DiskVersion, bool)>, FileError> {
        let cfg = &workspace.agent_configs[agent];
        let board = &workspace.agent_states[agent];
        let sources: Vec<_> = workspace
            .global_items
            .iter()
            .chain(&board.items)
            .filter(|item| !board.paused && item.enabled)
            .filter_map(|item| item.piece_id.as_ref())
            .filter_map(|id| workspace.imported_sources.get(id))
            .filter(|source| !source.is_global())
            .collect();
        if sources.is_empty() {
            return Ok(Vec::new());
        }
        let registry = store.registry()?;
        let mut result = Vec::new();
        for project in workspace
            .projects
            .values()
            .filter(|p| p.enabled_agents.contains(agent))
        {
            let Some(entry) = registry.for_binding(&format!("proj:{}:{agent}", project.id)) else {
                continue;
            };
            let target = registry.inspect_target(&entry.target_id)?;
            let base = cfg
                .base_file
                .as_deref()
                .filter(|_| !cfg.uses_project_file_in_place())
                .map(|path| target.root().authorize(path))
                .transpose()?;
            let local = matches!(
                cfg.project_mode,
                ProjectMode::AdditiveLocal | ProjectMode::ManagedBlock
            )
            .then_some(target);
            for file in base.into_iter().chain(local) {
                if sources.iter().any(|source| source.matches(&file)) {
                    self.check_isolated(&file)?;
                    let bytes = file.read_guarded()?;
                    let managed = if file.aliases(&entry.path) {
                        self.current_range(entry, bytes.as_deref())?
                    } else {
                        None
                    };
                    let native =
                        compiler::native_file_with_range(Some(&file), bytes.as_deref(), managed)
                            .is_some();
                    result.push((file, DiskVersion::from_bytes(bytes.as_deref()), native));
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn plan_projected(
        &self,
        store: &WorkspaceStore,
        id: &str,
        request: Request<'_>,
        projected: &BTreeMap<String, &Plan>,
    ) -> Result<Plan, FileError> {
        self.assert_no_pending(id)?;
        let registry = store.registry()?;
        let registered = registry.get(id).ok_or(StoreError::UnknownTarget)?;
        let target = registry.inspect_target(id)?;
        target.revalidate_for_write()?;
        let scope = self.scope(store, registered, &target)?;
        self.git(&scope, &target)?;
        let before = target.read_guarded()?;
        let before_version = DiskVersion::from_bytes(before.as_deref());
        let reviewed = match request {
            Request::ReplaceExternal(version)
            | Request::Repair {
                reviewed: version, ..
            }
            | Request::Restore {
                reviewed: version, ..
            }
            | Request::Detach { reviewed: version }
            | Request::Absorb { reviewed: version }
            | Request::Reconcile {
                reviewed: version, ..
            } => Some(version),
            Request::Compile | Request::MergeTeam(_) => registered.confirmed.as_ref(),
        };
        if reviewed != Some(&before_version) {
            let last = self.last_confirmed(registered)?;
            let old = last
                .as_ref()
                .and_then(|entry| entry.output.as_deref())
                .unwrap_or_default();
            let diff =
                conflict::rule_diff(old, before.as_deref().unwrap_or_default()).unwrap_or_default();
            return Err(FileError::ExternalModified {
                actual: before_version,
                diff,
            });
        }
        let current = before.as_deref();
        let workspace = store.view()?;
        let mode = workspace.agent_configs[scope.agent].project_mode;
        let is_override = scope.project.is_some() && mode == ProjectMode::ReplaceOverride;
        let last = self.last_confirmed(registered)?;
        let has_owned_override = last.as_ref().is_some_and(|entry| {
            entry.exclusive
                && !registered.originally_existed
                && entry.output.is_some()
                && registered.confirmed.as_ref() == Some(&before_version)
        });
        let mut dependencies = Vec::new();
        let mut projected_dependencies = Vec::new();
        let mut base_data = None;
        let mut base = None;
        if let Some((_, project)) = &scope.project
            && let Some(path) = workspace.agent_configs[scope.agent].protected_project_base()
        {
            let base_path = project.authorize(path)?;
            if base_path.aliases(&target) {
                return Err(StoreError::TeamFile.into());
            }
            base_data = base_path.read_guarded()?;
            let version = DiskVersion::from_bytes(base_data.as_deref());
            if let Request::MergeTeam(reviewed) = request {
                if &version != reviewed {
                    return Err(FileError::BaseChanged);
                }
            } else if matches!(
                request,
                Request::Compile | Request::ReplaceExternal(_) | Request::Reconcile { .. }
            ) && is_override
                && registered
                    .confirmed_base
                    .as_ref()
                    .is_some_and(|confirmed| confirmed != &version)
            {
                return Err(FileError::BaseChanged);
            }
            base = Some((base_path, version));
        }

        let mut sections = Vec::new();
        let mut managed_ids = Vec::new();
        let mut confirmed_base = registered.confirmed_base.clone();
        let mut draft = if let Request::Reconcile { edits, .. } = request {
            let (_, report) = self.inspect_conflict(store, id)?;
            let mut draft = workspace.clone();
            reconcile_board(&mut draft, &scope, &report, edits)?;
            Some(draft)
        } else {
            None
        };
        let mut detach = false;
        let mut exclusive = false;
        let mut compiled = None;
        let mut managed = None;
        let output = match request {
            Request::Compile
            | Request::ReplaceExternal(_)
            | Request::MergeTeam(_)
            | Request::Reconcile { .. } => {
                confirmed_base = base.as_ref().map(|(_, version)| version.clone());
                let workspace = draft.as_ref().unwrap_or(workspace);
                let replacing = matches!(
                    request,
                    Request::ReplaceExternal(_) | Request::Reconcile { .. }
                );
                if is_override
                    && let Some(current) = current
                    && !has_owned_override
                {
                    // An explicit conflict choice may use the generated override only if its unowned bytes still match.
                    let Some(old) = last
                        .as_ref()
                        .filter(|entry| entry.exclusive)
                        .and_then(|entry| entry.output.as_deref())
                    else {
                        return Err(CompileError::OverrideProtected.into());
                    };
                    if registered.originally_existed
                        || !replacing
                        || outside(old, last.as_ref().and_then(|entry| entry.managed))?
                            != outside(
                                current,
                                last.as_ref()
                                    .map(|entry| entry.locate(current))
                                    .transpose()?
                                    .flatten(),
                            )?
                    {
                        return Err(CompileError::OverrideProtected.into());
                    }
                }
                let owned = has_owned_override
                    || (!registered.originally_existed
                        && last.is_some()
                        && !is_override
                        && registered.confirmed.as_ref() == Some(&before_version))
                    || replacing && is_override;
                let file = FileInput {
                    current,
                    exclusive_version: owned.then_some(&before_version),
                    managed: last
                        .as_ref()
                        .zip(current)
                        .map(|(entry, current)| entry.locate(current))
                        .transpose()?
                        .flatten(),
                };
                let native_peers = self.project_native_sources(store, workspace, scope.agent)?;
                let user_native: Vec<_> = native_peers
                    .iter()
                    .filter_map(|(path, _, native)| native.then_some(path))
                    .collect();
                let preview = if let Some((project_id, _)) = &scope.project {
                    let user_key = format!("agent:{}", scope.agent);
                    let upstream_target = registry.for_binding(&user_key);
                    let upstream = upstream_target
                        .map(|user| registry.inspect_target(&user.target_id))
                        .transpose()?;
                    let mut upstream_bytes = upstream
                        .as_ref()
                        .map(AuthorizedPath::read_guarded)
                        .transpose()?
                        .flatten();
                    let projected_upstream =
                        upstream_target.and_then(|user| projected.get(&user.target_id));
                    if let Some(plan) = projected_upstream {
                        projected_dependencies.push(plan.target_id.clone());
                        upstream_bytes.clone_from(&plan.output);
                    }
                    let upstream_version = DiskVersion::from_bytes(upstream_bytes.as_deref());
                    let upstream_ids = match upstream_target {
                        Some(_) if let Some(plan) = projected_upstream => plan.managed_ids.clone(),
                        Some(user) if user.confirmed.as_ref() == Some(&upstream_version) => self
                            .last_confirmed(user)?
                            .map_or_else(Vec::new, |entry| entry.managed_ids),
                        Some(_) => return Err(FileError::DependencyPending),
                        None => Vec::new(),
                    };
                    let project_preview = compiler::compile_project_with_sources(
                        workspace,
                        project_id,
                        scope.agent,
                        ProjectInputs {
                            target: file,
                            team_base: base_data.as_deref(),
                            upstream: FileInput {
                                current: upstream_bytes.as_deref(),
                                managed: if let Some(plan) = projected_upstream {
                                    plan.managed
                                } else if let Some(upstream) = upstream_target {
                                    self.current_range(upstream, upstream_bytes.as_deref())?
                                } else {
                                    None
                                },
                                ..Default::default()
                            },
                        },
                        compiler::ProjectPaths {
                            target: Some(&target),
                            upstream: upstream.as_ref(),
                            team_base: base.as_ref().map(|(path, _)| path),
                            user_native: &user_native,
                        },
                    )?;
                    let expected_patches: BTreeSet<_> = project_preview
                        .segs
                        .iter()
                        .filter(|segment| {
                            matches!(segment.source, Source::Global | Source::Agent)
                                && segment.inclusion == Inclusion::Included
                        })
                        .filter_map(|segment| segment.piece_id.as_ref())
                        .filter(|id| workspace.model_patches.patches.contains_key(*id))
                        .collect();
                    if upstream_ids.iter().any(|id| {
                        workspace.model_patches.patches.contains_key(id)
                            && !expected_patches.contains(id)
                    }) || expected_patches.iter().any(|id| {
                        !upstream_ids.contains(id)
                            && !last
                                .as_ref()
                                .is_some_and(|entry| entry.managed_ids.contains(id))
                    }) {
                        return Err(FileError::DependencyPending);
                    }
                    for segment in project_preview
                        .segs
                        .iter()
                        .filter(|segment| segment.source == Source::Project)
                    {
                        let Some(id) = &segment.piece_id else {
                            continue;
                        };
                        if segment.inclusion == Inclusion::Included && upstream_ids.contains(id) {
                            return Err(FileError::DependencyPending);
                        }
                        if segment.inclusion == Inclusion::Inherited
                            && !upstream_ids.contains(id)
                            && !last
                                .as_ref()
                                .is_some_and(|entry| entry.managed_ids.contains(id))
                        {
                            return Err(FileError::DependencyPending);
                        }
                    }
                    if let Some(upstream) = upstream {
                        dependencies.push((upstream, upstream_version));
                    }
                    project_preview
                } else if registered.shared_gemini {
                    let bytes = current.ok_or(CompileError::ReservedMarker)?;
                    let marked = compiler::file_block(bytes, file.managed)?.is_some();
                    let previously_marked = last
                        .as_ref()
                        .and_then(|entry| entry.output.as_deref())
                        .map(|bytes| {
                            compiler::file_block(
                                bytes,
                                last.as_ref().and_then(|entry| entry.managed),
                            )
                        })
                        .transpose()?
                        .flatten()
                        .is_some();
                    if marked != previously_marked {
                        return Err(FileError::ConflictAmbiguous);
                    }
                    compiler::compile_shared_gemini(
                        workspace,
                        scope.agent,
                        &target,
                        bytes,
                        file.managed,
                    )?
                } else {
                    compiler::compile_user_with_sources(
                        workspace,
                        scope.agent,
                        file,
                        Some(&target),
                        &user_native,
                    )?
                };
                dependencies.extend(
                    native_peers
                        .into_iter()
                        .map(|(path, version, _)| (path, version)),
                );
                for segment in preview.segs.iter().filter(|segment| {
                    segment.inclusion == Inclusion::Included
                        && if scope.project.is_some() {
                            segment.source == Source::Project
                        } else {
                            matches!(segment.source, Source::Global | Source::Agent)
                        }
                }) {
                    if let Some(uid) = &segment.uid {
                        sections.push((uid.clone(), segment.text.clone()));
                    }
                    if let Some(id) = &segment.piece_id {
                        managed_ids.push(id.clone());
                    }
                }
                if scope.project.is_none() {
                    for peer in registry.owned_targets().filter(|peer| {
                        peer.owner.starts_with("proj:")
                            && peer.owner.rsplit(':').next() == Some(scope.agent)
                    }) {
                        if let Some(plan) = projected.get(&peer.target_id) {
                            if managed_ids.iter().any(|id| plan.managed_ids.contains(id)) {
                                return Err(FileError::DependencyPending);
                            }
                            projected_dependencies.push(peer.target_id.clone());
                            dependencies.push((plan.target.clone(), plan.result_version()));
                            continue;
                        }
                        let Some(saved) = self.last_confirmed(peer)? else {
                            continue;
                        };
                        let path = registry.inspect_target(&peer.target_id)?;
                        let version = DiskVersion::from_bytes(path.read_guarded()?.as_deref());
                        if peer.confirmed.as_ref() != Some(&version)
                            || managed_ids.iter().any(|id| saved.managed_ids.contains(id))
                        {
                            return Err(FileError::DependencyPending);
                        }
                        dependencies.push((path, version));
                    }
                }
                exclusive = scope.project.is_some()
                    && matches!(
                        mode,
                        ProjectMode::ReplaceOverride | ProjectMode::DirFrontmatter
                    )
                    && !registered.originally_existed
                    && (current.is_none() || has_owned_override || (is_override && owned));
                let output = match &preview.action {
                    FileAction::Unchanged => before.clone(),
                    FileAction::Write(bytes) => Some(bytes.clone()),
                    FileAction::Delete => {
                        detach = true;
                        None
                    }
                };
                managed = preview.managed;
                compiled = Some(preview);
                output
            }
            Request::Repair { corrected, .. } => {
                let current = current.ok_or(CompileError::MarkerCorrupted)?;
                compiler::preview_marker_repair(current, corrected)?;
                if let Some(previous) = &last
                    && let Some(old) = previous.output.as_deref()
                    && compiler::parse_block(old)?.is_some()
                    && compiler::parse_block(corrected)?.is_none()
                {
                    return Err(CompileError::MarkerCorrupted.into());
                }
                if is_override {
                    let old = last
                        .as_ref()
                        .filter(|entry| entry.exclusive)
                        .and_then(|entry| entry.output.as_deref())
                        .ok_or(CompileError::OverrideProtected)?;
                    if outside(old, last.as_ref().and_then(|entry| entry.managed))?
                        != outside(corrected, None)?
                    {
                        return Err(CompileError::OverrideProtected.into());
                    }
                    exclusive = true;
                }
                if let Some(previous) = &last {
                    sections.clone_from(&previous.sections);
                    managed_ids.clone_from(&previous.managed_ids);
                }
                let (clean, range) = compiler::remove_legacy_markers(corrected)?;
                managed = range;
                Some(clean)
            }
            Request::Restore { snapshot, .. } => {
                if is_override
                    && (registered.originally_existed || (current.is_some() && !has_owned_override))
                {
                    return Err(CompileError::OverrideProtected.into());
                }
                let restore = self.snapshots.read_file(id, snapshot)?;
                if let Some(bytes) = restore.bytes.as_deref() {
                    if let Some(previous) =
                        self.confirmed_version(registered, Some(&restore.version))?
                    {
                        exclusive = previous.exclusive;
                        sections = previous.sections;
                        managed_ids = previous.managed_ids;
                        confirmed_base = previous.base;
                        managed = previous.managed;
                    }
                    managed = restore.managed.or(managed);
                    if managed.is_none() {
                        let (clean, range) = compiler::remove_legacy_markers(bytes)?;
                        managed = range;
                        Some(clean)
                    } else {
                        restore.bytes
                    }
                } else {
                    self.allow_delete(registered)?;
                    detach = true;
                    None
                }
            }
            Request::Detach { .. } => {
                if registered.shared_gemini {
                    return Err(FileError::UnsafeDelete);
                }
                let removed = self.detach_bytes(registered, current, last.as_ref(), is_override)?;
                detach = true;
                removed
            }
            Request::Absorb { .. } => {
                let (_, report) = self.inspect_conflict(store, id)?;
                if report.ambiguous {
                    return Err(FileError::ConflictAmbiguous);
                }
                if let Some(previous) = &last {
                    sections.clone_from(&previous.sections);
                    managed_ids.clone_from(&previous.managed_ids);
                    exclusive = previous.exclusive && !report.outside_changed;
                    managed = previous.locate(current.unwrap_or_default())?;
                }
                if !report.managed_changes.is_empty() {
                    let mut edited = workspace.clone();
                    let (board, layer) = if let Some((project, _)) = &scope.project {
                        (
                            &mut edited
                                .projects
                                .get_mut(*project)
                                .ok_or(StoreError::UnknownTarget)?
                                .items,
                            PieceLayer::Project,
                        )
                    } else {
                        (
                            &mut edited
                                .agent_states
                                .get_mut(scope.agent)
                                .ok_or(StoreError::UnknownTarget)?
                                .items,
                            PieceLayer::Agent,
                        )
                    };
                    for change in report.managed_changes {
                        let normalized = change.new_lines.concat().replace("\r\n", "\n");
                        let body = normalized.trim_matches('\n');
                        if body.trim().is_empty() {
                            continue;
                        }
                        compiler::validate_piece_body(body)?;
                        let uid = snapshot::new_id()?;
                        let section_pos =
                            change
                                .next_uid
                                .as_ref()
                                .map_or(Ok(sections.len()), |next| {
                                    sections
                                        .iter()
                                        .position(|(uid, _)| uid == next)
                                        .ok_or(FileError::ConflictAmbiguous)
                                })?;
                        sections.insert(section_pos, (uid.clone(), body.to_owned()));
                        let position =
                            change.next_uid.as_ref().map_or(Ok(board.len()), |next| {
                                board
                                    .iter()
                                    .position(|item| &item.uid == next)
                                    .ok_or(FileError::ConflictAmbiguous)
                            })?;
                        board.insert(
                            position,
                            BoardItem {
                                uid: uid.clone(),
                                enabled: true,
                                piece_id: None,
                                priv_piece: Some(Piece {
                                    id: uid,
                                    layer,
                                    title: "外部新增".into(),
                                    body: body.to_owned(),
                                }),
                            },
                        );
                    }
                    edited.validate().map_err(StoreError::Invalid)?;
                    draft = Some(edited);
                }
                if is_override
                    && current.is_some()
                    && !has_owned_override
                    && last.as_ref().is_none_or(|entry| entry.output.is_none())
                {
                    return Err(FileError::UnsafeDelete);
                }
                before.clone()
            }
        };

        let changes = conflict::rule_diff(
            before.as_deref().unwrap_or_default(),
            output.as_deref().unwrap_or_default(),
        )?;
        Ok(Plan {
            id: snapshot::new_id()?,
            expires: Instant::now() + Duration::from_secs(300),
            revision: workspace.revision,
            target_id: id.to_owned(),
            target,
            before: before_version,
            base,
            confirmed_base: if detach { None } else { confirmed_base },
            dependencies,
            projected_dependencies,
            output,
            managed,
            sections,
            managed_ids,
            draft,
            detach,
            exclusive,
            changes,
            preview: compiled,
            had_managed_rules: last.as_ref().is_some_and(|entry| entry.managed.is_some())
                || current.is_some_and(|bytes| {
                    compiler::parse_block(bytes).is_ok_and(|block| block.is_some())
                }),
            before_text: before.and_then(|bytes| String::from_utf8(bytes).ok()),
        })
    }

    pub fn commit(
        &self,
        store: &mut WorkspaceStore,
        plan: &Plan,
        operation: &str,
    ) -> Result<Receipt, FileError> {
        snapshot::check_id(operation)?;
        let _target_lock = self.lock_target(&plan.target_id)?;
        let journal_path = self.journal_path(operation);
        match snapshot::read_json::<Journal>(&journal_path) {
            Ok(existing) if existing.plan != plan.id => return Err(FileError::OperationReused),
            Ok(existing) if existing.state == State::Committed => return Ok(existing.receipt),
            Ok(_) => return Err(FileError::UnresolvedJournal),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.assert_no_pending(&plan.target_id)?;
        let registered = store
            .registry()?
            .get(&plan.target_id)
            .ok_or(StoreError::UnknownTarget)?;
        let scope = self.scope(store, registered, &plan.target)?;
        let git = self.git(&scope, &plan.target)?;
        let before = self.recheck(store, plan)?;
        let result = plan.result_version();
        let changed = result != plan.before;
        if plan.output.is_none() && changed {
            self.allow_delete(registered)?;
        }

        // Freeze origin and persist the rescue bytes before even touching Git or the target.
        self.snapshots
            .freeze_origin(&plan.target_id, before.as_deref())?;
        let snapshot_range = self
            .current_range(registered, before.as_deref())
            .ok()
            .flatten();
        let snapshot = self.snapshots.save_file_with_range(&plan.target_id,
            if plan.detach || !matches!(registered.confirmed.as_ref(), Some(version) if version == &plan.before)
                { SnapshotKind::Rescue } else { SnapshotKind::Automatic },
            before.as_deref(), "before confirmed rule operation", snapshot_range)?;
        let mut journal = Journal {
            stamp: snapshot::new_id()?,
            plan: plan.id.clone(),
            revision: plan.revision,
            before: plan.before.clone(),
            base: plan.confirmed_base.clone(),
            output: plan.output.clone(),
            managed: plan.managed,
            state: State::Prepared,
            sections: plan.sections.clone(),
            managed_ids: plan.managed_ids.clone(),
            draft: plan.draft.clone(),
            detach: plan.detach,
            exclusive: plan.exclusive,
            receipt: Receipt {
                target_id: plan.target_id.clone(),
                version: result,
                snapshot_id: snapshot.id,
                changed,
                recovered: false,
                ignore_cleanup_pending: false,
            },
        };
        snapshot::save_new(&journal_path, &journal)?;
        if changed {
            if let Some(bytes) = &plan.output {
                if let Some(git) = &git {
                    git.protect(&plan.target_id)?;
                }
                self.recheck(store, plan)?;
                let ready = plan.target.ensure_parent()?;
                let parent = ready.path().parent().ok_or(StoreError::ProtectedPath)?;
                let mut stage = tempfile::NamedTempFile::new_in(parent)?;
                stage.write_all(bytes)?;
                stage.as_file().sync_all()?;
                if let Some(git) = &git {
                    git.assert_ignored()?;
                }
                self.recheck_versions(store, plan, &ready)?;
                persist_staged(stage, &ready)?;
            } else {
                if let Some(git) = &git {
                    git.assert_untracked()?;
                }
                self.recheck(store, plan)?;
                plan.target.revalidate_for_write()?;
                fs::remove_file(plan.target.path())?;
            }
        }
        let observed = store.registry()?.inspect_target(&plan.target_id)?;
        if DiskVersion::from_bytes(observed.read_guarded()?.as_deref()) != journal.receipt.version {
            return Err(FileError::UnresolvedJournal);
        }
        store.record_transaction(
            &plan.target_id,
            observed,
            journal.receipt.version.clone(),
            journal.base.clone(),
            plan.draft.clone().map(|draft| (plan.revision, draft)),
        )?;
        if plan.detach
            && let Some(git) = &git
        {
            journal.receipt.ignore_cleanup_pending = git.release(&plan.target_id).is_err();
        }
        journal.state = State::Committed;
        snapshot::save_json(&journal_path, &journal, true)?;
        Ok(journal.receipt)
    }

    /// Reconcile an interrupted write against the actual target. Divergence stays blocked.
    pub fn recover(&self, store: &mut WorkspaceStore) -> Result<Vec<Receipt>, FileError> {
        let mut receipts = Vec::new();
        let mut unresolved = false;
        for (path, entry) in self.entries()? {
            if entry.state != State::Prepared {
                continue;
            }
            let _target_lock = self.lock_target(&entry.receipt.target_id)?;
            let mut journal = snapshot::read_json::<Journal>(&path)?;
            if journal.state != State::Prepared {
                continue;
            }
            let registered = store
                .registry()?
                .get(&journal.receipt.target_id)
                .ok_or(StoreError::UnknownTarget)?;
            let observed = store.registry()?.inspect_target(&registered.target_id)?;
            let scope = self.scope(store, registered, &observed)?;
            let version = DiskVersion::from_bytes(observed.read_guarded()?.as_deref());
            let already_saved = registered.confirmed.as_ref() == Some(&version);
            let cleanup = if journal.detach && journal.receipt.version == version {
                self.git(&scope, &observed)?
            } else {
                None
            };
            if journal.before == version && journal.receipt.version != version {
                journal.state = State::Aborted;
            } else if journal.receipt.version == version {
                if journal.draft.is_some() && store.view()?.revision != journal.revision {
                    if !already_saved {
                        unresolved = true;
                        continue;
                    }
                } else {
                    store.record_transaction(
                        &journal.receipt.target_id,
                        observed.clone(),
                        version.clone(),
                        journal.base.clone(),
                        journal.draft.clone().map(|draft| (journal.revision, draft)),
                    )?;
                }
                if let Some(git) = cleanup {
                    journal.receipt.ignore_cleanup_pending =
                        git.release(&journal.receipt.target_id).is_err();
                }
                journal.state = State::Committed;
                journal.receipt.recovered = true;
                receipts.push(journal.receipt.clone());
            } else {
                unresolved = true;
                continue;
            }
            snapshot::save_json(&path, &journal, true)?;
        }
        if unresolved {
            Err(FileError::UnresolvedJournal)
        } else {
            Ok(receipts)
        }
    }

    fn recheck(&self, store: &WorkspaceStore, plan: &Plan) -> Result<Option<Vec<u8>>, FileError> {
        self.recheck_versions(store, plan, &plan.target)
    }

    fn recheck_versions(
        &self,
        store: &WorkspaceStore,
        plan: &Plan,
        target: &AuthorizedPath,
    ) -> Result<Option<Vec<u8>>, FileError> {
        if Instant::now() >= plan.expires {
            return Err(FileError::PreviewStale);
        }
        if store.view()?.revision != plan.revision {
            return Err(StoreError::Stale.into());
        }
        let observed = store.registry()?.inspect_target(&plan.target_id)?;
        let before = observed.read_guarded()?;
        let version = DiskVersion::from_bytes(before.as_deref());
        if version != plan.before {
            return Err(FileError::ExternalModified {
                actual: version,
                diff: Vec::new(),
            });
        }
        if &observed != target {
            return Err(FileError::PreviewStale);
        }
        if let Some((base, expected)) = &plan.base {
            let current = base.inspect_same_parents()?;
            if DiskVersion::from_bytes(current.read_guarded()?.as_deref()) != *expected {
                return Err(FileError::BaseChanged);
            }
        }
        for (dependency, expected) in &plan.dependencies {
            if DiskVersion::from_bytes(
                dependency
                    .inspect_same_parents()?
                    .read_guarded()?
                    .as_deref(),
            ) != *expected
            {
                return Err(FileError::DependencyPending);
            }
        }
        Ok(before)
    }

    fn scope<'a>(
        &self,
        store: &'a WorkspaceStore,
        registered: &'a RegisteredTarget,
        path: &AuthorizedPath,
    ) -> Result<Scope<'a>, FileError> {
        self.check_isolated(path)?;
        let key = registered.owner.as_str();
        let workspace = store.view()?;
        let (agent, project) = if let Some(user) = key.strip_prefix("agent:") {
            (user, None)
        } else if let Some((project, agent)) = key
            .strip_prefix("proj:")
            .and_then(|key| key.split_once(':'))
        {
            let config = workspace
                .projects
                .get(project)
                .filter(|config| config.enabled_agents.contains(agent))
                .ok_or(StoreError::UnknownTarget)?;
            let root = ApprovedRoot::approve(&config.dir)?;
            if let Some(isolated) = &self.isolated
                && !root.path().starts_with(isolated.path())
            {
                return Err(FileError::PathOutOfScope);
            }
            (agent, Some((project, root)))
        } else {
            return Err(StoreError::UnknownTarget.into());
        };
        let config = workspace
            .agent_configs
            .get(agent)
            .filter(|config| config.enabled)
            .ok_or(StoreError::UnknownTarget)?;
        if registered.shared_gemini {
            self.shared_gemini_gate(registered)?;
        }
        let expected = if let Some((_, root)) = &project {
            let relative = config
                .project_file
                .as_deref()
                .or_else(|| path.path().strip_prefix(root.path()).ok())
                .ok_or(StoreError::ProtectedPath)?;
            crate::rule_import::validate_extension(relative)
                .map_err(|_| StoreError::ProtectedPath)?;
            root.authorize(relative)?
        } else {
            let file = config.user_file.as_ref().ok_or(StoreError::UnknownTarget)?;
            let parent = ApprovedRoot::approve(file.parent().ok_or(StoreError::UnknownTarget)?)?;
            parent.authorize(Path::new(
                file.file_name().ok_or(StoreError::UnknownTarget)?,
            ))?
        };
        if !expected.aliases(path) {
            return Err(StoreError::ProtectedPath.into());
        }
        Ok(Scope { agent, project })
    }

    pub(crate) fn shared_gemini_gate(&self, entry: &RegisteredTarget) -> Result<(), FileError> {
        if !matches!(
            entry.owner.as_str(),
            "agent:antigravity" | "agent:gemini_cli"
        ) {
            return Err(FileError::SharedPathUnavailable);
        }
        let known = crate::rule_import::Locations::from_environment()
            .shared_gemini(self.isolated.as_ref())
            .ok_or(FileError::SharedPathUnavailable)?;
        if !crate::fs_guard::same_path(known.canonical_path(), entry.path.canonical_path()) {
            return Err(StoreError::ProtectedPath.into());
        }
        self.check_isolated(&known)
    }

    fn check_isolated(&self, path: &AuthorizedPath) -> Result<(), FileError> {
        if self
            .isolated
            .as_ref()
            .is_some_and(|root| !path.path().starts_with(root.path()))
        {
            return Err(FileError::PathOutOfScope);
        }
        Ok(())
    }

    fn git(
        &self,
        scope: &Scope<'_>,
        path: &AuthorizedPath,
    ) -> Result<Option<GitExclude>, FileError> {
        match &scope.project {
            Some((_, project)) => {
                let git = GitExclude::discover(project, path)?;
                if let (Some(isolated), Some(repo)) = (&self.isolated, &git)
                    && !repo.exclude_path().starts_with(isolated.path())
                {
                    return Err(FileError::PathOutOfScope);
                }
                Ok(git)
            }
            None => Ok(None),
        }
    }

    fn detach_bytes(
        &self,
        registered: &RegisteredTarget,
        current: Option<&[u8]>,
        last: Option<&Journal>,
        is_override: bool,
    ) -> Result<Option<Vec<u8>>, FileError> {
        let Some(current) = current else {
            return Ok(None);
        };
        let range = last
            .map(|entry| entry.locate(current))
            .transpose()?
            .flatten();
        let Some(block) = compiler::file_block(current, range)? else {
            return Ok(Some(current.to_vec()));
        };
        if last.is_none() {
            return Err(FileError::UnsafeDelete);
        }
        if is_override
            && !registered.originally_existed
            && registered.readers.is_empty()
            && last
                .filter(|entry| entry.exclusive)
                .and_then(|entry| entry.output.as_deref())
                .is_some_and(|old| {
                    // Any unmanaged difference keeps the override as a personal file.
                    outside(old, last.and_then(|entry| entry.managed))
                        .is_ok_and(|previous| previous == [block.before, block.after].concat())
                })
        {
            return Ok(None);
        }
        let mut remaining = [block.before, block.after].concat();
        if !is_override
            && block.after.is_empty()
            && let Ok(origin) = self.snapshots.read_file(&registered.target_id, "origin")
            && let Some(bytes) = origin.bytes
            && (remaining.strip_suffix(b"\r\n") == Some(bytes.as_slice())
                || remaining.strip_suffix(b"\n") == Some(bytes.as_slice()))
            && !bytes.ends_with(b"\n")
        {
            remaining = bytes;
        }
        if remaining.is_empty() && !registered.originally_existed && registered.readers.is_empty() {
            Ok(None)
        } else {
            Ok(Some(remaining))
        }
    }

    fn allow_delete(&self, target: &RegisteredTarget) -> Result<(), FileError> {
        if target.originally_existed || !target.readers.is_empty() {
            Err(FileError::UnsafeDelete)
        } else {
            Ok(())
        }
    }

    fn last_confirmed(&self, target: &RegisteredTarget) -> Result<Option<Journal>, FileError> {
        self.confirmed_version(target, target.confirmed.as_ref())
    }

    pub(crate) fn current_range(
        &self,
        target: &RegisteredTarget,
        observed: Option<&[u8]>,
    ) -> Result<Option<ManagedRange>, FileError> {
        let Some(observed) = observed else {
            return Ok(None);
        };
        self.last_confirmed(target)?
            .map(|entry| entry.locate(observed))
            .transpose()
            .map(Option::flatten)
    }

    fn confirmed_version(
        &self,
        target: &RegisteredTarget,
        version: Option<&DiskVersion>,
    ) -> Result<Option<Journal>, FileError> {
        Ok(self
            .entries()?
            .into_iter()
            .map(|(_, entry)| entry)
            .filter(|entry| {
                entry.state == State::Committed
                    && entry.receipt.target_id == target.target_id
                    && Some(&entry.receipt.version) == version
            })
            .max_by(|left, right| left.stamp.cmp(&right.stamp)))
    }

    fn assert_no_pending(&self, id: &str) -> Result<(), FileError> {
        if self
            .entries()?
            .iter()
            .any(|(_, entry)| entry.receipt.target_id == id && entry.state == State::Prepared)
        {
            Err(FileError::UnresolvedJournal)
        } else {
            Ok(())
        }
    }

    fn journal_path(&self, operation: &str) -> PathBuf {
        self.journals.join(format!("{operation}.json"))
    }

    fn lock_target(&self, id: &str) -> Result<fs::File, FileError> {
        snapshot::check_id(id)?;
        let path = self.locks.join(format!("{id}.lock"));
        let absolute = std::path::absolute(&path)?;
        let directory = absolute.parent().ok_or(StoreError::ProtectedPath)?;
        let name = absolute.file_name().ok_or(StoreError::ProtectedPath)?;
        fs::create_dir_all(directory)?;
        let root = ApprovedRoot::approve(directory)?;
        let target = root.authorize(Path::new(name))?;
        target.revalidate_for_write()?;
        let handle = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(target.path())?;
        handle.lock()?;
        Ok(handle)
    }

    fn entries(&self) -> Result<Vec<(PathBuf, Journal)>, FileError> {
        Ok(snapshot::list_json(&self.journals)?
            .into_iter()
            .map(|path| {
                let record = snapshot::read_json(&path)?;
                Ok::<_, io::Error>((path, record))
            })
            .collect::<Result<_, _>>()?)
    }
}

fn outside(bytes: &[u8], managed: Option<ManagedRange>) -> Result<Vec<u8>, CompileError> {
    Ok(if let Some(block) = compiler::file_block(bytes, managed)? {
        [block.before, block.after].concat()
    } else {
        bytes.to_vec()
    })
}

fn reconcile_board(
    workspace: &mut Workspace,
    scope: &Scope<'_>,
    report: &ConflictReview,
    edits: &[ReviewedEdit],
) -> Result<(), FileError> {
    use crate::conflict::ManagedChangeKind;
    let mut affected = BTreeSet::new();
    for change in &report.managed_changes {
        if change.kind == ManagedChangeKind::Insert || change.affected.len() != 1 {
            return Err(FileError::ConflictAmbiguous);
        }
        affected.insert(change.affected[0].as_str());
    }
    let selected: BTreeSet<_> = edits.iter().map(|edit| edit.uid.as_str()).collect();
    if affected.is_empty() || selected != affected || selected.len() != edits.len() {
        return Err(FileError::ConflictAmbiguous);
    }
    let (board, layer) = if let Some((project, _)) = &scope.project {
        (
            &mut workspace
                .projects
                .get_mut(*project)
                .ok_or(StoreError::UnknownTarget)?
                .items,
            PieceLayer::Project,
        )
    } else {
        (
            &mut workspace
                .agent_states
                .get_mut(scope.agent)
                .ok_or(StoreError::UnknownTarget)?
                .items,
            PieceLayer::Agent,
        )
    };
    for edit in edits {
        let item = board
            .iter_mut()
            .find(|item| item.uid == edit.uid)
            .ok_or(FileError::ConflictAmbiguous)?;
        if let Some(body) = &edit.body {
            if item
                .piece_id
                .as_ref()
                .is_some_and(|id| workspace.model_patches.patches.contains_key(id))
            {
                return Err(FileError::ConflictAmbiguous);
            }
            let body = body.replace("\r\n", "\n");
            compiler::validate_piece_body(&body)?;
            let title = item
                .priv_piece
                .as_ref()
                .or_else(|| {
                    item.piece_id
                        .as_ref()
                        .and_then(|id| workspace.pieces.get(id))
                })
                .ok_or(FileError::ConflictAmbiguous)?
                .title
                .clone();
            item.piece_id = None;
            item.priv_piece = Some(Piece {
                id: snapshot::new_id()?,
                layer,
                title,
                body,
            });
        } else {
            item.enabled = false;
        }
    }
    workspace.validate().map_err(StoreError::Invalid)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presets::initial_workspace;

    #[test]
    fn expired_confirmation_refuses_to_snapshot_or_write() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("codex");
        let data = temp.path().join("data");
        fs::create_dir(&home).unwrap();
        let root = ApprovedRoot::approve(temp.path()).unwrap();
        let home_root = ApprovedRoot::approve(&home).unwrap();
        let workspace = initial_workspace(None, Some(&home), None);
        let mut store = WorkspaceStore::open(&data, workspace).unwrap();
        let id = store
            .update_registrations(|_, registry| {
                registry.register("agent:codex", &home_root, Path::new("AGENTS.md"))
            })
            .unwrap();
        let engine = FileEngine::isolated(&data, root).unwrap();
        let mut plan = engine.plan(&store, &id, Request::Compile).unwrap();
        plan.expires = Instant::now();

        assert!(matches!(
            engine.commit(&mut store, &plan, "expired"),
            Err(FileError::PreviewStale)
        ));
        assert!(!home.join("AGENTS.md").exists());
        assert!(!data.join("snapshots").exists());
        assert!(!data.join("file-journal").exists());
    }
}
