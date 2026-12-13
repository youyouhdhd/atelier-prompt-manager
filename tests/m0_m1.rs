use atelier_prompt_manager::{
    compiler::{
        CompileError, END_MARKER, FileAction, FileInput, Inclusion, ProjectInputs, START_MARKER,
        Source, compile_project, compile_user, parse_block, preview_marker_repair,
    },
    fs_guard::ApprovedRoot,
    model::{
        Board, BoardItem, DiskVersion, Eol, Piece, PieceLayer, ProjectConfig, ProjectMode,
        StoreError, TargetRegistry, Workspace, WorkspaceStore,
    },
    presets::{CodexUserSource, codex_user_budget, codex_user_source, initial_workspace},
    security::Security,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

fn shared(uid: &str, id: &str) -> BoardItem {
    BoardItem {
        uid: uid.into(),
        enabled: true,
        piece_id: Some(id.into()),
        priv_piece: None,
    }
}

fn piece(id: &str, body: &str) -> Piece {
    Piece {
        id: id.into(),
        layer: PieceLayer::Global,
        title: id.into(),
        body: body.into(),
    }
}

fn workspace(root: &Path) -> Workspace {
    let mut workspace = initial_workspace(Some(root), None, None);
    for (id, body) in [
        ("common", "shared"),
        ("global", "global"),
        ("agent", "agent"),
        ("local", "project"),
    ] {
        workspace.pieces.insert(id.to_owned(), piece(id, body));
    }
    workspace.global_items = vec![shared("g1", "common"), shared("g2", "global")];
    workspace.agent_states.get_mut("codex").unwrap().items =
        vec![shared("a1", "common"), shared("a2", "agent")];
    workspace.projects.insert(
        "demo".into(),
        ProjectConfig {
            id: "demo".into(),
            name: "Demo".into(),
            dir: root.to_owned(),
            enabled_agents: ["codex", "claude"].map(str::to_owned).into(),
            active_agent_id: "codex".into(),
            eol: Eol::Lf,
            frontmatter_by_agent: BTreeMap::new(),
            paused: false,
            items: vec![shared("p1", "common"), shared("p2", "local")],
        },
    );
    workspace
}

fn generated(action: FileAction) -> Vec<u8> {
    let FileAction::Write(bytes) = action else {
        panic!("expected generated file")
    };
    bytes
}

#[test]
fn startup_ticket_can_expire() {
    let (security, launch_ticket) =
        Security::new("127.0.0.1:11000".parse().unwrap(), Duration::ZERO).unwrap();
    assert_eq!(
        security.exchange(&launch_ticket),
        Err(axum::http::StatusCode::UNAUTHORIZED)
    );
}

#[test]
fn printed_and_automatic_startup_links_each_work_once() {
    let ttl = Duration::from_secs(30);
    let (security, automatic) = Security::new("127.0.0.1:11000".parse().unwrap(), ttl).unwrap();
    let manual = security.issue_startup_ticket(ttl).unwrap();
    assert_ne!(automatic, manual);
    let cookie = security.exchange(&automatic).unwrap();
    assert_eq!(security.exchange(&manual).unwrap(), cookie);
    for ticket in [&automatic, &manual] {
        assert_eq!(
            security.exchange(ticket),
            Err(axum::http::StatusCode::UNAUTHORIZED)
        );
    }
}

#[test]
fn paths_reject_outside_and_changed_parents_and_support_unicode() {
    let temporary = tempfile::tempdir().unwrap();
    let approvable = temporary.path().join("中文目录");
    fs::create_dir(&approvable).unwrap();
    let root = ApprovedRoot::approve(&approvable).unwrap();
    assert!(root.authorize(Path::new("../outside.md")).is_err());
    assert!(
        root.authorize(&temporary.path().join("outside.md"))
            .is_err()
    );
    let pending = root.authorize(Path::new("规则/协议.md")).unwrap();
    assert!(pending.is_missing());
    fs::create_dir(approvable.join("规则")).unwrap();
    assert!(pending.revalidate_for_write().is_err());
    let confirmed_parent = root.authorize(Path::new("规则/协议.md")).unwrap();
    assert!(confirmed_parent.revalidate_for_write().is_ok());
    let original = approvable.join("original.md");
    fs::write(&original, "before").unwrap();
    let tracked_identity = root.authorize(Path::new("original.md")).unwrap();
    fs::rename(&original, approvable.join("displaced.md")).unwrap();
    fs::write(&original, "after").unwrap();
    assert!(tracked_identity.revalidate_for_write().is_err());
}

#[test]
fn physical_file_alias_and_hardlink_are_detected() {
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path();
    fs::write(path.join("Rules.md"), "seed").unwrap();
    let approved = ApprovedRoot::approve(path).unwrap();
    #[cfg(windows)]
    {
        assert!(
            approved
                .authorize(Path::new("rules.md"))
                .unwrap()
                .aliases(&approved.authorize(Path::new("Rules.md")).unwrap())
        );
        let drive = path.to_str().unwrap();
        let lower_drive = drive[..1].to_lowercase() + &drive[1..];
        assert_eq!(
            approved,
            ApprovedRoot::approve(Path::new(&lower_drive)).unwrap()
        );
        for invalid in [
            "rules.md:alternate",
            "Rules.md.",
            "CON.md",
            "AUX",
            "COM¹.md",
        ] {
            assert!(approved.authorize(Path::new(invalid)).is_err(), "{invalid}");
        }
    }
    fs::hard_link(path.join("Rules.md"), path.join("linked.md")).unwrap();
    let target = approved.authorize(Path::new("Rules.md")).unwrap();
    let link = approved.authorize(Path::new("linked.md")).unwrap();
    assert!(target.aliases(&link));
    assert!(target.is_read_only());
    assert!(target.revalidate_for_write().is_err());
    let mut registry = TargetRegistry::default();
    let id = registry
        .register("agent:codex", &approved, Path::new("Rules.md"))
        .unwrap();
    assert!(matches!(
        registry.register("agent:claude", &approved, Path::new("linked.md")),
        Err(StoreError::TargetAlias)
    ));
    registry.attach_reader("agent:claude", &id).unwrap();
    assert_eq!(registry.for_binding("agent:claude").unwrap().target_id, id);
    assert!(matches!(
        registry.write_target(&id, "agent:claude"),
        Err(StoreError::ProtectedPath)
    ));
}

#[cfg(windows)]
#[test]
fn windows_file_symlink_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let outside = path.join("outside.md");
    fs::write(&outside, "untouched").unwrap();
    let project = path.join("project");
    fs::create_dir(&project).unwrap();
    let link = project.join("local.md");
    match std::os::windows::fs::symlink_file(&outside, &link) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(1314) => {
            // Python requests Windows developer-mode symbolic links without elevation.
            let status = std::process::Command::new("python")
                .args(["-c", "import os,sys; os.symlink(sys.argv[1], sys.argv[2])"])
                .arg(&outside)
                .arg(&link)
                .status()
                .unwrap();
            assert!(status.success());
        }
        Err(error) => panic!("could not create isolated symlink: {error}"),
    }
    let root = ApprovedRoot::approve(&project).unwrap();
    assert!(root.authorize(Path::new("local.md")).is_err());
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
}

