use atelier_prompt_manager::{
    compiler::{END_MARKER, START_MARKER},
    conflict::{self, ManagedChangeKind, ManagedSection},
    file_tx::{FileEngine, FileError, Request},
    fs_guard::ApprovedRoot,
    git_exclude::{GitError, GitExclude},
    model::{
        BoardItem, DiskVersion, Eol, Piece, PieceLayer, ProjectConfig, StoreError, WorkspaceStore,
    },
    presets::initial_workspace,
    snapshot::{SnapshotKind, Snapshots},
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git(directory: &Path, args: &[&str]) -> Vec<u8> {
    let result = Command::new("git")
        .current_dir(directory)
        .args([
            "-c",
            "user.name=ATELIER fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        args.join(" "),
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn init(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["commit", "--allow-empty", "-qm", "start"]);
}

fn target(root: &Path, relative: &str) -> atelier_prompt_manager::fs_guard::AuthorizedPath {
    ApprovedRoot::approve(root)
        .unwrap()
        .authorize(Path::new(relative))
        .unwrap()
}

const ID1: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ID2: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn exact_ignore_is_idempotent_and_shared_by_linked_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    init(&project);
    let folder = project.join("sub");
    fs::create_dir(&folder).unwrap();
    let exclude = project.join(".git/info/exclude");
    let outside = b"# hand-written\r\n*.keep\r\n";
    fs::write(&exclude, outside).unwrap();
    let rules = target(&folder, "规则 [1]!.md");
    let guard = GitExclude::discover(rules.root(), &rules).unwrap().unwrap();
    guard.protect(ID1).unwrap();
    let first = fs::read(&exclude).unwrap();
    assert!(first.starts_with(outside));
    assert!(String::from_utf8_lossy(&first).contains(r"/sub/规则\ \[1\]\!.md"));
    guard.protect(ID1).unwrap();
    assert_eq!(fs::read(&exclude).unwrap(), first);

    let linked = temp.path().join("worktree");
    let linked_arg = linked.to_str().unwrap();
    git(&project, &["worktree", "add", "-q", "--detach", linked_arg]);
    fs::create_dir(linked.join("sub")).unwrap();
    let other = target(&linked.join("sub"), "规则 [1]!.md");
    let other_guard = GitExclude::discover(other.root(), &other).unwrap().unwrap();
    assert_eq!(guard.exclude_path(), other_guard.exclude_path());
    other_guard.protect(ID2).unwrap();
    guard.release(ID1).unwrap();
    git(&linked, &["check-ignore", "-q", "--", "sub/规则 [1]!.md"]);
    other_guard.release(ID2).unwrap();
    assert_eq!(fs::read(&exclude).unwrap(), outside);
}

#[test]
fn submodule_and_ordinary_directory_are_classified() {
    let temp = tempfile::tempdir().unwrap();
    let upstream = temp.path().join("upstream");
    let superproject = temp.path().join("superproject");
    init(&upstream);
    init(&superproject);
    git(
        &superproject,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            upstream.to_str().unwrap(),
            "module",
        ],
    );
    let module = superproject.join("module");
    let rules = target(&module, "CLAUDE.local.md");
    let guard = GitExclude::discover(rules.root(), &rules).unwrap().unwrap();
    assert!(
        guard
            .exclude_path()
            .ends_with(".git/modules/module/info/exclude")
    );
    guard.protect(ID1).unwrap();
    git(&module, &["check-ignore", "-q", "CLAUDE.local.md"]);
    let ordinary = target(temp.path(), "notes.md");
    assert!(
        GitExclude::discover(ordinary.root(), &ordinary)
            .unwrap()
            .is_none()
    );
}

#[test]
fn tracked_rules_and_failed_exclusions_block_mutation() {
    let mut scenario = Fixture::new("claude");
    scenario.write_user();
    fs::write(&scenario.output, "already tracked").unwrap();
    git(&scenario.project, &["add", "--force", "CLAUDE.local.md"]);
    assert!(matches!(
        scenario
            .engine
            .plan(&scenario.store, &scenario.project_id, Request::Compile),
        Err(FileError::Git(GitError::Tracked))
    ));
    assert_eq!(fs::read(&scenario.output).unwrap(), b"already tracked");

    let mut scenario = Fixture::new("claude");
    scenario.write_user();
    let plan = scenario
        .engine
        .plan(&scenario.store, &scenario.project_id, Request::Compile)
        .unwrap();
    let exclude = scenario.project.join(".git/info/exclude");
    fs::write(&exclude, b"# atelier-prompt-manager:start\n").unwrap();
    assert!(matches!(
        scenario
            .engine
            .commit(&mut scenario.store, &plan, "bad-exclude"),
        Err(FileError::Git(GitError::InvalidExclude))
    ));
    assert!(!scenario.output.exists());
    assert!(
        scenario
            .engine
            .recover(&mut scenario.store)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn snapshots_preserve_existence_and_roll_automatics_only() {
    let temp = tempfile::tempdir().unwrap();
    let snapshots = Snapshots::new(temp.path());
    let origin = snapshots.freeze_origin(ID1, None).unwrap();
    assert_eq!(origin.version, DiskVersion::Missing);
    assert_eq!(
        snapshots.freeze_origin(ID1, Some(b"")).unwrap().version,
        DiskVersion::Missing
    );
    let manual = snapshots
        .save_file(ID1, SnapshotKind::Manual, Some(b""), "empty")
        .unwrap();
    assert_eq!(manual.bytes.as_deref(), Some(&b""[..]));
    for index in 0..52u8 {
        snapshots
            .save_file(ID1, SnapshotKind::Automatic, Some(&[index]), "rolling")
            .unwrap();
    }
    let entries = snapshots.list_files(ID1).unwrap();
    assert_eq!(entries.len(), 52);
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.kind == SnapshotKind::Automatic)
            .count(),
        50
    );
    assert!(snapshots.read_file(ID1, &manual.id).is_ok());
    assert!(snapshots.read_file(ID1, "../escape").is_err());
}

#[test]
fn restoring_global_history_does_not_change_other_references() {
    let mut fixture = Fixture::new("claude");
    let snap = fixture
        .engine
        .snapshots()
        .save_global(fixture.store.view().unwrap())
        .unwrap();
    let checkpoint = fixture
        .engine
        .snapshots()
        .save_workspace(fixture.store.view().unwrap())
        .unwrap();
    fixture.edit(|state| {
        state.pieces.get_mut("shared").unwrap().body = "later".into();
    });
    let restored = fixture
        .engine
        .snapshots()
        .restore_global(&mut fixture.store, &snap)
        .unwrap();
    let edited = fixture.store.view().unwrap();
    assert_eq!(edited.revision, restored);
    assert_eq!(edited.pieces["shared"].body, "later");
    assert_ne!(edited.global_items[0].piece_id.as_deref(), Some("shared"));
    let final_revision = fixture
        .engine
        .snapshots()
        .restore_workspace(&mut fixture.store, &checkpoint)
        .unwrap();
    assert!(final_revision > restored);
    assert_eq!(
        fixture.store.view().unwrap().pieces["shared"].body,
        "global content"
    );
}

#[test]
fn codex_write_conflict_overwrite_base_reconfirmation_and_detach() {
    let mut fixture = Fixture::new("codex");
    fixture.write_user();
    let plan = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    let receipt = fixture
        .engine
        .commit(&mut fixture.store, &plan, "project-initial")
        .unwrap();
    assert!(receipt.changed);
    let deployed = fs::read(&fixture.output).unwrap();
    assert!(deployed.starts_with(&fs::read(&fixture.team).unwrap()));
    assert!(!String::from_utf8_lossy(&deployed).contains("global content"));
    assert_eq!(
        fixture
            .engine
            .commit(&mut fixture.store, &plan, "project-initial")
            .unwrap()
            .snapshot_id,
        receipt.snapshot_id
    );

    let stale = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    let edited = String::from_utf8(deployed.clone())
        .unwrap()
        .replace("project content", "external project content");
    fs::write(&fixture.output, &edited).unwrap();
    assert!(matches!(
        fixture.engine.commit(&mut fixture.store, &stale, "stale"),
        Err(FileError::ExternalModified { .. })
    ));
    let (reviewed, diff) = fixture
        .engine
        .inspect_conflict(&fixture.store, &fixture.project_id)
        .unwrap();
    assert!(diff.ambiguous);
    assert_eq!(diff.managed_changes[0].kind, ManagedChangeKind::Replace);
    assert_eq!(diff.managed_changes[0].affected, ["project-local"]);
    let overwrite = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::ReplaceExternal(&reviewed),
        )
        .unwrap();
    fs::write(&fixture.output, edited.clone() + "\n").unwrap();
    assert!(matches!(
        fixture
            .engine
            .commit(&mut fixture.store, &overwrite, "stale-overwrite"),
        Err(FileError::ExternalModified { .. })
    ));
    fs::write(&fixture.output, &edited).unwrap();
    let overwrite = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::ReplaceExternal(&reviewed),
        )
        .unwrap();
    let recovered = fixture
        .engine
        .commit(&mut fixture.store, &overwrite, "reviewed-overwrite")
        .unwrap();
    assert_eq!(fs::read(&fixture.output).unwrap(), deployed);
    let backup = fixture
        .engine
        .snapshots()
        .read_file(&fixture.project_id, &recovered.snapshot_id)
        .unwrap();
    assert_eq!(backup.bytes.as_deref(), Some(edited.as_bytes()));
    let old_snapshot = fixture
        .engine
        .capture_file(&fixture.store, &fixture.project_id, "before team refresh")
        .unwrap();

    fs::write(&fixture.team, "# latest team\r\n").unwrap();
    let confirmed = overwrite.result_version();
    let absorbed = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Absorb {
                reviewed: &confirmed,
            },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &absorbed, "accept-current-file")
        .unwrap();
    assert!(matches!(
        fixture
            .engine
            .plan(&fixture.store, &fixture.project_id, Request::Compile),
        Err(FileError::BaseChanged)
    ));
    let base = DiskVersion::from_bytes(Some(b"# latest team\r\n"));
    let refreshed = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::MergeTeam(&base),
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &refreshed, "team-updated")
        .unwrap();
    let restore = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Restore {
                snapshot: &old_snapshot,
                reviewed: &refreshed.result_version(),
            },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &restore, "restore-old-team-mirror")
        .unwrap();
    assert_eq!(fs::read(&fixture.output).unwrap(), deployed);
    assert!(matches!(
        fixture
            .engine
            .plan(&fixture.store, &fixture.project_id, Request::Compile),
        Err(FileError::BaseChanged)
    ));
    let version = restore.result_version();
    let detach = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Detach { reviewed: &version },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &detach, "detached")
        .unwrap();
    assert!(!fixture.output.exists());
    assert_eq!(fs::read(&fixture.team).unwrap(), b"# latest team\r\n");
    assert!(
        !String::from_utf8_lossy(&fs::read(fixture.project.join(".git/info/exclude")).unwrap())
            .contains("AGENTS.override.md")
    );
}

