//! The authenticated workbench owns confirmation tickets and bridges the file engine to HTTP.

use crate::{
    compiler::{self, FileInput, ProjectInputs},
    file_tx::{FileEngine, FileError, Plan, Request, ReviewedEdit},
    file_watch::{Change, EventKind, EventLog, FileMonitor},
    fs_guard::ApprovedRoot,
    model::{DiskVersion, Eol, ProjectConfig, StoreError, WorkspaceStore},
    project_probe::{ProbeGrants, probe_registered},
    rule_import::{Locations, PlannedImport, Scan},
    snapshot,
};
use axum::{
    Json, Router,
    extract::{Path as RoutePath, Query, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TICKET_TTL: Duration = Duration::from_secs(300);

pub(crate) type Shared = Arc<Mutex<Workbench>>;

pub(crate) struct Workbench {
    pub store: WorkspaceStore,
    pub events: EventLog,
    engine: FileEngine,
    isolated: Option<ApprovedRoot>,
    selections: VecDeque<PathBuf>,
    probes: ProbeGrants,
    import_locations: Locations,
    monitor: Option<FileMonitor>,
    watch_keys: BTreeSet<String>,
    tickets: BTreeMap<String, Ticket>,
    receipts: BTreeMap<String, (String, Value)>,
}

enum Approved {
    File(Box<Plan>, Action, Option<String>),
    Batch(Vec<BatchStep>),
    Configuration(SnapshotQuery, String),
    Import(Vec<PlannedImport>),
}

struct BatchStep {
    id: String,
    plan: Result<Plan, Problem>,
    requires: Vec<String>,
}

struct Ticket {
    session: String,
    expires: Instant,
    revision: Option<u64>,
    approval: Approved,
}

#[derive(Debug)]
pub(crate) struct Problem {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
    details: Option<Value>,
}

impl Problem {
    fn bad() -> Self {
        Self::new(StatusCode::BAD_REQUEST, "INVALID_REQUEST", "请求参数无效")
    }
    fn new(status: StatusCode, code: &'static str, message: &'static str) -> Self {
        Self {
            status,
            code,
            message,
            details: None,
        }
    }
    fn stale() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "PREVIEW_STALE",
            "请重新生成并审阅预览",
        )
    }
    fn forbidden() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "PATH_FORBIDDEN",
            "目录未经授权或身份已变化",
        )
    }
    fn data(&self) -> Value {
        json!({"code":self.code,"message":self.message,"details":self.details})
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.status, Json(json!({"error": self.data()}))).into_response()
    }
}

impl From<StoreError> for Problem {
    fn from(e: StoreError) -> Self {
        use StoreError::*;
        match e {
            Invalid(_) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "INVALID_WORKSPACE",
                "工作区数据无效",
            ),
            Stale => Self::new(
                StatusCode::CONFLICT,
                "WORKSPACE_STALE",
                "工作区已由其他会话更新",
            ),
            RecoveryRequired => Self::new(
                StatusCode::CONFLICT,
                "RECOVERY_REQUIRED",
                "请选择全库快照恢复工作区",
            ),
            ProtectedPath | TeamFile => Self::forbidden(),
            TargetAlias => Self::new(StatusCode::CONFLICT, "TARGET_ALIAS", "目标已有写入归属"),
            AdapterShadowed => Self::new(
                StatusCode::CONFLICT,
                "ADAPTER_SHADOWED",
                "Codex 当前优先加载既有覆盖文件",
            ),
            UnknownTarget => Self::new(StatusCode::NOT_FOUND, "UNKNOWN_TARGET", "目标尚未登记"),
            Io(_) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "WORKSPACE_IO",
                "工作区文件操作失败",
            ),
        }
    }
}

impl From<io::Error> for Problem {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::NotFound => {
                Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", "快照或文件不存在")
            }
            io::ErrorKind::PermissionDenied => Self::forbidden(),
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => Self::bad(),
            _ => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "FILE_IO",
                "本地文件操作失败",
            ),
        }
    }
}

fn file_io(error: &io::Error) -> Problem {
    match (error.raw_os_error(), error.kind()) {
        (Some(32 | 33), _) if cfg!(windows) => Problem::new(
            StatusCode::CONFLICT,
            "TARGET_BUSY",
            "规则文件正被其他程序占用",
        ),
        (_, io::ErrorKind::PermissionDenied) => Problem::new(
            StatusCode::FORBIDDEN,
            "FILE_ACCESS_DENIED",
            "规则文件的系统权限拒绝该操作",
        ),
        _ => Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "FILE_IO",
            "规则文件操作失败",
        ),
    }
}

impl From<FileError> for Problem {
    fn from(e: FileError) -> Self {
        if let FileError::Store(error) = e {
            if let StoreError::Io(io) = &error {
                return file_io(io);
            }
            return error.into();
        }
        let code = e.code();
        match e {
            FileError::ExternalModified { actual, diff } => Self {
                status: StatusCode::CONFLICT,
                code,
                message: "发现外部修改，请重新审阅差异",
                details: Some(json!({"observedVersion":actual,"diff":diff})),
            },
            FileError::BaseChanged => {
                Self::new(StatusCode::CONFLICT, code, "团队基线已变化，请先审阅原文")
            }
            FileError::DependencyPending => {
                Self::new(StatusCode::CONFLICT, code, "请先处理依赖目标")
            }
            FileError::ConflictAmbiguous => Self::new(
                StatusCode::CONFLICT,
                code,
                "无法唯一定位改动，已保留当前文件。可查看本地原文或审阅快照。",
            ),
            FileError::Compile(compiler::CompileError::MarkerCorrupted) => {
                Self::new(StatusCode::CONFLICT, code, "受控区块标记需要修复")
            }
            FileError::Compile(_) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                "规则内容或覆盖文件无法安全处理",
            ),
            FileError::Io(error) => file_io(&error),
            FileError::PathOutOfScope => {
                Self::new(StatusCode::FORBIDDEN, code, "规则文件超出已授权目录")
            }
            FileError::SharedPathUnavailable => {
                Self::new(StatusCode::CONFLICT, code, "无法确认共用规则文件路径")
            }
            FileError::Git(crate::git_exclude::GitError::Unavailable) => Self::new(
                StatusCode::CONFLICT,
                code,
                "找不到 Git，无法确认此仓库的本地排除规则",
            ),
            _ => Self::new(StatusCode::CONFLICT, code, "规则事务需要重新审阅"),
        }
    }
}

type Reply = Result<Json<Value>, Problem>;
fn input<T>(req: Result<Json<T>, JsonRejection>) -> Result<T, Problem> {
    req.map(|Json(body)| body).map_err(|_| Problem::bad())
}