#[cfg(windows)]
#[test]
fn windows_junction_is_rejected_before_file_is_read() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let outside = temp.path().join("outside");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("rules.md"), "outside").unwrap();
    let root = ApprovedRoot::approve(&project).unwrap();
    let redirect = project.join("junction");
    let status = std::process::Command::new("cmd")
        .arg("/d")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(&redirect)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "could not create the isolated junction"
    );
    assert!(root.authorize(Path::new("junction/rules.md")).is_err());
    fs::remove_dir(redirect).unwrap();
    assert_eq!(
        fs::read_to_string(outside.join("rules.md")).unwrap(),
        "outside"
    );
}

#[cfg(unix)]
#[test]
fn symlink_redirect_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    fs::create_dir(&project).unwrap();
    std::os::unix::fs::symlink(temp.path(), project.join("redirect")).unwrap();
    let root = ApprovedRoot::approve(&project).unwrap();
    assert!(root.authorize(Path::new("redirect/rules.md")).is_err());
}

#[test]
fn registry_protects_team_files_and_persists_confirmation_independently() {
    let temp = tempfile::tempdir().unwrap();
    let paths = temp.path();
    fs::write(paths.join("AGENTS.md"), "team").unwrap();
    let root = ApprovedRoot::approve(paths).unwrap();
    let mut store = WorkspaceStore::open(paths, workspace(paths)).unwrap();
    let id = store
        .update_registrations(|_, registry| {
            registry.protect_team_file(root.authorize(Path::new("AGENTS.md"))?)?;
            assert!(matches!(
                registry.register("agent:codex", &root, Path::new("AGENTS.md")),
                Err(StoreError::TeamFile)
            ));
            registry.register("proj:demo:codex", &root, Path::new("AGENTS.override.md"))
        })
        .unwrap();
    let base = DiskVersion::from_bytes(Some(b"team"));
    store
        .record_confirmation(&id, DiskVersion::Missing, Some(base.clone()))
        .unwrap();
    let revision = store.view().unwrap().revision;
    drop(store);
    let reopened = WorkspaceStore::open(paths, Workspace::default()).unwrap();
    let registered = reopened.registry().unwrap().get(&id).unwrap();
    assert_eq!(registered.confirmed, Some(DiskVersion::Missing));
    assert_eq!(registered.confirmed_base, Some(base));
    assert!(!registered.originally_existed);
    assert_eq!(reopened.view().unwrap().revision, revision);
    assert_ne!(DiskVersion::Missing, DiskVersion::from_bytes(Some(b"")));
}