#[test]
fn codex_preserves_personal_override_present_before_registration() {
    let original = b"# Personal override\r\n";
    let mut scenario = Fixture::with_existing("codex", Some(original));
    scenario.write_user();
    let version = DiskVersion::from_bytes(Some(original));
    assert!(matches!(
        scenario
            .engine
            .plan(&scenario.store, &scenario.project_id, Request::Compile),
        Err(FileError::Compile(
            atelier_prompt_manager::compiler::CompileError::OverrideProtected
        ))
    ));
    assert!(
        scenario
            .engine
            .plan(
                &scenario.store,
                &scenario.project_id,
                Request::ReplaceExternal(&version),
            )
            .is_err()
    );
    let detach = scenario
        .engine
        .plan(
            &scenario.store,
            &scenario.project_id,
            Request::Detach { reviewed: &version },
        )
        .unwrap();
    assert_eq!(detach.result_version(), version);
    assert_eq!(fs::read(&scenario.output).unwrap(), original);
}

#[test]
fn claude_accepts_outside_text_and_restore_preserves_exact_bytes() {
    let mut fixture = Fixture::with_existing("claude", Some(b"\xef\xbb\xbf keep  \r\n \n"));
    fixture.write_user();
    let plan = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &plan, "write")
        .unwrap();
    let deployed = fs::read(&fixture.output).unwrap();
    let manual = fixture
        .engine
        .capture_file(&fixture.store, &fixture.project_id, "compiled")
        .unwrap();
    let suffix = "编辑器新增\r\n  tail  \n".as_bytes();
    fs::write(&fixture.output, [deployed.as_slice(), suffix].concat()).unwrap();
    let (version, review) = fixture
        .engine
        .inspect_conflict(&fixture.store, &fixture.project_id)
        .unwrap();
    assert!(review.outside_changed && !review.ambiguous);
    let accepted = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Absorb { reviewed: &version },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &accepted, "accepted")
        .unwrap();
    let detach = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Detach { reviewed: &version },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &detach, "detached")
        .unwrap();
    let raw = fs::read(&fixture.output).unwrap();
    assert_eq!(raw, [&b"\xef\xbb\xbf keep  \r\n \n"[..], suffix].concat());
    let detached = DiskVersion::from_bytes(Some(&raw));
    let restored = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Restore {
                snapshot: &manual,
                reviewed: &detached,
            },
        )
        .unwrap();
    let receipt = fixture
        .engine
        .commit(&mut fixture.store, &restored, "restored")
        .unwrap();
    assert_eq!(fs::read(&fixture.output).unwrap(), deployed);
    assert_eq!(
        fixture
            .engine
            .snapshots()
            .read_file(&fixture.project_id, &receipt.snapshot_id)
            .unwrap()
            .bytes,
        Some(raw)
    );
}