pub(crate) fn routes() -> Router<super::api::AppState> {
    Router::new()
        .route("/api/system/pick-directory", post(pick))
        .route("/api/system/probe-project", post(probe))
        .route("/api/targets/register", post(register))
        .route("/api/targets/use-shared-gemini", post(use_shared_gemini))
        .route("/api/rule-import/scan", post(scan_rule_import))
        .route("/api/rule-import/pick-file", post(pick_rule_import))
        .route("/api/rule-import/confirm", post(confirm_rule_import))
        .route("/api/agents/change", post(change_agent))
        .route("/api/model-patches/change", post(change_model_patch))
        .route("/api/pieces/split", post(split_piece))
        .route("/api/files/context", get(context))
        .route("/api/files/compile-preview", post(compile_preview))
        .route("/api/files/diff", get(bound_diff))
        .route("/api/files/conflict", get(conflict))
        .route("/api/files/write", post(write))
        .route("/api/files/repair-marker", post(repair))
        .route("/api/files/resolve-conflict", post(resolve))
        .route("/api/files/detach", post(detach))
        .route("/api/files/plan-batch", post(batch_preview))
        .route("/api/files/write-batch", post(batch_write))
        .route("/api/projects/{id}/sync-base", post(sync_base))
        .route("/api/snapshots", get(list_snapshots).post(create_snapshot))
        .route("/api/snapshots/{id}", get(snapshot_body))
        .route("/api/snapshots/{id}/preview-restore", post(restore_preview))
        .route("/api/snapshots/{id}/restore", post(restore))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelPatchRequest {
    base_revision: u64,
    change: crate::patches::PatchChange,
}

async fn change_model_patch(
    State(state): State<super::api::AppState>,
    req: Result<Json<ModelPatchRequest>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, _| {
        if w.revision() != Some(req.base_revision) {
            return Err(StoreError::Stale.into());
        }
        w.store
            .update_registrations(|workspace, _| workspace.change_model_patch(req.change))?;
        w.publish_workspace(w.revision().expect("saved workspace"));
        Ok(Json(w.bootstrap()?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SplitRequest {
    base_revision: u64,
    location: crate::piece_split::SplitLocation,
    offset: usize,
    titles: [String; 2],
}

async fn split_piece(
    State(state): State<super::api::AppState>,
    req: Result<Json<SplitRequest>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, _| {
        let current = w.store.view()?;
        if current.revision != req.base_revision {
            return Err(StoreError::Stale.into());
        }
        let mut next = current.clone();
        let result = crate::piece_split::split(&mut next, req.location, req.offset, req.titles)?;
        w.engine.snapshots().save_workspace_as(
            current,
            snapshot::SnapshotKind::Rescue,
            "拆分拼图前",
        )?;
        w.store.update_registrations(|workspace, _| {
            *workspace = next;
            Ok(())
        })?;
        w.publish_workspace(w.revision().expect("saved workspace"));
        let mut data = w.bootstrap()?;
        data["split"] = json!(result);
        Ok(Json(data))
    })
    .await
}

async fn scan_rule_import(
    State(state): State<super::api::AppState>,
    req: Result<Json<Empty>, JsonRejection>,
) -> Reply {
    input(req)?;
    run(state, |w, session| {
        let scan = w
            .import_locations
            .scan(w.store.view()?, w.isolated.as_ref());
        import_preview(w, session, scan)
    })
    .await
}

async fn pick_rule_import(
    State(state): State<super::api::AppState>,
    req: Result<Json<Empty>, JsonRejection>,
) -> Reply {
    input(req)?;
    let testing = {
        let mut w = state.workbench.lock().expect("workbench lock");
        w.isolated.is_some().then(|| w.selections.pop_front())
    };
    let picked = match testing {
        Some(selection) => selection,
        None => tokio::task::spawn_blocking(|| {
            #[cfg(windows)]
            {
                rfd::FileDialog::new()
                    .add_filter("Markdown / Text", &["md", "mdc", "markdown", "txt"])
                    .pick_file()
            }
            #[cfg(not(windows))]
            {
                None::<PathBuf>
            }
        })
        .await
        .map_err(|_| Problem::bad())?,
    };
    run(state, move |w, session| {
        let Some(path) = picked else {
            return Ok(Json(json!({ "cancelled": true })));
        };
        let scan = Scan::selected_file(path, w.isolated.as_ref())?;
        import_preview(w, session, scan)
    })
    .await
}

fn import_preview(w: &mut Workbench, session: &str, scan: Scan) -> Reply {
    let workspace = w.store.view()?;
    let revision = workspace.revision;
    let (rows, skipped, plans) = scan.preview(workspace);
    let token = if plans.is_empty() {
        None
    } else {
        Some(w.issue(session, Approved::Import(plans), Some(revision))?)
    };
    Ok(Json(
        json!({ "rows": rows, "skipped": skipped, "scanToken": token }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RuleImportRequest {
    scan_token: String,
    selected_ids: BTreeSet<usize>,
    global_ids: Option<BTreeSet<usize>>,
}

async fn confirm_rule_import(
    State(state): State<super::api::AppState>,
    req: Result<Json<RuleImportRequest>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, session| {
        let ticket = w.ticket(session, &req.scan_token)?;
        if ticket.revision != w.revision() {
            return Err(StoreError::Stale.into());
        }
        let Workbench { store, tickets, .. } = w;
        let Approved::Import(plans) = &tickets[&req.scan_token].approval else {
            return Err(Problem::bad());
        };
        if req.selected_ids.is_empty() || req.selected_ids.iter().any(|&id| id >= plans.len()) {
            return Err(Problem::bad());
        }
        if req.global_ids.as_ref().is_some_and(|ids| {
            !ids.is_subset(&req.selected_ids) || ids.iter().any(|&id| !plans[id].global())
        }) {
            return Err(Problem::bad());
        }
        let mut approved = Vec::new();
        for id in req.selected_ids {
            let plan = &plans[id];
            let body = plan.approved_content().map_err(|_| {
                Problem::new(
                    StatusCode::CONFLICT,
                    "IMPORT_SOURCE_CHANGED",
                    "规则文件已变化，请重新扫描",
                )
            })?;
            let activate = req
                .global_ids
                .as_ref()
                .map_or_else(|| plan.global(), |ids| ids.contains(&id));
            approved.push((plan, body, activate));
        }
        let imported = store.update_registrations(|workspace, _| {
            approved
                .into_iter()
                .map(|(plan, body, activate)| plan.insert(workspace, body, activate))
                .collect::<Result<Vec<_>, _>>()
        })?;
        w.tickets.remove(&req.scan_token);
        w.publish_workspace(w.revision().expect("saved workspace"));
        let mut result = w.bootstrap()?;
        result["importedIds"] = json!(imported);
        Ok(Json(result))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AgentRequest {
    base_revision: u64,
    change: AgentChange,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum AgentChange {
    Create {
        name: String,
        piece_id: Option<String>,
    },
    Configure {
        agent_id: String,
        name: String,
        project_file: Option<PathBuf>,
    },
    AssignImport {
        agent_id: String,
        piece_id: String,
    },
}

async fn change_agent(
    State(state): State<super::api::AppState>,
    req: Result<Json<AgentRequest>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, _| {
        if w.revision() != Some(req.base_revision) {
            return Err(StoreError::Stale.into());
        }
        if let AgentChange::Configure {
            project_file: Some(path),
            ..
        } = &req.change
        {
            crate::fs_guard::validate_relative(path)
                .and_then(|()| crate::rule_import::validate_extension(path))
                .map_err(|_| {
                    Problem::new(
                        StatusCode::BAD_REQUEST,
                        "INVALID_AGENT_RULE_PATH",
                        "请输入项目目录内的相对 Markdown 或文本文件路径",
                    )
                })?;
        }
        let id = w
            .store
            .update_registrations(|workspace, registry| match req.change {
                AgentChange::Create { name, piece_id } => {
                    let id = crate::presets::create_custom_agent(workspace, name)?;
                    if let Some(piece) = piece_id {
                        crate::rule_import::assign_pending(workspace, &piece, &id)?;
                    }
                    Ok(id)
                }
                AgentChange::Configure {
                    agent_id,
                    name,
                    project_file,
                } => {
                    let cfg = workspace
                        .agent_configs
                        .get_mut(&agent_id)
                        .filter(|cfg| cfg.custom)
                        .ok_or(StoreError::ProtectedPath)?;
                    if cfg.project_file != project_file
                        && workspace.projects.keys().any(|pid| {
                            registry
                                .for_binding(&format!("proj:{pid}:{agent_id}"))
                                .is_some()
                        })
                    {
                        return Err(StoreError::Invalid(
                            "已有登记的项目目标，请保留当前项目规则相对路径",
                        ));
                    }
                    cfg.name = crate::presets::custom_agent_name(name)?;
                    cfg.capability.entry.clone_from(&cfg.name);
                    cfg.project_file = project_file;
                    Ok(agent_id)
                }
                AgentChange::AssignImport { agent_id, piece_id } => {
                    crate::rule_import::assign_pending(workspace, &piece_id, &agent_id)?;
                    Ok(agent_id)
                }
            })?;
        w.publish_workspace(w.revision().expect("saved workspace"));
        let mut data = w.bootstrap()?;
        data["agentId"] = json!(id);
        Ok(Json(data))
    })
    .await
}

impl Workbench {
    pub fn new(
        store: WorkspaceStore,
        engine: FileEngine,
        isolated: Option<ApprovedRoot>,
        selections: Vec<PathBuf>,
    ) -> io::Result<Self> {
        Ok(Self {
            store,
            engine,
            isolated,
            import_locations: Locations::from_environment(),
            selections: selections.into(),
            probes: ProbeGrants::default(),
            events: EventLog::new(NonZeroUsize::new(256).unwrap())?,
            monitor: FileMonitor::new().ok(),
            watch_keys: BTreeSet::new(),
            tickets: BTreeMap::new(),
            receipts: BTreeMap::new(),
        })
    }

    pub fn revision(&self) -> Option<u64> {
        self.store.view().ok().map(|w| w.revision)
    }

    pub fn publish_workspace(&mut self, revision: u64) {
        self.events.publish(revision, Change::WorkspaceChanged);
    }

    pub fn bootstrap(&self) -> Result<Value, Problem> {
        let workspace = match self.store.view() {
            Ok(workspace) => workspace,
            Err(StoreError::RecoveryRequired) => {
                return Ok(json!({
                    "workspace":null,"revision":null,"recoveryRequired":true,
                    "latestEventId":self.events.cursor(),"ruleWritesAvailable":false,
                }));
            }
            Err(error) => return Err(error.into()),
        };
        let adapter_states: BTreeMap<_, _> = workspace
            .agent_configs
            .iter()
            .map(|(id, config)| {
                (
                    id.as_str(),
                    json!({"enabled":config.enabled,"testedVersion":config.capability.tested_version}),
                )
            })
            .collect();
        let targets: Vec<_> = self.store.registry()?.owned_targets().map(|entry| {
            let agent = entry.owner.rsplit(':').next().unwrap_or_default();
            let write = workspace.agent_configs.get(agent).is_some_and(|cfg| cfg.enabled)
                && (!entry.shared_gemini || self.engine.shared_gemini_gate(entry).is_ok())
                && self.isolated.as_ref().is_none_or(|root| entry.path.path().starts_with(root.path()));
            let count = self.engine.snapshots().list_files(&entry.target_id).map_or(0, |list| list.len());
            json!({"targetId":entry.target_id,"owner":entry.owner,"readers":entry.readers,
                "path":entry.path.path(),"confirmedVersion":entry.confirmed,"confirmedBase":entry.confirmed_base,
                "writeAvailable":write,"sharedGemini":entry.shared_gemini,"snapshotCount":count})
        }).collect();
        let rule_writes_available = targets
            .iter()
            .any(|target| target["writeAvailable"] == true);
        Ok(
            json!({"workspace":workspace,"revision":workspace.revision,"recoveryRequired":false,
            "targets":targets,"adapterStates":adapter_states,"latestEventId":self.events.cursor(),"ruleWritesAvailable":rule_writes_available,
            "snapshotCounts":{"global":self.engine.snapshots().list_configuration("global")?.len(),
                "workspace":self.engine.snapshots().list_configuration("workspace")?.len()}}),
        )
    }

    pub fn watch_tick(&mut self) {
        let Some(revision) = self.revision() else {
            return;
        };
        let Some(monitor) = &mut self.monitor else {
            return;
        };
        let (Ok(registry), Ok(workspace)) = (self.store.registry(), self.store.view()) else {
            return;
        };
        let mut wanted = BTreeSet::new();
        let mut initial_changes = Vec::new();
        for entry in registry.owned_targets() {
            if let Ok(path) = registry.inspect_target(&entry.target_id) {
                let id = entry.target_id.clone();
                wanted.insert(id.clone());
                if !self.watch_keys.contains(&id)
                    && let Ok(bytes) = path.read_guarded()
                {
                    let version = DiskVersion::from_bytes(bytes.as_deref());
                    if entry.confirmed.as_ref() != Some(&version) {
                        initial_changes.push(Change::ExternalChange {
                            target_id: id.clone(),
                            observed_version: version.clone(),
                        });
                    }
                    let _ = monitor.watch(id, path, EventKind::ExternalChange, version);
                }
            }
            if let Some((project, agent)) = entry
                .owner
                .strip_prefix("proj:")
                .and_then(|key| key.split_once(':'))
                && let Some(project) = workspace.projects.get(project)
                && let Some(base) = workspace
                    .agent_configs
                    .get(agent)
                    .and_then(|agent| agent.protected_project_base())
                && let Ok(path) = entry.path.root().authorize(base)
                && path.path().starts_with(path.root().path())
                && project.dir == path.root().path()
            {
                let id = format!("{}:base", entry.target_id);
                wanted.insert(id.clone());
                if !self.watch_keys.contains(&id)
                    && let Ok(bytes) = path.read_guarded()
                {
                    let version = DiskVersion::from_bytes(bytes.as_deref());
                    if entry
                        .confirmed_base
                        .as_ref()
                        .is_some_and(|confirmed| confirmed != &version)
                    {
                        initial_changes.push(Change::BaseUpdated {
                            target_id: entry.target_id.clone(),
                            observed_version: version.clone(),
                        });
                    }
                    let _ = monitor.watch(id, path, EventKind::BaseUpdated, version);
                }
            }
        }
        for id in self.watch_keys.difference(&wanted) {
            monitor.forget(id);
        }
        self.watch_keys = wanted;
        for change in initial_changes {
            self.events.publish(revision, change);
        }
        if let Ok(events) = monitor.wait(Duration::ZERO) {
            for mut event in events {
                if event.kind == EventKind::BaseUpdated {
                    event
                        .target_id
                        .truncate(event.target_id.len() - ":base".len());
                }
                self.events.publish(revision, event.into());
            }
        }
    }

    fn issue(
        &mut self,
        session: &str,
        approval: Approved,
        revision: Option<u64>,
    ) -> Result<String, Problem> {
        let now = Instant::now();
        self.tickets.retain(|_, ticket| now < ticket.expires);
        if self.tickets.len() >= 512 {
            let oldest = self
                .tickets
                .iter()
                .min_by_key(|(_, ticket)| ticket.expires)
                .map(|(key, _)| key.clone())
                .unwrap();
            self.tickets.remove(&oldest);
        }
        let token = snapshot::new_id()?;
        self.tickets.insert(
            token.clone(),
            Ticket {
                session: session.to_owned(),
                expires: now + TICKET_TTL,
                revision,
                approval,
            },
        );
        Ok(token)
    }

    fn ticket(&self, session: &str, token: &str) -> Result<&Ticket, Problem> {
        self.tickets
            .get(token)
            .filter(|ticket| ticket.session == session && Instant::now() < ticket.expires)
            .ok_or_else(Problem::stale)
    }

    fn selected_root(&mut self, session: &str, ticket: &str) -> Result<ApprovedRoot, Problem> {
        let root = self
            .probes
            .for_registration(session, ticket)
            .map_err(|_| Problem::forbidden())?;
        if self
            .isolated
            .as_ref()
            .is_some_and(|isolation| !root.path().starts_with(isolation.path()))
        {
            return Err(Problem::forbidden());
        }
        Ok(root)
    }
}

async fn run<R>(
    state: super::api::AppState,
    job: impl FnOnce(&mut Workbench, &str) -> Result<R, Problem> + Send + 'static,
) -> Result<R, Problem>
where
    R: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut workbench = state.workbench.lock().expect("workbench lock");
        job(&mut workbench, state.security.session_scope())
    })
    .await
    .map_err(|_| {
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "LOCAL_SERVICE_ERROR",
            "本地服务操作失败",
        )
    })?
}

async fn pick(
    State(state): State<super::api::AppState>,
    req: Result<Json<Empty>, JsonRejection>,
) -> Reply {
    input(req)?;
    // A native dialog must not hold the workspace lock while waiting for selection.
    let testing = {
        let mut workbench = state.workbench.lock().expect("workbench lock");
        workbench
            .isolated
            .is_some()
            .then(|| workbench.selections.pop_front())
    };
    let selected = if let Some(testing) = testing {
        testing
    } else {
        tokio::task::spawn_blocking(|| {
            #[cfg(windows)]
            {
                rfd::FileDialog::new().pick_folder()
            }
            #[cfg(not(windows))]
            {
                None::<PathBuf>
            }
        })
        .await
        .map_err(|_| Problem::bad())?
    };
    run(state, move |w, session| {
        if let (Some(root), Some(selection)) = (&w.isolated, &selected)
            && !ApprovedRoot::approve(selection)?
                .path()
                .starts_with(root.path())
        {
            return Err(Problem::forbidden());
        }
        let ticket =
            w.probes
                .issue_for_selection(session, selected.as_deref(), Duration::from_secs(120))?;
        Ok(Json(json!({"cancelled":ticket.is_none(),"ticket":ticket})))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProbeRequest {
    ticket: Option<String>,
    project_id: Option<String>,
}

async fn probe(
    State(state): State<super::api::AppState>,
    req: Result<Json<ProbeRequest>, JsonRejection>,
) -> Reply {
    let body = input(req)?;
    run(state, move |w, session| {
        let probe = match (body.ticket, body.project_id) {
            (Some(ticket), None) => w
                .probes
                .probe(session, &ticket)
                .map_err(|_| Problem::forbidden())?,
            (None, Some(project)) => {
                let project = w
                    .store
                    .view()?
                    .projects
                    .get(&project)
                    .ok_or(StoreError::UnknownTarget)?;
                probe_registered(&ApprovedRoot::approve(&project.dir)?)?
            }
            _ => return Err(Problem::bad()),
        };
        Ok(Json(
            serde_json::to_value(probe).expect("serializable probe"),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Registration {
    base_revision: u64,
    ticket: Option<String>,
    directory: PathBuf,
    detected_path: Option<PathBuf>,
    agent_id: Option<String>,
    project_id: Option<String>,
    name: Option<String>,
    user_file_name: Option<PathBuf>,
    project_file_name: Option<PathBuf>,
    #[serde(default)]
    agent_ids: BTreeSet<String>,
}

async fn register(
    State(state): State<super::api::AppState>,
    req: Result<Json<Registration>, JsonRejection>,
) -> Reply {
    let body = input(req)?;
    run(state, move |w, session| {
        if w.revision() != Some(body.base_revision) {
            return Err(StoreError::Stale.into());
        }
        let root = match (&body.ticket, &body.detected_path) {
            (Some(ticket), None) => w.selected_root(session, ticket)?,
            (None, Some(expected)) => {
                let agent = body.agent_id.as_deref().ok_or_else(Problem::bad)?;
                let workspace = w.store.view()?;
                let cfg = workspace
                    .agent_configs
                    .get(agent)
                    .ok_or(StoreError::UnknownTarget)?;
                if !cfg.enabled || body.user_file_name.is_some() {
                    return Err(Problem::forbidden());
                }
                let (file, _) = w
                    .import_locations
                    .read_primary(workspace, agent, w.isolated.as_ref())
                    .filter(|(file, _)| {
                        file.path() == expected && matches_user_rule_name(cfg, file.path())
                    })
                    .ok_or_else(Problem::stale)?;
                file.root().clone()
            }
            (None, None) => {
                let id = body.project_id.as_deref().ok_or_else(Problem::bad)?;
                let project = w
                    .store
                    .view()?
                    .projects
                    .get(id)
                    .ok_or(StoreError::UnknownTarget)?;
                let prefix = format!("proj:{id}:");
                let registry = w.store.registry()?;
                registry
                    .owned_targets()
                    .filter(|entry| entry.owner.starts_with(&prefix))
                    .filter_map(|entry| registry.inspect_target(&entry.target_id).ok())
                    .find(|path| path.root().path() == project.dir)
                    .map(|path| path.root().clone())
                    .ok_or_else(Problem::forbidden)?
            }
            (Some(_), Some(_)) => return Err(Problem::bad()),
        };
        if ApprovedRoot::approve(&body.directory)? != root {
            return Err(Problem::forbidden());
        }
        let binding = w.store.update_registrations(|workspace, registry| {
            if let Some(agent) = body.agent_id {
                if !body.agent_ids.is_empty()
                    || body.project_id.is_some()
                    || body.project_file_name.is_some()
                {
                    return Err(StoreError::Invalid("invalid registration scope"));
                }
                let config = workspace
                    .agent_configs
                    .get_mut(&agent)
                    .filter(|cfg| cfg.enabled)
                    .ok_or(StoreError::UnknownTarget)?;
                let name = if let Some(requested) = &body.user_file_name {
                    crate::fs_guard::validate_relative(requested)
                        .map_err(|_| StoreError::ProtectedPath)?;
                    crate::rule_import::validate_extension(requested).map_err(|_| {
                        StoreError::Invalid("expected a Markdown or text rule filename")
                    })?;
                    if (!config.custom && config.user_file.is_some())
                        || requested.components().count() != 1
                    {
                        return Err(StoreError::ProtectedPath);
                    }
                    requested.file_name().ok_or(StoreError::ProtectedPath)?
                } else {
                    config
                        .user_file
                        .as_deref()
                        .or(body.detected_path.as_deref())
                        .and_then(Path::file_name)
                        .ok_or(StoreError::ProtectedPath)?
                };
                let key = format!("agent:{agent}");
                let file = root.authorize(Path::new(name))?;
                if let Some(previous) = registry.for_binding(&key) {
                    if !previous.path.aliases(&file) {
                        return Err(StoreError::TargetAlias);
                    }
                    return Ok(vec![previous.target_id.clone()]);
                }
                let peer = match agent.as_str() {
                    "antigravity" => "agent:gemini_cli",
                    "gemini_cli" => "agent:antigravity",
                    _ => "",
                };
                if !config.custom
                    && name.eq_ignore_ascii_case("GEMINI.md")
                    && let Some(shared) = registry.for_binding(peer)
                    && shared.owner == peer
                    && shared.path.aliases(&file)
                {
                    let id = shared.target_id.clone();
                    registry.attach_reader(&key, &id)?;
                    config.user_file = Some(file.path().to_owned());
                    return Ok(vec![id]);
                }
                let id = registry.register(&key, &root, Path::new(name))?;
                config.user_file = Some(file.path().to_owned());
                return Ok(vec![id]);
            }
            if body.user_file_name.is_some()
                || (body.project_file_name.is_some() && body.agent_ids.len() != 1)
            {
                return Err(StoreError::Invalid("invalid project registration fields"));
            }
            if body.agent_ids.is_empty() {
                return Err(StoreError::Invalid("choose at least one agent"));
            }
            let id = body.project_id.map_or_else(snapshot::new_id, Ok)?;
            let project = if let Some(existing) = workspace.projects.get_mut(&id) {
                if ApprovedRoot::approve(&existing.dir)? != root {
                    return Err(StoreError::ProtectedPath);
                }
                existing
                    .enabled_agents
                    .extend(body.agent_ids.iter().cloned());
                existing
            } else {
                let name = body
                    .name
                    .map(|name| name.trim().to_owned())
                    .filter(|n| !n.is_empty())
                    .ok_or(StoreError::Invalid("project name required"))?;
                if workspace
                    .projects
                    .values()
                    .any(|project| project.dir == root.path())
                {
                    return Err(StoreError::TargetAlias);
                }
                workspace
                    .projects
                    .entry(id.clone())
                    .or_insert_with(|| ProjectConfig {
                        id: id.clone(),
                        name,
                        dir: root.path().to_owned(),
                        enabled_agents: body.agent_ids.clone(),
                        active_agent_id: body.agent_ids.iter().next().unwrap().clone(),
                        eol: Eol::Lf,
                        frontmatter_by_agent: BTreeMap::new(),
                        paused: false,
                        items: Vec::new(),
                    })
            };
            let mut registered = Vec::new();
            for agent in body.agent_ids {
                let config = workspace
                    .agent_configs
                    .get(&agent)
                    .filter(|cfg| cfg.enabled)
                    .ok_or(StoreError::UnknownTarget)?;
                if let Some(base) = config.protected_project_base() {
                    registry.protect_team_file(root.authorize(base)?)?;
                }
                let relative = config
                    .project_file
                    .as_deref()
                    .or(body.project_file_name.as_deref());
                if let Some(rel) = relative {
                    if body
                        .project_file_name
                        .as_deref()
                        .is_some_and(|selected| selected != rel)
                    {
                        return Err(StoreError::ProtectedPath);
                    }
                    crate::rule_import::validate_extension(rel)
                        .map_err(|_| StoreError::ProtectedPath)?;
                    let key = format!("proj:{}:{agent}", project.id);
                    let target = if let Some(previous) = registry.for_binding(&key) {
                        if !previous.path.aliases(&root.authorize(rel)?) {
                            return Err(StoreError::TargetAlias);
                        }
                        previous.target_id.clone()
                    } else {
                        registry.register(&key, &root, rel)?
                    };
                    registered.push(target);
                }
            }
            Ok(registered)
        })?;
        w.publish_workspace(w.revision().unwrap());
        let mut data = w.bootstrap()?;
        data["registeredIds"] = json!(binding);
        Ok(Json(data))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SharedGeminiInput {
    base_revision: u64,
    agent_id: String,
    observed_version: DiskVersion,
}

async fn use_shared_gemini(
    State(state): State<super::api::AppState>,
    req: Result<Json<SharedGeminiInput>, JsonRejection>,
) -> Reply {
    let body = input(req)?;
    run(state, move |w, _| {
        if w.revision() != Some(body.base_revision) {
            return Err(StoreError::Stale.into());
        }
        let peer = match body.agent_id.as_str() {
            "antigravity" => "gemini_cli",
            "gemini_cli" => "antigravity",
            _ => return Err(Problem::forbidden()),
        };
        let workspace = w.store.view()?;
        if !workspace
            .agent_configs
            .get(&body.agent_id)
            .is_some_and(|cfg| cfg.enabled && !cfg.custom)
            || !workspace
                .agent_configs
                .get(peer)
                .is_some_and(|cfg| !cfg.custom)
        {
            return Err(Problem::forbidden());
        }
        let known = w
            .import_locations
            .shared_gemini(w.isolated.as_ref())
            .ok_or(FileError::SharedPathUnavailable)?;
        let target = known.revalidate_for_write()?;
        let bytes = target.read_guarded()?.ok_or(StoreError::UnknownTarget)?;
        let actual = DiskVersion::from_bytes(Some(&bytes));
        if actual != body.observed_version {
            return Err(FileError::ExternalModified {
                actual,
                diff: Vec::new(),
            }
            .into());
        }
        compiler::parse_block(&bytes).map_err(FileError::from)?;
        let key = format!("agent:{}", body.agent_id);
        let peer_key = format!("agent:{peer}");
        let registry = w.store.registry()?;
        for entry in [registry.for_binding(&key), registry.for_binding(&peer_key)]
            .into_iter()
            .flatten()
        {
            if !crate::fs_guard::same_path(entry.path.canonical_path(), target.canonical_path()) {
                return Err(StoreError::TargetAlias.into());
            }
            if entry.shared_gemini {
                return Ok(Json(w.bootstrap()?));
            }
        }
        w.store.update_registrations(|workspace, registry| {
            if !workspace
                .imported_sources
                .values()
                .any(|source| source.matches(&target))
            {
                return Err(StoreError::Invalid(
                    "import the shared rule before its first write",
                ));
            }
            let entry = registry
                .for_binding(&key)
                .or_else(|| registry.for_binding(&peer_key));
            let id = if let Some(entry) = entry {
                entry.target_id.clone()
            } else {
                let id = registry.register(&key, target.root(), Path::new("GEMINI.md"))?;
                if registry.get(&id).and_then(|entry| entry.confirmed.as_ref())
                    != Some(&body.observed_version)
                {
                    return Err(StoreError::Stale);
                }
                id
            };
            for (agent, key) in [(&body.agent_id[..], &key), (peer, &peer_key)] {
                let cfg = workspace
                    .agent_configs
                    .get_mut(agent)
                    .ok_or(StoreError::UnknownTarget)?;
                cfg.user_file = Some(target.path().to_owned());
                if registry.for_binding(key).is_none() {
                    registry.attach_reader(key, &id)?;
                }
            }
            registry.enable_shared_gemini(&id)
        })?;
        w.publish_workspace(w.revision().unwrap());
        Ok(Json(w.bootstrap()?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ContextQuery {
    key: String,
}

fn matches_user_rule_name(config: &crate::model::AgentConfig, path: &Path) -> bool {
    config
        .user_file
        .as_deref()
        .and_then(Path::file_name)
        .is_none_or(|name| path.file_name() == Some(name))
}

fn bindings(key: &str) -> Option<(Option<&str>, &str)> {
    if let Some(agent) = key.strip_prefix("agent:") {
        return Some((None, agent));
    }
    let (project, agent) = key.strip_prefix("proj:")?.split_once(':')?;
    Some((Some(project), agent))
}

fn read_target(w: &Workbench, id: &str) -> Result<Option<Vec<u8>>, Problem> {
    Ok(w.store.registry()?.inspect_target(id)?.read_guarded()?)
}

async fn context(
    State(state): State<super::api::AppState>,
    Query(body): Query<ContextQuery>,
) -> Reply {
    run(state, move |w,_| {
        let (project, agent) = bindings(&body.key).ok_or_else(Problem::bad)?;
        let workspace = w.store.view()?;
        let registry = w.store.registry()?;
        let entry = registry.for_binding(&body.key);
        let config = workspace.agent_configs.get(agent).ok_or(StoreError::UnknownTarget)?;
        let codex_home = registry.for_binding("agent:codex").map(|entry| entry.path.root());
        let budget = if agent == "codex" {
            project.and_then(|_| codex_home.and_then(|root| crate::presets::codex_user_budget(root).ok()).or(config.limit_bytes))
        } else { config.limit_bytes };
        let native_user = if registry.for_binding(&format!("agent:{agent}")).is_none() {
            w.import_locations.read_primary(workspace, agent, w.isolated.as_ref())
        } else { None };
        let native_source_path = native_user.as_ref().map(|(path, _)| path.path());
        let detected_directory = native_user.as_ref().filter(|(file, _)| project.is_none()
            && matches_user_rule_name(config, file.path()))
            .map(|(file, _)| file.root().path());
        let (target_path, target) = if let Some(entry) = entry {
            let path = registry.inspect_target(&entry.target_id)?;
            let bytes = path.read_guarded()?;
            (Some(path), bytes)
        } else if let Some((path, bytes)) = native_user.as_ref().filter(|_| project.is_none()) {
            (Some(path.clone()), Some(bytes.clone()))
        } else {
            (None, None)
        };
        let observed = DiskVersion::from_bytes(target.as_deref());
        let shared_gemini = project.is_none()
            && matches!(agent, "antigravity" | "gemini_cli")
            && !config.custom && config.enabled
            && target_path.as_ref().zip(w.import_locations.shared_gemini(w.isolated.as_ref()).as_ref())
                .is_some_and(|(path, known)| !path.is_missing()
                    && crate::fs_guard::same_path(path.canonical_path(), known.canonical_path())
                    && workspace.imported_sources.values().any(|source| source.matches(path)));
        let mut team = None;
        let mut upstream = None;
        let mut team_path = None;
        let mut upstream_path = None;
        let (preview, plan_error, current_plan) = if let Some(entry) = entry {
            match w.engine.plan(&w.store, &entry.target_id, Request::Compile) {
                Ok(plan) => (plan.preview().cloned(), None, Some(plan)),
                Err(error) => (None,Some(Problem::from(error)),None),
            }
        } else { (None, None, None) };
        if let Some(project) = project {
            let p = workspace.projects.get(project).ok_or(StoreError::UnknownTarget)?;
            if let Some(entry) = entry {
                let cfg = workspace.agent_configs.get(agent).ok_or(StoreError::UnknownTarget)?;
                if let Some(base_file) = cfg.protected_project_base() {
                    let root = entry.path.root();
                    if root.path() == p.dir {
                        let file = root.authorize(base_file)?;
                        team = file.read_guarded()?;
                        team_path = Some(file);
                    }
                }
            }
            if let Some(user) = registry.for_binding(&format!("agent:{agent}")) {
                let file = registry.inspect_target(&user.target_id)?;
                upstream = file.read_guarded()?;
                upstream_path = Some(file);
            } else if let Some((path, bytes)) = &native_user {
                upstream_path = Some(path.clone());
                upstream = Some(bytes.clone());
            }
        }
        let preview = if preview.is_some() {
            preview
        } else {
            let peer_sources = w.engine.project_native_sources(&w.store, workspace, agent)?;
            let user_native: Vec<_> = peer_sources.iter().filter_map(|(path, _, native)| native.then_some(path)).collect();
            let owned = entry.is_some_and(|entry| w.engine.owns_generated_file(&w.store,&entry.target_id,&observed));
            let managed = entry.and_then(|entry| w.engine.current_range(entry, target.as_deref()).ok().flatten());
            let input = FileInput { current: target.as_deref(), exclusive_version: owned.then_some(&observed), managed };
            if let Some(project) = project {
                compiler::compile_project_with_sources(workspace,project,agent,ProjectInputs {
                    target: input, team_base:team.as_deref(),
                    upstream:FileInput{current:upstream.as_deref(),managed:registry.for_binding(&format!("agent:{agent}"))
                        .and_then(|entry| w.engine.current_range(entry, upstream.as_deref()).ok().flatten()),..Default::default()},
                }, compiler::ProjectPaths {
                    target: target_path.as_ref(),
                    upstream: upstream_path.as_ref(),
                    team_base: team_path.as_ref(),
                    user_native: &user_native,
                }).ok()
            } else {
                compiler::compile_user_with_sources(workspace,agent,input,target_path.as_ref(), &user_native).ok()
            }
        };
        let planned = if let Some(plan) = &current_plan { plan.result_text().map(str::to_owned) }
            else { preview.as_ref().and_then(|preview| match &preview.action {
                compiler::FileAction::Unchanged => target.as_deref().and_then(|bytes| std::str::from_utf8(bytes).ok()).map(str::to_owned),
                compiler::FileAction::Write(bytes) => String::from_utf8(bytes.clone()).ok(),
                compiler::FileAction::Delete => None,
            }) };
        let team_version = DiskVersion::from_bytes(team.as_deref());
        let base_changed = entry.and_then(|entry| entry.confirmed_base.as_ref()).is_some_and(|version| *version != team_version);
        let budget_used = preview.as_ref().map(|preview| if agent == "codex" { preview.file_bytes } else { preview.effective_bytes });
        let plan_error = plan_error.as_ref().map(Problem::data);
        let diff = current_plan.as_ref().map(|plan| plan.changes());
        Ok(Json(json!({"revision":workspace.revision,"targetId":entry.map(|entry| &entry.target_id),"nativeSourcePath":native_source_path,"detectedDirectory":detected_directory,"sharedGeminiAvailable":shared_gemini,
            "observedVersion":observed,"preview":preview.as_ref().map(preview_data),"resultText":planned,
            "budgetBytes":budget,"budgetUsedBytes":budget_used,"overBudget":budget_used.zip(budget).is_some_and(|(used,budget)| used > budget),
            "currentText":target.and_then(|bytes| String::from_utf8(bytes).ok()),"diff":diff,
            "teamVersion":team_version,"teamText":team.and_then(|bytes| String::from_utf8(bytes).ok()),
            "baseChanged":base_changed,"error":plan_error})))
    }).await
}

fn preview_data(preview: &compiler::Preview) -> Value {
    json!({"segs":preview.segs, "fileBytes":preview.file_bytes,
        "effectiveBytes":preview.effective_bytes,"resultVersion":preview.result_version})
}

#[derive(Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Action {
    #[default]
    Compile,
    Overwrite,
    Absorb,
    Reconcile,
    Repair,
    MergeTeam,
    Restore,
    Detach,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviewInput {
    target_id: String,
    revision: u64,
    #[serde(default)]
    action: Action,
    observed_version: Option<DiskVersion>,
    corrected: Option<String>,
    #[serde(default)]
    edits: Vec<ReviewedEdit>,
}

fn plan_for(w: &Workbench, req: &PreviewInput) -> Result<Plan, Problem> {
    if w.revision() != Some(req.revision) {
        return Err(StoreError::Stale.into());
    }
    let reviewed = || req.observed_version.as_ref().ok_or_else(Problem::bad);
    let action = match req.action {
        Action::Compile => Request::Compile,
        Action::Overwrite => Request::ReplaceExternal(reviewed()?),
        Action::Absorb => Request::Absorb {
            reviewed: reviewed()?,
        },
        Action::Reconcile => Request::Reconcile {
            reviewed: reviewed()?,
            edits: &req.edits,
        },
        Action::Repair => Request::Repair {
            reviewed: reviewed()?,
            corrected: req
                .corrected
                .as_deref()
                .ok_or_else(Problem::bad)?
                .as_bytes(),
        },
        Action::MergeTeam => Request::MergeTeam(reviewed()?),
        Action::Detach => Request::Detach {
            reviewed: reviewed()?,
        },
        Action::Restore => return Err(Problem::bad()),
    };
    Ok(w.engine.plan(&w.store, &req.target_id, action)?)
}

fn plan_data(plan: &Plan) -> Value {
    json!({"targetId":plan.target_id(),"observedVersion":plan.target_version(),"resultVersion":plan.result_version(),
        "resultText":plan.result_text(),"beforeText":plan.before_text(),"diff":plan.changes(),"hadManagedRules":plan.had_managed_rules(),
        "preview":plan.preview().map(preview_data),"changed":plan.target_version()!=&plan.result_version()})
}

fn approve_file(
    w: &mut Workbench,
    session: &str,
    revision: u64,
    plan: Plan,
    action: Action,
) -> Reply {
    let mut result = plan_data(&plan);
    let token = w.issue(
        session,
        Approved::File(Box::new(plan), action, None),
        Some(revision),
    )?;
    result["previewToken"] = json!(token);
    result["revision"] = json!(revision);
    Ok(Json(result))
}

async fn compile_preview(
    State(state): State<super::api::AppState>,
    req: Result<Json<PreviewInput>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, session| {
        let plan = plan_for(w, &req)?;
        approve_file(w, session, req.revision, plan, req.action)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DiffQuery {
    preview_token: String,
}
async fn bound_diff(
    State(state): State<super::api::AppState>,
    Query(query): Query<DiffQuery>,
) -> Reply {
    run(state, move |w, session| {
        let ticket = w.ticket(session, &query.preview_token)?;
        let Approved::File(plan, _, _) = &ticket.approval else {
            return Err(Problem::bad());
        };
        Ok(Json(plan_data(plan)))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TargetQuery {
    target_id: String,
}
async fn conflict(
    State(state): State<super::api::AppState>,
    Query(query): Query<TargetQuery>,
) -> Reply {
    run(state, move |w, _| {
        let bytes = read_target(w, &query.target_id)?;
        let version = DiskVersion::from_bytes(bytes.as_deref());
        let (review, error) = match w.engine.inspect_conflict(&w.store, &query.target_id) {
            Ok((observed, review)) if observed == version => (Some(review), None),
            Ok(_) => return Err(Problem::stale()),
            Err(error) => (None, Some(Problem::from(error).data())),
        };
        Ok(Json(
            json!({"observedVersion":version,"review":review,"error":error,
            "text":bytes.and_then(|bytes| String::from_utf8(bytes).ok())}),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Confirm {
    preview_token: String,
    operation_id: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommitRoute {
    Write,
    Repair,
    Resolve,
    Detach,
}

fn action_allowed(route: CommitRoute, action: Action) -> bool {
    match route {
        CommitRoute::Write => matches!(action, Action::Compile | Action::MergeTeam),
        CommitRoute::Repair => action == Action::Repair,
        CommitRoute::Resolve => matches!(
            action,
            Action::Overwrite | Action::Absorb | Action::Reconcile
        ),
        CommitRoute::Detach => action == Action::Detach,
    }
}

impl Workbench {
    fn check_receipt(&self, operation: &str, key: &str) -> Result<Option<Value>, Problem> {
        snapshot::check_id(operation)?;
        match self.receipts.get(operation) {
            Some((stored, result)) if stored == key => Ok(Some(result.clone())),
            Some(_) => Err(Problem::new(
                StatusCode::CONFLICT,
                "OPERATION_REUSED",
                "该操作编号已用于其他确认",
            )),
            None => Ok(None),
        }
    }

    fn record_file(&mut self, receipt: &crate::file_tx::Receipt, revision_before: Option<u64>) {
        if let Some(watcher) = &mut self.monitor {
            watcher.note_committed(&receipt.target_id, receipt.version.clone());
        }
        let revision = self.revision().unwrap_or_default();
        // Refresh other tabs on both a file commit and a draft-changing conflict decision.
        if receipt.changed || revision_before != Some(revision) {
            self.publish_workspace(revision);
        }
    }
}

fn receipt_data(receipt: &crate::file_tx::Receipt) -> Value {
    json!({"targetId":receipt.target_id,"status":if receipt.changed {"written"} else {"alreadyApplied"},
        "version":receipt.version,"snapId":receipt.snapshot_id,"ignoreCleanupPending":receipt.ignore_cleanup_pending})
}

async fn commit_file(state: super::api::AppState, req: Confirm, route: CommitRoute) -> Reply {
    run(state, move |w, session| {
        let key = format!("{session}/{}/{:?}", req.preview_token, route as u8);
        if let Some(result) = w.check_receipt(&req.operation_id, &key)? {
            return Ok(Json(result));
        }
        let ticket = w.ticket(session, &req.preview_token)?;
        let Approved::File(_, action, _) = &ticket.approval else {
            return Err(Problem::bad());
        };
        if !action_allowed(route, *action) {
            return Err(Problem::bad());
        }
        let revision = ticket.revision;
        let Workbench {
            tickets,
            engine,
            store,
            ..
        } = w;
        let Approved::File(plan, _, _) = &tickets[&req.preview_token].approval else {
            unreachable!()
        };
        let receipt = engine.commit(store, plan, &req.operation_id)?;
        w.record_file(&receipt, revision);
        let data = receipt_data(&receipt);
        w.receipts.insert(req.operation_id, (key, data.clone()));
        Ok(Json(data))
    })
    .await
}

async fn write(
    State(state): State<super::api::AppState>,
    req: Result<Json<Confirm>, JsonRejection>,
) -> Reply {
    commit_file(state, input(req)?, CommitRoute::Write).await
}
async fn repair(
    State(state): State<super::api::AppState>,
    req: Result<Json<Confirm>, JsonRejection>,
) -> Reply {
    commit_file(state, input(req)?, CommitRoute::Repair).await
}
async fn resolve(
    State(state): State<super::api::AppState>,
    req: Result<Json<Confirm>, JsonRejection>,
) -> Reply {
    commit_file(state, input(req)?, CommitRoute::Resolve).await
}
async fn detach(
    State(state): State<super::api::AppState>,
    req: Result<Json<Confirm>, JsonRejection>,
) -> Reply {
    commit_file(state, input(req)?, CommitRoute::Detach).await
}

async fn sync_base(
    State(state): State<super::api::AppState>,
    RoutePath(project): RoutePath<String>,
    req: Result<Json<PreviewInput>, JsonRejection>,
) -> Reply {
    let mut req = input(req)?;
    req.action = Action::MergeTeam;
    run(state, move |w, session| {
        let row = w
            .store
            .registry()?
            .get(&req.target_id)
            .ok_or(StoreError::UnknownTarget)?;
        if bindings(&row.owner).and_then(|(p, _)| p) != Some(&project) {
            return Err(Problem::bad());
        }
        let plan = plan_for(w, &req)?;
        approve_file(w, session, req.revision, plan, req.action)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BatchInput {
    revision: u64,
    target_ids: Vec<String>,
}

async fn batch_preview(
    State(state): State<super::api::AppState>,
    req: Result<Json<BatchInput>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, session| {
        if w.revision() != Some(req.revision) {
            return Err(StoreError::Stale.into());
        }
        let unique: BTreeSet<_> = req.target_ids.iter().collect();
        if unique.len() != req.target_ids.len() || !(1..=100).contains(&unique.len()) {
            return Err(Problem::bad());
        }
        let mut waiting = req.target_ids;
        let registry = w.store.registry()?;
        waiting.sort_by_key(|id| {
            registry
                .get(id)
                .is_none_or(|entry| !entry.owner.starts_with("agent:"))
        });
        let mut steps: Vec<BatchStep> = Vec::new();
        while !waiting.is_empty() {
            let mut next = Vec::new();
            let count = waiting.len();
            for id in waiting {
                let projected: BTreeMap<_, _> = steps
                    .iter()
                    .filter_map(|step| step.plan.as_ref().ok().map(|plan| (step.id.clone(), plan)))
                    .collect();
                let plan = w
                    .engine
                    .plan_projected(&w.store, &id, Request::Compile, &projected);
                if matches!(plan, Err(FileError::DependencyPending)) {
                    next.push(id);
                    continue;
                }
                let requires = plan
                    .as_ref()
                    .map_or_else(|_| Vec::new(), |p| p.projected_dependencies().to_vec());
                steps.push(BatchStep {
                    id,
                    requires,
                    plan: plan.map_err(Problem::from),
                });
            }
            if next.len() == count {
                let scope = |id: &str| registry.get(id).and_then(|entry| bindings(&entry.owner));
                let cycles: Vec<_> = next
                    .iter()
                    .filter(|id| {
                        let Some((project, agent)) = scope(id) else {
                            return false;
                        };
                        let opposite = next.iter().any(|peer| {
                            scope(peer).is_some_and(|(peer_project, peer_agent)| {
                                peer_agent == agent && peer_project.is_some() != project.is_some()
                            })
                        });
                        let blocked_elsewhere = registry.owned_targets().any(|entry| {
                            bindings(&entry.owner)
                                .is_some_and(|(_, owner_agent)| owner_agent == agent)
                                && !next.contains(&entry.target_id)
                                && !steps
                                    .iter()
                                    .any(|step| step.id == entry.target_id && step.plan.is_ok())
                        });
                        opposite && !blocked_elsewhere
                    })
                    .collect();
                if !cycles.is_empty() {
                    return Err(Problem {
                        status: StatusCode::CONFLICT,
                        code: "DEPENDENCY_CYCLE",
                        message: "这些目标需要分两次修改配置后同步",
                        details: Some(json!({"targetIds":cycles})),
                    });
                }
                steps.extend(next.into_iter().map(|id| BatchStep {
                    id,
                    requires: Vec::new(),
                    plan: Err(FileError::DependencyPending.into()),
                }));
                break;
            }
            waiting = next;
        }
        let items: Vec<_> = steps
            .iter()
            .map(|step| match &step.plan {
                Ok(plan) => {
                    json!({"targetId":step.id,"requires":step.requires,"plan":plan_data(plan)})
                }
                Err(e) => json!({"targetId":step.id,"error":e.data()}),
            })
            .collect();
        let token = w.issue(session, Approved::Batch(steps), Some(req.revision))?;
        Ok(Json(
            json!({"planToken":token,"items":items,"revision":req.revision}),
        ))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfirmBatch {
    plan_token: String,
    operation_id: String,
}

async fn batch_write(
    State(state): State<super::api::AppState>,
    req: Result<Json<ConfirmBatch>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state,move |w,session| {
        let key=format!("{session}/batch/{}",req.plan_token);
        if let Some(data)=w.check_receipt(&req.operation_id,&key)? { return Ok(Json(data)); }
        if req.operation_id.len()>80 { return Err(Problem::bad()); }
        let ticket=w.ticket(session,&req.plan_token)?;
        if ticket.revision!=w.revision() { return Err(StoreError::Stale.into()); }
        let Approved::Batch(steps)=&ticket.approval else { return Err(Problem::bad()); };
        let initial:BTreeMap<_,_>=steps.iter().filter_map(|step| step.plan.as_ref().ok().map(|plan| {
            let live=read_target(w,&step.id).and_then(|bytes| {
                let version=DiskVersion::from_bytes(bytes.as_deref());
                if plan.target_version()==&version { Ok(()) }
                else { Err(FileError::ExternalModified{actual:version,diff:Vec::new()}.into()) }
            });
            (step.id.clone(),live)
        })).collect();
        let revision=ticket.revision;
        let Workbench{engine,store,tickets,..}=w;
        let Approved::Batch(steps)=&tickets[&req.plan_token].approval else { unreachable!() };
        let mut items=Vec::new();
        let mut successful=BTreeSet::new();
        let mut receipts=Vec::new();
        for (index,step) in steps.iter().enumerate() {
            let data=if step.requires.iter().any(|id| !successful.contains(id)) {
                json!({"targetId":step.id,"status":"skipped","error":Problem::from(FileError::DependencyPending).data()})
            } else if let Ok(plan)=&step.plan {
                match &initial[&step.id] {
                    Err(error)=>json!({"targetId":step.id,"status":"failed","error":error.data()}),
                    Ok(())=>match engine.commit(store,plan,&format!("batch-{}-{index}",req.operation_id)) {
                        Ok(receipt)=>{ successful.insert(step.id.clone()); let data=receipt_data(&receipt); receipts.push(receipt); data }
                        Err(error)=>json!({"targetId":step.id,"status":"failed","error":Problem::from(error).data()}),
                    }
                }
            } else {
                let error=step.plan.as_ref().unwrap_err();
                json!({"targetId":step.id,"status":if error.code=="DEPENDENCY_PENDING"{"skipped"}else{"failed"},"error":error.data()})
            };
            items.push(data);
        }
        for receipt in &receipts { w.record_file(receipt,revision); }
        let data=json!({"items":items});
        w.receipts.insert(req.operation_id,(key,data.clone()));
        Ok(Json(data))
    }).await
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum SnapshotScope {
    File,
    Global,
    Workspace,
}

impl SnapshotScope {
    fn key(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Global => "global",
            Self::Workspace => "workspace",
        }
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SnapshotQuery {
    scope: SnapshotScope,
    target_id: Option<String>,
}

impl SnapshotQuery {
    fn target<'a>(&'a self, w: &Workbench) -> Result<Option<&'a str>, Problem> {
        match (self.scope, self.target_id.as_deref()) {
            (SnapshotScope::File, Some(id)) => {
                w.store
                    .registry()?
                    .get(id)
                    .ok_or(StoreError::UnknownTarget)?;
                Ok(Some(id))
            }
            (SnapshotScope::File, None) | (_, Some(_)) => Err(Problem::bad()),
            (_, None) => Ok(None),
        }
    }
}

fn file_snapshot(file: &snapshot::FileSnapshot) -> Value {
    json!({"id":file.id,"note":file.note,"createdAtMs":file.created_at_ms,"kind":file.kind,"version":file.version})
}

async fn list_snapshots(
    State(state): State<super::api::AppState>,
    Query(query): Query<SnapshotQuery>,
) -> Reply {
    run(state, move |w, _| {
        let snapshots = w.engine.snapshots();
        let items: Vec<Value> = if let Some(target) = query.target(w)? {
            snapshots
                .list_files(target)?
                .iter()
                .map(file_snapshot)
                .collect()
        } else {
            snapshots
                .list_configuration(query.scope.key())?
                .into_iter()
                .rev()
                .map(|id| {
                    let metadata = snapshots.configuration_metadata(query.scope.key(), &id)?;
                    Ok::<_, Problem>(
                        serde_json::to_value(metadata).expect("serializable checkpoint metadata"),
                    )
                })
                .collect::<Result<_, _>>()?
        };
        Ok(Json(json!({"items":items})))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateSnapshot {
    scope: SnapshotScope,
    target_id: Option<String>,
    #[serde(default)]
    note: String,
    revision: u64,
}

async fn create_snapshot(
    State(state): State<super::api::AppState>,
    req: Result<Json<CreateSnapshot>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, _| {
        if w.revision() != Some(req.revision) {
            return Err(StoreError::Stale.into());
        }
        let query = SnapshotQuery {
            scope: req.scope,
            target_id: req.target_id,
        };
        let id = if let Some(target) = query.target(w)? {
            w.engine.capture_file(&w.store, target, &req.note)?
        } else {
            let workspace = w.store.view()?;
            if query.scope == SnapshotScope::Global {
                w.engine.snapshots().save_global_as(
                    workspace,
                    snapshot::SnapshotKind::Manual,
                    &req.note,
                )?
            } else {
                w.engine.snapshots().save_workspace_as(
                    workspace,
                    snapshot::SnapshotKind::Manual,
                    &req.note,
                )?
            }
        };
        Ok(Json(json!({"id":id})))
    })
    .await
}

fn checkpoint(w: &Workbench, query: &SnapshotQuery, id: &str) -> Result<Value, Problem> {
    let snapshots = w.engine.snapshots();
    if let Some(target) = query.target(w)? {
        let file = snapshots.read_file(target, id)?;
        Ok(
            json!({"snapshot":file_snapshot(&file),"text":file.bytes.and_then(|bytes|String::from_utf8(bytes).ok())}),
        )
    } else {
        Ok(json!({"id":id,"configuration":snapshots.configuration_body(query.scope.key(),id)?}))
    }
}

async fn snapshot_body(
    State(state): State<super::api::AppState>,
    RoutePath(id): RoutePath<String>,
    Query(query): Query<SnapshotQuery>,
) -> Reply {
    run(state, move |w, _| Ok(Json(checkpoint(w, &query, &id)?))).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RestoreInput {
    scope: SnapshotScope,
    target_id: Option<String>,
    revision: Option<u64>,
    observed_version: Option<DiskVersion>,
}

async fn restore_preview(
    State(state): State<super::api::AppState>,
    RoutePath(id): RoutePath<String>,
    req: Result<Json<RestoreInput>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state,move |w,session| {
        if w.revision()!=req.revision { return Err(StoreError::Stale.into()); }
        let query=SnapshotQuery{scope:req.scope,target_id:req.target_id};
        let historical=checkpoint(w,&query,&id)?;
        if let Some(target)=query.target(w)? {
            let reviewed=req.observed_version.as_ref().ok_or_else(Problem::bad)?;
            let plan=w.engine.plan(&w.store,target,Request::Restore{snapshot:&id,reviewed})?;
            let mut result=plan_data(&plan);
            let token=w.issue(session,Approved::File(Box::new(plan),Action::Restore,Some(id)),req.revision)?;
            result["previewToken"]=json!(token);
            return Ok(Json(result));
        }
        if req.revision.is_none() && query.scope!=SnapshotScope::Workspace { return Err(StoreError::RecoveryRequired.into()); }
        let affected:Vec<_>=w.store.registry().map(|reg|reg.owned_targets().map(|target|target.owner.clone()).collect()).unwrap_or_default();
        let token=w.issue(session,Approved::Configuration(query,id),req.revision)?;
        Ok(Json(json!({"previewToken":token,"configuration":historical["configuration"],"affectedTargets":affected})))
    }).await
}

async fn restore(
    State(state): State<super::api::AppState>,
    RoutePath(id): RoutePath<String>,
    req: Result<Json<Confirm>, JsonRejection>,
) -> Reply {
    let req = input(req)?;
    run(state, move |w, session| {
        let key = format!("{session}/restore/{id}/{}", req.preview_token);
        if let Some(data) = w.check_receipt(&req.operation_id, &key)? {
            return Ok(Json(data));
        }
        let ticket = w.ticket(session, &req.preview_token)?;
        if ticket.revision != w.revision() {
            return Err(StoreError::Stale.into());
        }
        let revision = ticket.revision;
        let Workbench {
            store,
            engine,
            tickets,
            ..
        } = w;
        let data = match &tickets[&req.preview_token].approval {
            Approved::Configuration(query, snapshot) if snapshot == &id => {
                let new_revision = match query.scope {
                    SnapshotScope::Global => engine.snapshots().restore_global(store, &id)?,
                    SnapshotScope::Workspace => engine.snapshots().restore_workspace(store, &id)?,
                    SnapshotScope::File => return Err(Problem::bad()),
                };
                w.publish_workspace(new_revision);
                json!({"revision":new_revision,"status":"restored"})
            }
            Approved::File(plan, Action::Restore, Some(snapshot)) if snapshot == &id => {
                let receipt = engine.commit(store, plan, &req.operation_id)?;
                w.record_file(&receipt, revision);
                receipt_data(&receipt)
            }
            _ => return Err(Problem::bad()),
        };
        w.receipts.insert(req.operation_id, (key, data.clone()));
        Ok(Json(data))
    })
    .await
}