#[test]
fn draft_store_roundtrips_validates_revisions_and_refuses_authority_changes() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = WorkspaceStore::open(temp.path(), workspace(temp.path())).unwrap();
    let mut draft = store.view().unwrap().clone();
    draft.pieces.get_mut("common").unwrap().body = "a\r\nb".into();
    let result = store.save(0, draft.clone()).unwrap();
    assert_eq!(result, 1);
    assert_eq!(store.view().unwrap().pieces["common"].body, "a\nb");
    assert!(matches!(store.save(0, draft), Err(StoreError::Stale)));
    let mut attack = store.view().unwrap().clone();
    attack.projects.get_mut("demo").unwrap().dir = temp.path().join("unapproved");
    assert!(matches!(
        store.save(1, attack),
        Err(StoreError::ProtectedPath)
    ));
    let mut invalid = store.view().unwrap().clone();
    invalid.global_items.push(shared("repeat", "common"));
    assert!(matches!(
        store.save(1, invalid),
        Err(StoreError::Invalid(_))
    ));
    let reopening = WorkspaceStore::open(temp.path(), Workspace::default()).unwrap();
    assert_eq!(reopening.view().unwrap(), store.view().unwrap());
}

#[test]
fn damaged_configuration_is_read_only_until_explicit_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let broken = b"{unreadable content\xff";
    let path = temp.path().join("workspace.json");
    fs::write(&path, broken).unwrap();
    let mut store = WorkspaceStore::open(temp.path(), Workspace::default()).unwrap();
    assert!(matches!(store.view(), Err(StoreError::RecoveryRequired)));
    assert!(matches!(
        store.save(0, Workspace::default()),
        Err(StoreError::RecoveryRequired)
    ));
    assert_eq!(fs::read(&path).unwrap(), broken);
    store.recover_corrupt(Workspace::default()).unwrap();
    assert_eq!(store.view().unwrap().revision, 1);
    assert!(fs::read_dir(temp.path()).unwrap().flatten().any(|entry| {
        entry
            .file_name()
            .to_string_lossy()
            .starts_with("workspace.json.broken.")
            && fs::read(entry.path()).unwrap() == broken
    }));
}

#[test]
fn promoting_private_preserves_instance_position() {
    let temp = tempfile::tempdir().unwrap();
    let mut data = workspace(temp.path());
    let board = &mut data.projects.get_mut("demo").unwrap().items;
    board.insert(
        1,
        BoardItem {
            uid: "private".into(),
            enabled: false,
            piece_id: None,
            priv_piece: Some(piece("common", "local")),
        },
    );
    let id = data
        .promote_private(Board::Project("demo"), "private")
        .unwrap();
    assert_ne!(id, "common");
    assert_eq!(data.pieces[&id].body, "local");
    assert_eq!(data.projects["demo"].items[1].uid, "private");
    assert!(!data.projects["demo"].items[1].enabled);
    assert_eq!(
        data.projects["demo"].items[1].piece_id.as_deref(),
        Some(id.as_str())
    );
}