#[test]
fn stale_revision_or_snapshot_failure_leaves_target_untouched() {
    let mut fixture = Fixture::new("claude");
    fixture.write_user();
    let old = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture.edit(|state| {
        state.ui_prefs.dark = true;
    });
    assert!(matches!(
        fixture.engine.commit(&mut fixture.store, &old, "old"),
        Err(FileError::Store(StoreError::Stale))
    ));
    let snapshots = fixture.data.join("snapshots/files");
    fs::create_dir_all(&snapshots).unwrap();
    fs::write(
        snapshots.join(&fixture.project_id),
        "cannot create target snapshots",
    )
    .unwrap();
    let plan = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    assert!(
        fixture
            .engine
            .commit(&mut fixture.store, &plan, "cannot-snapshot")
            .is_err()
    );
    assert!(!fixture.output.exists());
}

#[test]
fn managed_diff_reports_mixed_line_endings_and_insertion_positions() {
    let old = format!("initial\r\n{START_MARKER}\r\nfirst\r\n\r\n第二条\r\n{END_MARKER}\r\n");
    let new = old.replace("第二条", "新增\r\n\r\n第二条");
    let sections = [
        ManagedSection {
            uid: "first".into(),
            text: "first".into(),
        },
        ManagedSection {
            uid: "second".into(),
            text: "第二条".into(),
        },
    ];
    let review = conflict::review(old.as_bytes(), new.as_bytes(), &sections).unwrap();
    assert!(!review.ambiguous);
    assert_eq!(
        review.managed_changes[0].next_uid.as_deref(),
        Some("second")
    );
    assert_eq!(review.managed_changes[0].new_lines[0], "新增\r\n");
    let deleted = old.replace("第二条\r\n", "");
    let review = conflict::review(old.as_bytes(), deleted.as_bytes(), &sections).unwrap();
    assert!(review.ambiguous);
    assert_eq!(review.managed_changes[0].affected, ["second"]);

    let marked = old.replace("第二条", "<!-- atelier:piece second -->\r\n第二条");
    let moved = marked.replace(
        "<!-- atelier:piece second -->\r\n第二条",
        "第二条\r\n<!-- atelier:piece second -->",
    );
    let review = conflict::review(marked.as_bytes(), moved.as_bytes(), &sections).unwrap();
    assert!(review.ambiguous);
    assert!(review.managed_changes.is_empty());
}

