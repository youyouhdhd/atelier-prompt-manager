//! Versioned workspace and persistent file ownership.

use crate::fs_guard::{ApprovedRoot, AuthorizedPath};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

macro_rules! model_enum {
    ($name:ident { $($value:ident),* $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name { $($value),* }
    };
}

model_enum!(ProjectMode {
    ReplaceOverride,
    AdditiveLocal,
    DirFrontmatter,
    ManagedBlock
});
model_enum!(PieceLayer {
    Global,
    Agent,
    Project
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Eol {
    #[default]
    Lf,
    CrLf,
}

impl Eol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::CrLf => "\r\n",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Piece {
    pub id: String,
    pub layer: PieceLayer,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardItem {
    pub uid: String,
    pub enabled: bool,
    pub piece_id: Option<String>,
    pub priv_piece: Option<Piece>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentState {
    pub items: Vec<BoardItem>,
    pub paused: bool,
    pub muted_global_piece_ids: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    pub platform: String,
    pub entry: String,
    pub tested_version: Option<String>,
    pub load_order: String,
    pub activation: String,
    pub reload: String,
    pub evidence: Option<String>,
    pub writes_released: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub custom: bool,
    pub user_file: Option<PathBuf>,
    pub project_file: Option<PathBuf>,
    pub base_file: Option<PathBuf>,
    pub project_mode: ProjectMode,
    pub eol: Eol,
    pub limit_bytes: Option<usize>,
    pub default_frontmatter: Option<String>,
    pub capability: Capability,
    #[serde(default)]
    pub verified_cli: Option<VerifiedCli>,
}

impl AgentConfig {
    pub(crate) fn uses_project_file_in_place(&self) -> bool {
        !self.custom
            && self.id == "gemini_cli"
            && self.project_mode == ProjectMode::ManagedBlock
            && self.project_file.as_deref() == Some(Path::new("GEMINI.md"))
            && self.project_file == self.base_file
    }

    pub(crate) fn protected_project_base(&self) -> Option<&Path> {
        self.base_file
            .as_deref()
            .filter(|_| !self.uses_project_file_in_place())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedCli {
    pub version: String,
    pub executable: PathBuf,
    pub bytes: u64,
    pub modified_ns: u128,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectConfig {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
    pub enabled_agents: BTreeSet<String>,
    pub active_agent_id: String,
    pub eol: Eol,
    pub frontmatter_by_agent: BTreeMap<String, String>,
    pub paused: bool,
    pub items: Vec<BoardItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct UiPrefs {
    pub dark: bool,
    pub muted: bool,
    pub show_inherited: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    pub schema_version: u32,
    pub revision: u64,
    pub pieces: BTreeMap<String, Piece>,
    pub global_items: Vec<BoardItem>,
    pub agent_configs: BTreeMap<String, AgentConfig>,
    pub agent_states: BTreeMap<String, AgentState>,
    pub projects: BTreeMap<String, ProjectConfig>,
    pub ui_prefs: UiPrefs,
    #[serde(default)]
    pub model_patches: crate::patches::ModelPatches,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) imported_sources: BTreeMap<String, crate::rule_import::Source>,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            schema_version: 2,
            revision: 0,
            pieces: BTreeMap::new(),
            global_items: Vec::new(),
            agent_configs: BTreeMap::new(),
            agent_states: BTreeMap::new(),
            projects: BTreeMap::new(),
            ui_prefs: UiPrefs {
                show_inherited: true,
                ..UiPrefs::default()
            },
            model_patches: Default::default(),
            imported_sources: Default::default(),
        }
    }
}

impl Workspace {
    pub fn validate(&mut self) -> Result<(), &'static str> {
        if !matches!(self.schema_version, 1 | 2) {
            return Err("unsupported workspace schema");
        }
        self.schema_version = 2;
        if !self.agent_configs.keys().eq(self.agent_states.keys()) {
            return Err("agent configurations and boards must match");
        }
        for (id, piece) in &mut self.pieces {
            if id != &piece.id {
                return Err("piece key mismatch");
            }
            validate_piece(piece)?;
        }
        validate_board(&self.pieces, &mut self.global_items)?;
        for (id, config) in &self.agent_configs {
            if !valid_id(id) || id != &config.id || config.name.trim().is_empty() {
                return Err("invalid agent configuration");
            }
            for path in [config.project_file.as_ref(), config.base_file.as_ref()]
                .into_iter()
                .flatten()
            {
                crate::fs_guard::validate_relative(path)
                    .map_err(|_| "invalid agent project file")?;
            }
            if config
                .user_file
                .as_ref()
                .is_some_and(|path| !path.is_absolute())
            {
                return Err("invalid agent user file");
            }
        }
        for (id, state) in &mut self.agent_states {
            if !self.agent_configs.contains_key(id) {
                return Err("unknown agent state");
            }
            if state
                .muted_global_piece_ids
                .iter()
                .any(|id| !self.pieces.contains_key(id))
            {
                return Err("unknown piece in agent overrides");
            }
            validate_board(&self.pieces, &mut state.items)?;
        }
        for (id, project) in &mut self.projects {
            let valid_agents = project
                .enabled_agents
                .iter()
                .all(|id| self.agent_configs.contains_key(id));
            if !valid_id(id)
                || id != &project.id
                || !project.dir.is_absolute()
                || !valid_agents
                || !project.enabled_agents.contains(&project.active_agent_id)
                || project
                    .frontmatter_by_agent
                    .keys()
                    .any(|id| !project.enabled_agents.contains(id))
            {
                return Err("invalid project configuration");
            }
            validate_board(&self.pieces, &mut project.items)?;
        }
        self.model_patches.validate(self)?;
        self.imported_sources
            .retain(|id, _| self.pieces.contains_key(id));
        Ok(())
    }

    pub fn promote_private(&mut self, board: Board<'_>, uid: &str) -> Result<String, &'static str> {
        let items = match board {
            Board::Global => &mut self.global_items,
            Board::Agent(id) => &mut self.agent_states.get_mut(id).ok_or("unknown agent")?.items,
            Board::Project(id) => &mut self.projects.get_mut(id).ok_or("unknown project")?.items,
        };
        let item = items
            .iter_mut()
            .find(|item| item.uid == uid)
            .ok_or("unknown piece instance")?;
        let mut piece = item.priv_piece.clone().ok_or("piece already shared")?;
        while self.pieces.contains_key(&piece.id) {
            piece.id = fresh_id().map_err(|_| "could not allocate piece ID")?;
        }
        validate_piece(&mut piece)?;
        let id = piece.id.clone();
        self.pieces.insert(id.clone(), piece);
        item.priv_piece = None;
        item.piece_id = Some(id.clone());
        Ok(id)
    }
}

pub enum Board<'a> {
    Global,
    Agent(&'a str),
    Project(&'a str),
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn validate_piece(piece: &mut Piece) -> Result<(), &'static str> {
    if !valid_id(&piece.id) || piece.title.trim().is_empty() {
        return Err("invalid piece ID or title");
    }
    piece.body = piece.body.replace("\r\n", "\n").replace('\r', "\n");
    crate::compiler::validate_piece_body(&piece.body).map_err(|_| "invalid piece body")
}

fn validate_board(
    pieces: &BTreeMap<String, Piece>,
    board: &mut [BoardItem],
) -> Result<(), &'static str> {
    let mut ids = BTreeSet::new();
    let mut shared = BTreeSet::new();
    for item in board {
        if !valid_id(&item.uid) || !ids.insert(item.uid.clone()) {
            return Err("duplicate or invalid board UID");
        }
        match (&item.piece_id, &mut item.priv_piece) {
            (Some(id), None) if pieces.contains_key(id) && shared.insert(id.clone()) => {}
            (None, Some(piece)) => validate_piece(piece)?,
            _ => return Err("invalid or duplicate board reference"),
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DiskVersion {
    Missing,
    Present { sha256: String },
}

impl DiskVersion {
    pub fn from_bytes(bytes: Option<&[u8]>) -> Self {
        use sha2::{Digest, Sha256};
        match bytes {
            Some(bytes) => Self::Present {
                sha256: Sha256::digest(bytes)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect(),
            },
            None => Self::Missing,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisteredTarget {
    pub target_id: String,
    pub owner: String,
    pub readers: BTreeSet<String>,
    #[serde(default)]
    pub shared_gemini: bool,
    pub path: AuthorizedPath,
    pub originally_existed: bool,
    pub confirmed: Option<DiskVersion>,
    pub confirmed_base: Option<DiskVersion>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetRegistry {
    targets: BTreeMap<String, RegisteredTarget>,
    bindings: BTreeMap<String, String>,
    team_files: Vec<AuthorizedPath>,
}

impl TargetRegistry {
    pub fn get(&self, id: &str) -> Option<&RegisteredTarget> {
        self.targets.get(id)
    }

    pub fn for_binding(&self, key: &str) -> Option<&RegisteredTarget> {
        self.bindings.get(key).and_then(|id| self.get(id))
    }

    pub fn protect_team_file(&mut self, target: AuthorizedPath) -> Result<(), StoreError> {
        let current = target.revalidate()?;
        if self
            .targets
            .values()
            .any(|registered| registered.path.aliases(&current))
        {
            return Err(StoreError::TargetAlias);
        }
        if !self.team_files.iter().any(|team| team.aliases(&current)) {
            self.team_files.push(current);
        }
        Ok(())
    }

    pub fn register(
        &mut self,
        key: &str,
        root: &ApprovedRoot,
        relative: &Path,
    ) -> Result<String, StoreError> {
        let target = root.authorize(relative)?;
        let version = DiskVersion::from_bytes(target.read_guarded()?.as_deref());
        if self.is_team_file(&target)? {
            return Err(StoreError::TeamFile);
        }
        validate_native_target(key, &target)?;
        if self.bindings.contains_key(key)
            || self
                .targets
                .values()
                .any(|entry| entry.path.aliases(&target))
        {
            return Err(StoreError::TargetAlias);
        }
        let target_id = fresh_id()?;
        self.targets.insert(
            target_id.clone(),
            RegisteredTarget {
                target_id: target_id.clone(),
                owner: key.to_owned(),
                readers: BTreeSet::new(),
                shared_gemini: false,
                originally_existed: !target.is_missing(),
                path: target,
                confirmed: Some(version),
                confirmed_base: None,
            },
        );
        self.bindings.insert(key.to_owned(), target_id.clone());
        Ok(target_id)
    }

    pub fn attach_reader(&mut self, key: &str, id: &str) -> Result<(), StoreError> {
        if self.bindings.contains_key(key) {
            return Err(StoreError::TargetAlias);
        }
        let registered = self.targets.get_mut(id).ok_or(StoreError::UnknownTarget)?;
        registered.readers.insert(key.to_owned());
        self.bindings.insert(key.to_owned(), id.to_owned());
        Ok(())
    }

    pub(crate) fn enable_shared_gemini(&mut self, id: &str) -> Result<(), StoreError> {
        self.targets
            .get_mut(id)
            .ok_or(StoreError::UnknownTarget)?
            .shared_gemini = true;
        Ok(())
    }

    pub fn write_target(&self, id: &str, key: &str) -> Result<AuthorizedPath, StoreError> {
        let registered = self.get(id).ok_or(StoreError::UnknownTarget)?;
        if key != registered.owner {
            return Err(StoreError::ProtectedPath);
        }
        let path = registered.path.revalidate_for_write()?;
        if self.is_team_file(&path)? {
            return Err(StoreError::TeamFile);
        }
        validate_native_target(key, &path)?;
        Ok(path)
    }

    pub(crate) fn inspect_target(&self, id: &str) -> Result<AuthorizedPath, StoreError> {
        let registered = self.get(id).ok_or(StoreError::UnknownTarget)?;
        let path = registered.path.inspect_same_parents()?;
        if self.is_team_file(&path)? {
            return Err(StoreError::TeamFile);
        }
        validate_native_target(&registered.owner, &path)?;
        Ok(path)
    }

    pub(crate) fn owned_targets(&self) -> impl Iterator<Item = &RegisteredTarget> {
        self.targets.values()
    }

    fn is_team_file(&self, target: &AuthorizedPath) -> Result<bool, StoreError> {
        for team in &self.team_files {
            let current = team.reauthorize()?;
            if current.aliases(target) || team.aliases(target) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn validate_native_target(key: &str, target: &AuthorizedPath) -> Result<(), StoreError> {
    if target
        .path()
        .components()
        .any(|part| part.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return Err(StoreError::ProtectedPath);
    }
    if key == "agent:codex"
        && target.aliases(&target.sibling("AGENTS.md")?)
        && crate::presets::codex_shadowing_file(target)?.is_some()
    {
        return Err(StoreError::AdapterShadowed);
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Persisted {
    #[serde(flatten)]
    workspace: Workspace,
    #[serde(default)]
    registry: TargetRegistry,
}

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Invalid(&'static str),
    Stale,
    RecoveryRequired,
    ProtectedPath,
    TargetAlias,
    AdapterShadowed,
    TeamFile,
    UnknownTarget,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::Invalid(message) => f.write_str(message),
            other => write!(f, "{other:?}"),
        }
    }
}

impl std::error::Error for StoreError {}
impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct WorkspaceStore {
    directory: PathBuf,
    data: Option<Persisted>,
}

impl WorkspaceStore {
    pub fn open(directory: &Path, initial: Workspace) -> Result<Self, StoreError> {
        fs::create_dir_all(directory)?;
        let mut store = Self {
            directory: directory.to_owned(),
            data: None,
        };
        match fs::read(directory.join("workspace.json")) {
            Ok(bytes) => {
                if let Ok(mut parsed) = serde_json::from_slice::<Persisted>(&bytes)
                    && parsed.workspace.validate().is_ok()
                {
                    store.data = Some(parsed);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut initial = initial;
                initial.validate().map_err(StoreError::Invalid)?;
                store.persist(Persisted {
                    workspace: initial,
                    registry: TargetRegistry::default(),
                })?;
            }
            Err(error) => return Err(error.into()),
        }
        Ok(store)
    }

    pub fn view(&self) -> Result<&Workspace, StoreError> {
        Ok(&self.ready()?.workspace)
    }

    pub fn registry(&self) -> Result<&TargetRegistry, StoreError> {
        Ok(&self.ready()?.registry)
    }

    /// A draft change can edit the board but cannot grant new filesystem access.
    pub fn save(&mut self, base_revision: u64, workspace: Workspace) -> Result<u64, StoreError> {
        self.save_workspace(base_revision, workspace, false)
    }

    pub(crate) fn restore_checkpoint(
        &mut self,
        base_revision: u64,
        workspace: Workspace,
    ) -> Result<u64, StoreError> {
        self.save_workspace(base_revision, workspace, true)
    }

    fn save_workspace(
        &mut self,
        base_revision: u64,
        mut workspace: Workspace,
        restore: bool,
    ) -> Result<u64, StoreError> {
        let current = self.ready()?;
        if current.workspace.revision != base_revision {
            return Err(StoreError::Stale);
        }
        validate_authority_change(&current.workspace, &workspace)?;
        if !restore && current.workspace.model_patches != workspace.model_patches {
            return Err(StoreError::Invalid(
                "model lifecycle changes require a model patch operation",
            ));
        }
        if !restore {
            workspace
                .imported_sources
                .clone_from(&current.workspace.imported_sources);
        }
        workspace.validate().map_err(StoreError::Invalid)?;
        let revision = increment(base_revision)?;
        workspace.revision = revision;
        self.persist(Persisted {
            workspace,
            registry: current.registry.clone(),
        })?;
        Ok(revision)
    }

    /// Binding changes are called by the trusted local registration workflow.
    pub fn update_registrations<T>(
        &mut self,
        change: impl FnOnce(&mut Workspace, &mut TargetRegistry) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut next = self.ready()?.clone();
        let result = change(&mut next.workspace, &mut next.registry)?;
        next.workspace.validate().map_err(StoreError::Invalid)?;
        next.workspace.revision = increment(next.workspace.revision)?;
        self.persist(next)?;
        Ok(result)
    }

    /// Record a reviewed version. Reading or reopening the store never advances this value.
    pub fn record_confirmation(
        &mut self,
        id: &str,
        version: DiskVersion,
        base: Option<DiskVersion>,
    ) -> Result<(), StoreError> {
        let mut next = self.ready()?.clone();
        let registered = next
            .registry
            .targets
            .get_mut(id)
            .ok_or(StoreError::UnknownTarget)?;
        registered.confirmed = Some(version);
        registered.confirmed_base = base;
        self.persist(next)
    }

    pub(crate) fn record_transaction(
        &mut self,
        id: &str,
        observed: AuthorizedPath,
        version: DiskVersion,
        base: Option<DiskVersion>,
        draft: Option<(u64, Workspace)>,
    ) -> Result<(), StoreError> {
        let mut next = self.ready()?.clone();
        if let Some((revision, mut workspace)) = draft {
            if next.workspace.revision != revision {
                return Err(StoreError::Stale);
            }
            validate_authority_change(&next.workspace, &workspace)?;
            workspace.validate().map_err(StoreError::Invalid)?;
            workspace.revision = increment(revision)?;
            next.workspace = workspace;
        }
        let target = next
            .registry
            .targets
            .get_mut(id)
            .ok_or(StoreError::UnknownTarget)?;
        if !target.path.aliases(&observed) {
            return Err(StoreError::ProtectedPath);
        }
        target.path = observed;
        target.confirmed = Some(version);
        target.confirmed_base = base;
        self.persist(next)
    }

    /// Recovery receives an explicitly selected backup from the caller, preserving the corrupt bytes.
    pub fn recover_corrupt(&mut self, mut backup: Workspace) -> Result<(), StoreError> {
        if self.data.is_some() {
            return Err(StoreError::Invalid("workspace is not in recovery"));
        }
        backup.validate().map_err(StoreError::Invalid)?;
        backup.revision = increment(backup.revision)?;
        fs::copy(
            self.directory.join("workspace.json"),
            self.directory
                .join(format!("workspace.json.broken.{}", fresh_id()?)),
        )?;
        // File authorizations are registered again independently of the recovered draft.
        self.persist(Persisted {
            workspace: backup,
            registry: TargetRegistry::default(),
        })
    }

    fn ready(&self) -> Result<&Persisted, StoreError> {
        self.data.as_ref().ok_or(StoreError::RecoveryRequired)
    }

    fn persist(&mut self, next: Persisted) -> Result<(), StoreError> {
        let mut temp = tempfile::NamedTempFile::new_in(&self.directory)?;
        serde_json::to_writer_pretty(temp.as_file_mut(), &next).map_err(io::Error::other)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(self.directory.join("workspace.json"))
            .map_err(|error| error.error)?;
        self.data = Some(next);
        Ok(())
    }
}

fn validate_authority_change(old: &Workspace, new: &Workspace) -> Result<(), StoreError> {
    for (id, project) in &new.projects {
        let previous = old.projects.get(id).ok_or(StoreError::ProtectedPath)?;
        if previous.dir != project.dir
            || !project.enabled_agents.is_subset(&previous.enabled_agents)
        {
            return Err(StoreError::ProtectedPath);
        }
    }
    for (id, agent) in &new.agent_configs {
        let Some(previous) = old.agent_configs.get(id) else {
            return Err(StoreError::ProtectedPath);
        };
        if agent.user_file != previous.user_file
            || agent.project_file != previous.project_file
            || agent.base_file != previous.base_file
            || agent.project_mode != previous.project_mode
            || agent.capability != previous.capability
            || agent.verified_cli != previous.verified_cli
            || agent.custom != previous.custom
        {
            return Err(StoreError::ProtectedPath);
        }
    }
    Ok(())
}

fn increment(revision: u64) -> Result<u64, StoreError> {
    revision
        .checked_add(1)
        .ok_or(StoreError::Invalid("workspace revision exhausted"))
}

pub(crate) fn fresh_id() -> io::Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}