#[test]
fn presets_offer_two_first_adapters_and_verified_loading_conflicts() {
    let temp = tempfile::tempdir().unwrap();
    let data = initial_workspace(None, Some(temp.path()), Some(temp.path()));
    assert_eq!(data.agent_configs.len(), 9);
    let active: Vec<&str> = data
        .agent_configs
        .values()
        .filter(|config| config.enabled)
        .map(|config| config.id.as_str())
        .collect();
    assert_eq!(active, ["claude", "codex"]);
    let released: Vec<_> = data
        .agent_configs
        .values()
        .filter(|config| config.capability.writes_released)
        .map(|config| config.id.as_str())
        .collect();
    if cfg!(all(windows, target_arch = "x86_64")) {
        assert_eq!(released, ["claude", "codex"]);
    } else {
        assert!(released.is_empty());
    }
    assert!(
        data.agent_configs
            .values()
            .all(|config| config.verified_cli.is_none())
    );
    assert_eq!(
        data.agent_configs["codex"].user_file,
        Some(temp.path().join("AGENTS.md"))
    );
    assert_eq!(
        data.agent_configs["claude"].user_file,
        Some(temp.path().join("CLAUDE.md"))
    );
    let config_dir = ApprovedRoot::approve(temp.path()).unwrap();
    assert_eq!(codex_user_budget(&config_dir).unwrap(), 32_768);
    fs::write(
        temp.path().join("config.toml"),
        "project_doc_max_bytes = 512\n",
    )
    .unwrap();
    assert_eq!(codex_user_budget(&config_dir).unwrap(), 512);
    let override_file = temp.path().join("AGENTS.override.md");
    fs::write(&override_file, "  \r\n").unwrap();
    assert!(matches!(
        codex_user_source(&config_dir).unwrap(),
        CodexUserSource::ManagedCandidate(_)
    ));
    let mut targets = TargetRegistry::default();
    let codex_target = targets
        .register("agent:codex", &config_dir, Path::new("AGENTS.md"))
        .unwrap();
    fs::write(&override_file, "# existing override\n").unwrap();
    assert!(matches!(
        codex_user_source(&config_dir).unwrap(),
        CodexUserSource::ExistingOverride(_)
    ));
    assert!(matches!(
        targets.write_target(&codex_target, "agent:codex"),
        Err(StoreError::AdapterShadowed)
    ));
    assert!(matches!(
        TargetRegistry::default().register("agent:codex", &config_dir, Path::new("AGENTS.md")),
        Err(StoreError::AdapterShadowed)
    ));
}

#[test]
fn parser_preserves_bom_mixed_endings_and_blocks_malformed_markers() {
    let source =
        format!("\u{feff}  handmade\r\n\n{START_MARKER}\r\nold\n{END_MARKER}\r\n  tail\n\n");
    let temp = tempfile::tempdir().unwrap();
    let mut data = workspace(temp.path());
    data.agent_configs.get_mut("codex").unwrap().eol = Eol::CrLf;
    let preview = compile_user(
        &data,
        "codex",
        FileInput {
            current: Some(source.as_bytes()),
            ..FileInput::default()
        },
    )
    .unwrap();
    let managed = preview.managed_range();
    let output = generated(preview.action);
    assert!(parse_block(&output).unwrap().is_none());
    assert_eq!(
        output,
        "\u{feff}  handmade\r\n\nshared\r\n\r\nglobal\r\n\r\nagent\r\n  tail\n\n".as_bytes()
    );
    assert_eq!(
        compile_user(
            &data,
            "codex",
            FileInput {
                current: Some(&output),
                managed,
                ..Default::default()
            }
        )
        .unwrap()
        .action,
        FileAction::Unchanged
    );
    for invalid in [
        START_MARKER.to_owned(),
        END_MARKER.to_owned(),
        format!("{END_MARKER}\n{START_MARKER}"),
        format!("{START_MARKER}\n{END_MARKER}\n{START_MARKER}\n{END_MARKER}"),
    ] {
        assert_eq!(
            parse_block(invalid.as_bytes()),
            Err(CompileError::MarkerCorrupted)
        );
    }
    assert_eq!(parse_block(b"\xff"), Err(CompileError::InvalidUtf8));
    let broken = format!("Keep\n{START_MARKER}\nretain this\n");
    let fixed = format!("{broken}{END_MARKER}\n");
    assert_eq!(
        generated(
            preview_marker_repair(broken.as_bytes(), fixed.as_bytes())
                .unwrap()
                .action
        ),
        fixed.as_bytes()
    );
    assert_eq!(
        preview_marker_repair(
            broken.as_bytes(),
            fixed.replace("retain", "erase").as_bytes()
        ),
        Err(CompileError::RepairChangesContent)
    );
}