struct Fixture {
    _temp: tempfile::TempDir,
    store: WorkspaceStore,
    engine: FileEngine,
    project: PathBuf,
    data: PathBuf,
    team: PathBuf,
    output: PathBuf,
    user_id: String,
    project_id: String,
}

#[cfg(windows)]
#[test]
fn windows_read_only_and_sharing_violation_preserve_rules_and_recover() {
    use std::os::windows::fs::OpenOptionsExt;

    let original = b"# Existing personal rules\r\n";
    let mut f = Fixture::with_existing("claude", Some(original));
    f.write_user();

    let initial_permissions = fs::metadata(&f.output).unwrap().permissions();
    let mut permissions = initial_permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&f.output, permissions).unwrap();
    let plan = f
        .engine
        .plan(&f.store, &f.project_id, Request::Compile)
        .unwrap();
    let refused = f.engine.commit(&mut f.store, &plan, "readonly");
    assert!(matches!(refused, Err(FileError::Io(_))));
    assert_eq!(fs::read(&f.output).unwrap(), original);
    fs::set_permissions(&f.output, initial_permissions).unwrap();
    assert!(f.engine.recover(&mut f.store).unwrap().is_empty());

    let locked = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&f.output)
        .unwrap();
    let plan = f
        .engine
        .plan(&f.store, &f.project_id, Request::Compile)
        .unwrap();
    let refused = f.engine.commit(&mut f.store, &plan, "sharing");
    assert!(matches!(refused, Err(FileError::Io(ref error)) if error.raw_os_error() == Some(32)));
    assert_eq!(fs::read(&f.output).unwrap(), original);
    drop(locked);

    f.store = WorkspaceStore::open(&f.data, Default::default()).unwrap();
    assert!(f.engine.recover(&mut f.store).unwrap().is_empty());
    assert!(matches!(
        f.engine.commit(&mut f.store, &plan, "sharing"),
        Err(FileError::UnresolvedJournal)
    ));
    let retry = f
        .engine
        .plan(&f.store, &f.project_id, Request::Compile)
        .unwrap();
    assert!(
        f.engine
            .commit(&mut f.store, &retry, "retry")
            .unwrap()
            .changed
    );
    assert!(fs::read(&f.output).unwrap().starts_with(original));
}

#[cfg(windows)]
#[test]
fn windows_acl_denied_write_leaves_unmanaged_bytes_untouched() {
    let original = b"# Existing personal rules\r\n";
    let mut f = Fixture::with_existing("claude", Some(original));
    f.write_user();
    let acct = Command::new("whoami")
        .args(["/user", "/nh", "/fo", "csv"])
        .output()
        .unwrap();
    assert!(acct.status.success());
    let csv = String::from_utf8_lossy(&acct.stdout);
    let sid = csv.trim().rsplit(',').next().unwrap().trim_matches('"');
    assert!(sid.starts_with("S-1-"));
    let trustee = format!("*{sid}");
    // Deny delete and generic write only on this existing scratch rules file.
    let deny = format!("{trustee}:(D,W)");
    let acl = |options: &[&str]| {
        Command::new("icacls")
            .arg(&f.output)
            .args(options)
            .output()
            .unwrap()
            .status
            .success()
    };
    let plan = f
        .engine
        .plan(&f.store, &f.project_id, Request::Compile)
        .unwrap();
    assert!(acl(&["/deny", &deny]));
    let result = f.engine.commit(&mut f.store, &plan, "acl-deny");
    assert!(acl(&["/remove:d", &trustee]));
    assert!(
        matches!(result, Err(FileError::Io(ref error) | FileError::Store(StoreError::Io(ref error))) if error.kind() == std::io::ErrorKind::PermissionDenied)
    );
    assert_eq!(fs::read(&f.output).unwrap(), original);
    assert!(f.engine.recover(&mut f.store).unwrap().is_empty());
}

impl Fixture {
    fn new(agent: &str) -> Self {
        Self::with_existing(agent, None)
    }

    fn with_existing(agent: &str, existing: Option<&[u8]>) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let user = temp.path().join("user");
        let project = temp.path().join("project");
        fs::create_dir(&data).unwrap();
        fs::create_dir(&user).unwrap();
        init(&project);
        let mut workspace = initial_workspace(None, Some(&user), Some(&user));
        let preset = workspace.agent_configs[agent].clone();
        let team_name = preset.base_file.unwrap();
        let output_name = preset.project_file.unwrap();
        let user_name = preset.user_file.unwrap().file_name().unwrap().to_owned();
        let team = project.join(&team_name);
        let output = project.join(&output_name);
        fs::write(&team, b"# native team\r\n").unwrap();
        git(&project, &["add", team_name.to_str().unwrap()]);
        git(&project, &["commit", "-qm", "team baseline"]);
        if let Some(existing) = existing {
            fs::write(&output, existing).unwrap();
        }
        for (id, body) in [("shared", "global content"), ("local", "project content")] {
            workspace.pieces.insert(
                id.into(),
                Piece {
                    id: id.into(),
                    title: id.into(),
                    layer: PieceLayer::Global,
                    body: body.into(),
                },
            );
        }
        workspace.global_items = vec![item("global", "shared")];
        workspace.projects.insert(
            "test".into(),
            ProjectConfig {
                id: "test".into(),
                name: "fixture".into(),
                dir: project.clone(),
                enabled_agents: [agent.to_owned()].into(),
                active_agent_id: agent.into(),
                eol: Eol::Lf,
                frontmatter_by_agent: BTreeMap::new(),
                paused: false,
                items: vec![
                    item("project-shared", "shared"),
                    item("project-local", "local"),
                ],
            },
        );
        let mut store = WorkspaceStore::open(&data, workspace).unwrap();
        let project_root = ApprovedRoot::approve(&project).unwrap();
        let user_root = ApprovedRoot::approve(&user).unwrap();
        let (user_id, project_id) = store
            .update_registrations(|_, reg| {
                reg.protect_team_file(project_root.authorize(&team_name)?)?;
                Ok((
                    reg.register(&format!("agent:{agent}"), &user_root, Path::new(&user_name))?,
                    reg.register(&format!("proj:test:{agent}"), &project_root, &output_name)?,
                ))
            })
            .unwrap();
        let engine =
            FileEngine::isolated(&data, ApprovedRoot::approve(temp.path()).unwrap()).unwrap();
        Self {
            _temp: temp,
            store,
            engine,
            project,
            data,
            team,
            output,
            user_id,
            project_id,
        }
    }

    fn write_user(&mut self) {
        let plan = self
            .engine
            .plan(&self.store, &self.user_id, Request::Compile)
            .unwrap();
        self.engine
            .commit(&mut self.store, &plan, "user-initial")
            .unwrap();
    }

    fn edit(&mut self, edit: impl FnOnce(&mut atelier_prompt_manager::model::Workspace)) {
        let mut workspace = self.store.view().unwrap().clone();
        edit(&mut workspace);
        self.store.save(workspace.revision, workspace).unwrap();
    }
}

fn item(uid: &str, id: &str) -> BoardItem {
    BoardItem {
        uid: uid.into(),
        enabled: true,
        piece_id: Some(id.into()),
        priv_piece: None,
    }
}

#[test]
fn probe_ticket_is_session_bound_expiring_and_single_use() {
    use atelier_prompt_manager::project_probe::ProbeGrants;
    use std::time::Duration;
    let temp = tempfile::tempdir().unwrap();
    init(temp.path());
    fs::write(temp.path().join("AGENTS.md"), "presence only").unwrap();
    fs::create_dir_all(temp.path().join(".cursor/rules")).unwrap();
    let mut grants = ProbeGrants::default();
    assert!(
        grants
            .issue_for_selection("a", None, Duration::from_secs(1))
            .unwrap()
            .is_none()
    );
    let expired = grants
        .issue_for_selection("a", Some(temp.path()), Duration::ZERO)
        .unwrap()
        .unwrap();
    assert!(grants.probe("a", &expired).is_err());
    let token = grants
        .issue_for_selection("a", Some(temp.path()), Duration::from_secs(10))
        .unwrap()
        .unwrap();
    assert!(grants.probe("b", &token).is_err());
    assert!(grants.for_registration("a", &token).is_err());
    let result = grants.probe("a", &token).unwrap();
    assert!(result.git_marker_present);
    assert_eq!(result.candidates, ["codex", "cursor"]);
    assert!(grants.probe("a", &token).is_err());
    assert!(grants.for_registration("b", &token).is_err());
    assert_eq!(
        grants.for_registration("a", &token).unwrap(),
        ApprovedRoot::approve(temp.path()).unwrap()
    );
    assert!(grants.for_registration("a", &token).is_err());

    let child = temp.path().join("separately-selected");
    fs::create_dir(&child).unwrap();
    let changed = grants
        .issue_for_selection("a", Some(&child), Duration::from_secs(10))
        .unwrap()
        .unwrap();
    grants.probe("a", &changed).unwrap();
    fs::rename(&child, temp.path().join("original-directory")).unwrap();
    fs::create_dir(&child).unwrap();
    assert!(grants.for_registration("a", &changed).is_err());
}