#[test]
fn codex_copies_exact_team_bytes_and_removes_only_its_own_paused_override() {
    let temp = tempfile::tempdir().unwrap();
    let mut data = workspace(temp.path());
    let team = b"\xef\xbb\xbf# Team\r\n  exact trail  ";
    let input = ProjectInputs {
        team_base: Some(team),
        ..Default::default()
    };
    let preview = compile_project(&data, "demo", "codex", input).unwrap();
    let managed = preview.managed_range();
    let output = generated(preview.action);
    assert!(output.starts_with(team));
    let text = std::str::from_utf8(&output).unwrap();
    assert!(text.ends_with("\n\nproject\n"));
    assert!(
        preview
            .segs
            .iter()
            .any(|seg| seg.inclusion == Inclusion::Inherited)
    );
    let version = DiskVersion::from_bytes(Some(&output));
    let current = FileInput {
        current: Some(&output),
        exclusive_version: Some(&version),
        managed,
        ..Default::default()
    };
    assert_eq!(
        compile_project(
            &data,
            "demo",
            "codex",
            ProjectInputs {
                target: current,
                ..input
            }
        )
        .unwrap()
        .action,
        FileAction::Unchanged
    );
    data.projects.get_mut("demo").unwrap().paused = true;
    assert_eq!(
        compile_project(
            &data,
            "demo",
            "codex",
            ProjectInputs {
                target: current,
                ..input
            }
        )
        .unwrap()
        .action,
        FileAction::Delete
    );
    assert_eq!(
        compile_project(
            &data,
            "demo",
            "codex",
            ProjectInputs {
                target: FileInput {
                    current: Some(&output),
                    ..Default::default()
                },
                ..input
            }
        ),
        Err(CompileError::OverrideProtected)
    );
}

#[test]
fn claude_adds_local_rules_and_cross_agent_mute_changes_project_inheritance() {
    let temp = tempfile::tempdir().unwrap();
    let mut data = workspace(temp.path());
    let team = b"# Team!\r\n";
    let input = ProjectInputs {
        team_base: Some(team),
        target: FileInput {
            current: Some(b"  private original\r\n"),
            ..Default::default()
        },
        ..Default::default()
    };
    let claude = compile_project(&data, "demo", "claude", input).unwrap();
    assert_eq!(
        generated(claude.action),
        b"  private original\r\n\nproject\n"
    );
    assert!(
        claude
            .segs
            .iter()
            .any(|seg| seg.source == Source::Team && seg.text.as_bytes() == team)
    );
    data.agent_states
        .get_mut("codex")
        .unwrap()
        .muted_global_piece_ids
        .insert("common".into());
    let codex = compile_user(&data, "codex", FileInput::default()).unwrap();
    assert!(
        String::from_utf8(generated(codex.action))
            .unwrap()
            .contains("shared")
    );
    data.agent_states.get_mut("codex").unwrap().items.remove(0);
    let codex = compile_project(&data, "demo", "codex", ProjectInputs::default()).unwrap();
    assert!(
        String::from_utf8(generated(codex.action))
            .unwrap()
            .contains("shared")
    );
    let claude = compile_project(&data, "demo", "claude", ProjectInputs::default()).unwrap();
    assert!(
        !String::from_utf8(generated(claude.action))
            .unwrap()
            .contains("shared")
    );
}

#[test]
fn rule_directory_header_and_managed_modes_remain_safe() {
    let temp = tempfile::tempdir().unwrap();
    let mut data = workspace(temp.path());
    let project = data.projects.get_mut("demo").unwrap();
    project.enabled_agents.extend([
        "cursor".to_owned(),
        "opencode".to_owned(),
        "gemini_cli".to_owned(),
    ]);
    project.eol = Eol::CrLf;
    let result = compile_project(&data, "demo", "cursor", ProjectInputs::default()).unwrap();
    let header = b"---\r\nalwaysApply: true\r\n---\r\n";
    let bytes = generated(result.action);
    assert!(bytes.starts_with(header));
    assert_eq!(
        result.effective_bytes,
        result.file_bytes - header.len()
            + compile_user(&data, "cursor", FileInput::default())
                .unwrap()
                .file_bytes
    );
    assert!(
        result
            .segs
            .iter()
            .any(|seg| seg.inclusion == Inclusion::ActivationOnly && seg.number.is_some())
    );
    assert_eq!(
        compile_project(
            &data,
            "demo",
            "cursor",
            ProjectInputs {
                target: FileInput {
                    current: Some(&bytes),
                    ..Default::default()
                },
                ..Default::default()
            }
        ),
        Err(CompileError::FrontmatterProtected)
    );

    let managed = data.agent_configs.get_mut("opencode").unwrap();
    assert_eq!(managed.project_mode, ProjectMode::ManagedBlock);
    managed.project_file = Some(PathBuf::from(".local/rules.md"));
    let raw = b"  hand text\n";
    let result = compile_project(
        &data,
        "demo",
        "opencode",
        ProjectInputs {
            target: FileInput {
                current: Some(raw),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert!(generated(result.action).starts_with(raw));
    let existing = b"# Existing Gemini rules\r\n";
    let result = compile_project(
        &data,
        "demo",
        "gemini_cli",
        ProjectInputs {
            target: FileInput {
                current: Some(existing),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap();
    assert!(generated(result.action).starts_with(existing));
}