#[test]
fn filesystem_watch_reports_external_and_base_versions_but_not_local_commits() {
    use atelier_prompt_manager::file_watch::{EventKind, FileEvent, FileMonitor};
    use std::time::{Duration, Instant};
    let temp = tempfile::tempdir().unwrap();
    let mut monitor = FileMonitor::new().unwrap();
    let goal = temp.path().join("local.md");
    let baseline = temp.path().join("team.md");
    fs::write(&baseline, "old team").unwrap();
    monitor
        .watch(
            "agent".into(),
            target(temp.path(), "local.md"),
            EventKind::ExternalChange,
            DiskVersion::Missing,
        )
        .unwrap();
    monitor
        .watch(
            "base".into(),
            target(temp.path(), "team.md"),
            EventKind::BaseUpdated,
            DiskVersion::from_bytes(Some(b"old team")),
        )
        .unwrap();
    fs::write(&goal, "outside").unwrap();
    fs::write(&baseline, "new team").unwrap();
    let mut events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while events.len() < 2 && Instant::now() < deadline {
        events.extend(monitor.wait(Duration::from_millis(200)).unwrap());
    }
    assert!(events.contains(&FileEvent {
        target_id: "agent".into(),
        kind: EventKind::ExternalChange,
        version: DiskVersion::from_bytes(Some(b"outside"))
    }));
    assert!(events.contains(&FileEvent {
        target_id: "base".into(),
        kind: EventKind::BaseUpdated,
        version: DiskVersion::from_bytes(Some(b"new team"))
    }));
    fs::write(&goal, "local update").unwrap();
    monitor.note_committed("agent", DiskVersion::from_bytes(Some(b"local update")));
    assert!(monitor.wait(Duration::from_millis(500)).unwrap().is_empty());
}

#[test]
fn event_replay_supplies_missed_changes_and_resyncs_across_gaps() {
    use atelier_prompt_manager::file_watch::{Change, EventKind, EventLog, FileEvent, Replay};
    use std::num::NonZeroUsize;

    let capacity = NonZeroUsize::new(2).unwrap();
    let mut log = EventLog::new(capacity).unwrap();
    let initial = log.cursor().to_owned();
    let version = DiskVersion::from_bytes(Some(b"external"));
    let change = FileEvent {
        target_id: "project".into(),
        kind: EventKind::ExternalChange,
        version: version.clone(),
    }
    .into();
    log.publish(7, change);
    let first = log.cursor().to_owned();
    log.publish(8, Change::WorkspaceChanged);
    let Replay::Events(replayed) = log.replay_after(&initial) else {
        panic!("both events should be retained");
    };
    assert_eq!(replayed.len(), 2);
    assert_eq!(
        serde_json::to_value(replayed[0]).unwrap(),
        serde_json::json!({
            "kind": "external_change",
            "eventId": first,
            "revision": 7,
            "targetId": "project",
            "observedVersion": version,
        })
    );
    log.publish(
        8,
        Change::BaseUpdated {
            target_id: "team".into(),
            observed_version: version,
        },
    );
    assert_eq!(log.replay_after(&initial), Replay::ResyncRequired);
    let Replay::Events(replayed) = log.replay_after(&first) else {
        panic!("the last evicted cursor can still catch up");
    };
    assert_eq!(replayed.len(), 2);
    assert_eq!(replayed[0].change, Change::WorkspaceChanged);
    assert_eq!(log.replay_after(log.cursor()), Replay::Events(vec![]));
    assert_eq!(
        EventLog::new(capacity).unwrap().replay_after(&first),
        Replay::ResyncRequired
    );
}

#[test]
fn unmodified_exclude_without_final_newline_roundtrips() {
    let temp = tempfile::tempdir().unwrap();
    init(temp.path());
    let path = temp.path().join(".git/info/exclude");
    let original = b"# a user comment without newline";
    fs::write(&path, original).unwrap();
    let rule = target(temp.path(), "local.md");
    let guard = GitExclude::discover(rule.root(), &rule).unwrap().unwrap();
    guard.protect(ID1).unwrap();
    guard.release(ID1).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn interrupted_commit_reconciles_after_reopen_and_keeps_receipt_idempotent() {
    let mut scenario = Fixture::new("claude");
    scenario.write_user();
    let plan = scenario
        .engine
        .plan(&scenario.store, &scenario.project_id, Request::Compile)
        .unwrap();
    let workspace_file = scenario.data.join("workspace.json");
    let initial_workspace = fs::read(&workspace_file).unwrap();
    let receipt = scenario
        .engine
        .commit(&mut scenario.store, &plan, "interrupted")
        .unwrap();
    let journal_path = scenario.data.join("file-journal/interrupted.json");
    let mut journal: serde_json::Value =
        serde_json::from_slice(&fs::read(&journal_path).unwrap()).unwrap();
    journal["state"] = "Prepared".into();
    fs::write(&journal_path, serde_json::to_vec(&journal).unwrap()).unwrap();
    fs::write(&workspace_file, initial_workspace).unwrap();
    scenario.store = WorkspaceStore::open(&scenario.data, Default::default()).unwrap();

    let recovered = scenario.engine.recover(&mut scenario.store).unwrap();
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].recovered);
    assert_eq!(recovered[0].version, receipt.version);
    let reapplied = scenario
        .engine
        .commit(&mut scenario.store, &plan, "interrupted")
        .unwrap();
    assert_eq!(reapplied.snapshot_id, receipt.snapshot_id);
    assert!(
        scenario
            .engine
            .recover(&mut scenario.store)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn interrupted_commit_with_third_version_preserves_disk_and_blocks_target() {
    let mut scenario = Fixture::new("claude");
    scenario.write_user();
    let plan = scenario
        .engine
        .plan(&scenario.store, &scenario.project_id, Request::Compile)
        .unwrap();
    let receipt = scenario
        .engine
        .commit(&mut scenario.store, &plan, "interrupted")
        .unwrap();
    let path = scenario.data.join("file-journal/interrupted.json");
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    journal["state"] = "Prepared".into();
    fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
    let external = b"# Later editor version\r\n";
    fs::write(&scenario.output, external).unwrap();
    scenario.store = WorkspaceStore::open(&scenario.data, Default::default()).unwrap();

    assert!(matches!(
        scenario.engine.recover(&mut scenario.store),
        Err(FileError::UnresolvedJournal)
    ));
    assert!(matches!(
        scenario
            .engine
            .plan(&scenario.store, &scenario.project_id, Request::Compile),
        Err(FileError::UnresolvedJournal)
    ));
    assert_eq!(fs::read(&scenario.output).unwrap(), external);
    assert_eq!(
        scenario
            .store
            .registry()
            .unwrap()
            .get(&scenario.project_id)
            .unwrap()
            .confirmed,
        Some(receipt.version)
    );
}

#[test]
fn marker_repair_requires_confirmed_bytes_and_preserves_a_rescue_copy() {
    let mut scenario = Fixture::new("claude");
    scenario.write_user();
    let plan = scenario
        .engine
        .plan(&scenario.store, &scenario.project_id, Request::Compile)
        .unwrap();
    scenario
        .engine
        .commit(&mut scenario.store, &plan, "original-rules")
        .unwrap();
    let clean = fs::read_to_string(&scenario.output).unwrap();
    let correct = clean.replace(
        "project content\n",
        &format!("{START_MARKER} \t\nproject content\n{END_MARKER}\n"),
    );
    let broken = correct.replace(END_MARKER, "");
    let broken = broken.trim_end_matches('\n').to_owned() + "\n";
    fs::write(&scenario.output, &broken).unwrap();
    let reviewed = DiskVersion::from_bytes(Some(broken.as_bytes()));
    let repair = scenario
        .engine
        .plan(
            &scenario.store,
            &scenario.project_id,
            Request::Repair {
                reviewed: &reviewed,
                corrected: correct.as_bytes(),
            },
        )
        .unwrap();
    assert!(!repair.changes().is_empty());
    let receipt = scenario
        .engine
        .commit(&mut scenario.store, &repair, "repair-marker")
        .unwrap();
    assert_eq!(fs::read(&scenario.output).unwrap(), clean.as_bytes());
    let backup = scenario
        .engine
        .snapshots()
        .read_file(&scenario.project_id, &receipt.snapshot_id)
        .unwrap();
    assert_eq!(backup.bytes.as_deref(), Some(broken.as_bytes()));
}

#[test]
fn external_addition_and_reviewed_replacement_preserve_local_scope() {
    use atelier_prompt_manager::file_tx::ReviewedEdit;
    let mut fixture = Fixture::new("claude");
    fixture.write_user();
    let mut draft = fixture.store.view().unwrap().clone();
    draft.projects.get_mut("test").unwrap().items.insert(
        0,
        BoardItem {
            uid: "earlier-local".into(),
            enabled: true,
            piece_id: None,
            priv_piece: Some(Piece {
                id: "earlier-local".into(),
                title: "Earlier rule".into(),
                layer: PieceLayer::Project,
                body: "earlier managed content".into(),
            }),
        },
    );
    fixture.store.save(draft.revision, draft).unwrap();
    let boot = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &boot, "initial")
        .unwrap();
    let old = fs::read_to_string(&fixture.output).unwrap();
    let changed = old.replace("project content", "outside addition\n\nproject content");
    fs::write(&fixture.output, &changed).unwrap();
    let (version, _) = fixture
        .engine
        .inspect_conflict(&fixture.store, &fixture.project_id)
        .unwrap();
    let absorb = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Absorb { reviewed: &version },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &absorb, "absorb-unique")
        .unwrap();
    assert!(
        fixture.store.view().unwrap().projects["test"]
            .items
            .iter()
            .any(|item| {
                item.priv_piece
                    .as_ref()
                    .is_some_and(|piece| piece.body == "outside addition")
            })
    );
    let changed = changed.replace("project content", "replace local body");
    fs::write(&fixture.output, &changed).unwrap();
    let (version, report) = fixture
        .engine
        .inspect_conflict(&fixture.store, &fixture.project_id)
        .unwrap();
    assert_eq!(report.managed_changes[0].affected, ["project-local"]);
    assert!(matches!(
        fixture.engine.plan(
            &fixture.store,
            &fixture.project_id,
            Request::Absorb { reviewed: &version }
        ),
        Err(FileError::ConflictAmbiguous)
    ));
    let changes = [ReviewedEdit {
        uid: "project-local".into(),
        body: Some("replace local body".into()),
    }];
    let confirm = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Reconcile {
                reviewed: &version,
                edits: &changes,
            },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &confirm, "reconcile-local")
        .unwrap();
    assert_eq!(
        fixture.store.view().unwrap().pieces["local"].body,
        "project content"
    );
    let changed = fs::read_to_string(&fixture.output)
        .unwrap()
        .replace("replace local body\n", "");
    fs::write(&fixture.output, &changed).unwrap();
    let (version, report) = fixture
        .engine
        .inspect_conflict(&fixture.store, &fixture.project_id)
        .unwrap();
    assert_eq!(report.managed_changes[0].kind, ManagedChangeKind::Delete);
    let edits = [ReviewedEdit {
        uid: "project-local".into(),
        body: None,
    }];
    let delete = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Reconcile {
                reviewed: &version,
                edits: &edits,
            },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &delete, "reconcile-deletion")
        .unwrap();
    let project = &fixture.store.view().unwrap().projects["test"];
    assert!(
        !project
            .items
            .iter()
            .find(|item| item.uid == "project-local")
            .unwrap()
            .enabled
    );
    assert!(
        fs::read_to_string(&fixture.output)
            .unwrap()
            .contains("outside addition")
    );
}

#[test]
fn codex_detach_keeps_unmanaged_additions_even_after_absorption() {
    let mut fixture = Fixture::new("codex");
    fixture.write_user();
    let first = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &first, "new")
        .unwrap();
    let original = fs::read(&fixture.output).unwrap();
    fs::write(
        &fixture.output,
        [original.as_slice(), b"outside addition\r\n"].concat(),
    )
    .unwrap();
    let (reviewed, _) = fixture
        .engine
        .inspect_conflict(&fixture.store, &fixture.project_id)
        .unwrap();
    let adopt = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Absorb {
                reviewed: &reviewed,
            },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &adopt, "adopt-external")
        .unwrap();
    assert!(matches!(
        fixture
            .engine
            .plan(&fixture.store, &fixture.project_id, Request::Compile),
        Err(FileError::Compile(
            atelier_prompt_manager::compiler::CompileError::OverrideProtected
        ))
    ));
    let detach = fixture
        .engine
        .plan(
            &fixture.store,
            &fixture.project_id,
            Request::Detach {
                reviewed: &reviewed,
            },
        )
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &detach, "keep-external")
        .unwrap();
    assert_eq!(
        fs::read(&fixture.output).unwrap(),
        b"# native team\r\noutside addition\r\n"
    );
}

#[test]
fn moving_a_piece_between_files_preserves_dependency_order() {
    let mut fixture = Fixture::new("claude");
    fixture.edit(|state| state.global_items.clear());
    let project = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &project, "local-first")
        .unwrap();
    assert!(
        fs::read_to_string(&fixture.output)
            .unwrap()
            .contains("global content")
    );
    fixture.edit(|state| state.global_items.push(item("back-to-global", "shared")));
    assert!(matches!(
        fixture
            .engine
            .plan(&fixture.store, &fixture.user_id, Request::Compile),
        Err(FileError::DependencyPending)
    ));
    let remove = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &remove, "remove-project-copy")
        .unwrap();
    fixture.write_user();
    assert!(
        !fs::read_to_string(&fixture.output)
            .unwrap()
            .contains("global content")
    );

    fixture.edit(|state| state.global_items.clear());
    assert!(matches!(
        fixture
            .engine
            .plan(&fixture.store, &fixture.project_id, Request::Compile),
        Err(FileError::DependencyPending)
    ));
    let upper = fixture
        .engine
        .plan(&fixture.store, &fixture.user_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &upper, "remove-user-copy")
        .unwrap();
    let lower = fixture
        .engine
        .plan(&fixture.store, &fixture.project_id, Request::Compile)
        .unwrap();
    fixture
        .engine
        .commit(&mut fixture.store, &lower, "restore-project-copy")
        .unwrap();
    assert!(
        fs::read_to_string(&fixture.output)
            .unwrap()
            .contains("global content")
    );
}
