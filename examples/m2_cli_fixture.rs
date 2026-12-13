//! Exercise the same production transaction functions used for isolated acceptance.
use atelier_prompt_manager::{
    compiler::{END_MARKER, START_MARKER},
    file_tx::{FileEngine, FileError, Request},
    fs_guard::ApprovedRoot,
    model::{
        BoardItem, DiskVersion, Eol, Piece, PieceLayer, ProjectConfig, Workspace, WorkspaceStore,
    },
    presets::initial_workspace,
    security::InstanceLock,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const USER_ORIGINAL: &[u8] = b"\xef\xbb\xbf# Handwritten user rule\r\n  keep trailing spaces  ";
const LOCAL_ORIGINAL: &[u8] = b"\xef\xbb\xbf# Existing local rule\r\n  keep  \n";
const OUTSIDE_ADDITION: &[u8] = b"editor added outside the block\r\n  keep  \n";

#[derive(Deserialize)]
struct Fixture {
    agent: String,
    shared: String,
    global: String,
    personal: String,
    project: String,
    tail: Option<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let action = arguments.next().ok_or("operation required")?;
    let root = PathBuf::from(
        arguments
            .next()
            .ok_or("isolated fixture directory required")?,
    );
    let fixture: Fixture = serde_json::from_reader(io::stdin().lock())?;
    if !matches!(fixture.agent.as_str(), "codex" | "claude") {
        return Err("unsupported adapter".into());
    }
    let (user_file, project_file, team_file) = match fixture.agent.as_str() {
        "codex" => ("AGENTS.md", "AGENTS.override.md", "AGENTS.md"),
        _ => ("CLAUDE.md", "CLAUDE.local.md", "CLAUDE.md"),
    };
    let home = root.join(format!("{}-config", fixture.agent));
    let project = root.join(format!("{}-project", fixture.agent));
    let data = root.join("atelier-data");
    fs::create_dir_all(&data)?;
    let _lock = InstanceLock::acquire(&data)?;
    let engine = FileEngine::isolated(&data, ApprovedRoot::approve(&root)?)?;
    let user_path = home.join(user_file);
    let output = project.join(project_file);
    let team_path = project.join(team_file);

    let result = match action.to_str() {
        Some("apply") => {
            fs::write(&user_path, USER_ORIGINAL)?;
            if fixture.agent == "claude" {
                fs::write(&output, LOCAL_ORIGINAL)?;
            }
            let mut store = WorkspaceStore::open(&data, initial(&fixture, &home, &project))?;
            let home = ApprovedRoot::approve(&home)?;
            let project_root = ApprovedRoot::approve(&project)?;
            let (user, private) = store.update_registrations(|_, registry| {
                registry.protect_team_file(project_root.authorize(Path::new(team_file))?)?;
                Ok((
                    registry.register(
                        &format!("agent:{}", fixture.agent),
                        &home,
                        Path::new(user_file),
                    )?,
                    registry.register(
                        &format!("proj:fixture:{}", fixture.agent),
                        &project_root,
                        Path::new(project_file),
                    )?,
                ))
            })?;
            let user_plan = engine.plan(&store, &user, Request::Compile)?;
            let user_write = engine.commit(&mut store, &user_plan, "apply-user")?;
            let private_plan = engine.plan(&store, &private, Request::Compile)?;
            let private_write = engine.commit(&mut store, &private_plan, "apply-project")?;
            let ignored = Command::new("git")
                .current_dir(&project)
                .args(["check-ignore", "-q", "--", project_file])
                .status()?
                .success();
            if !ignored {
                return Err("private file is not ignored".into());
            }
            json!({"userWrite": user_write, "projectWrite": private_write, "gitIgnored": ignored})
        }
        Some("finish") => {
            let mut store = WorkspaceStore::open(&data, Workspace::default())?;
            let get = |key: &str| -> Result<String, Box<dyn std::error::Error>> {
                Ok(store
                    .registry()?
                    .for_binding(key)
                    .ok_or("missing fixture registration")?
                    .target_id
                    .clone())
            };
            let user = get(&format!("agent:{}", fixture.agent))?;
            let private = get(&format!("proj:fixture:{}", fixture.agent))?;
            let team_before = fs::read(&team_path)?;
            let base = DiskVersion::from_bytes(Some(&team_before));
            let request = if fixture.agent == "codex" {
                Request::MergeTeam(&base)
            } else {
                Request::Compile
            };
            let confirmed_plan = engine.plan(&store, &private, request)?;
            let deployed = fs::read(&output)?;
            let changed = if fixture.agent == "codex" {
                std::str::from_utf8(&deployed)?
                    .replace(&fixture.project, "external edited managed text")
                    .into_bytes()
            } else {
                [deployed.as_slice(), OUTSIDE_ADDITION].concat()
            };
            fs::write(&output, &changed)?;
            let failure = engine
                .commit(&mut store, &confirmed_plan, "reject-external")
                .unwrap_err();
            if !matches!(failure, FileError::ExternalModified { .. })
                || fs::read(&output)? != changed
            {
                return Err("confirmed plan did not reject the external change".into());
            }
            let (observed, review) = engine.inspect_conflict(&store, &private)?;
            let detach_plan = engine.plan(
                &store,
                &private,
                Request::Detach {
                    reviewed: &observed,
                },
            )?;
            let detached = engine.commit(&mut store, &detach_plan, "detach-project")?;
            let rescued = engine
                .snapshots()
                .read_file(&private, &detached.snapshot_id)?;
            let restored_external_bytes = rescued.bytes.as_deref() == Some(changed.as_slice());
            let user_before = DiskVersion::from_bytes(Some(&fs::read(&user_path)?));
            let user_plan = engine.plan(
                &store,
                &user,
                Request::Detach {
                    reviewed: &user_before,
                },
            )?;
            let user_detached = engine.commit(&mut store, &user_plan, "detach-user")?;
            let user_original_preserved = fs::read(&user_path)? == USER_ORIGINAL;
            let project_preserved = if fixture.agent == "codex" {
                !output.exists()
            } else {
                fs::read(&output)? == [LOCAL_ORIGINAL, OUTSIDE_ADDITION].concat()
            };
            let team_untouched = fs::read(&team_path)? == team_before;
            if !restored_external_bytes
                || !user_original_preserved
                || !project_preserved
                || !team_untouched
            {
                return Err("detachment or rescue did not preserve fixture bytes".into());
            }
            let project_remaining = fs::read(&output).ok();
            if project_remaining.as_ref().is_some_and(|bytes| {
                let text = String::from_utf8_lossy(bytes);
                text.contains(START_MARKER) || text.contains(END_MARKER)
            }) {
                return Err("managed markers remain".into());
            }
            json!({"conflictCode": failure.code(), "editorBytesBackedUp": restored_external_bytes,
                "userOriginalPreserved": user_original_preserved, "projectAfterDetachExact": project_preserved,
                "teamUnchanged": team_untouched, "externalDiffRows": review.lines.len(),
                "userDetach": user_detached, "projectDetach": detached})
        }
        _ => return Err("operation must be apply or finish".into()),
    };
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}

fn initial(fixture: &Fixture, home: &Path, project: &Path) -> Workspace {
    let mut workspace = initial_workspace(None, Some(home), Some(home));
    let agent = fixture.agent.as_str();
    for (id, text) in [
        ("shared", &fixture.shared),
        ("global", &fixture.global),
        ("personal", &fixture.personal),
        ("local", &fixture.project),
    ] {
        workspace.pieces.insert(
            id.into(),
            Piece {
                id: id.into(),
                title: id.into(),
                body: text.clone(),
                layer: PieceLayer::Global,
            },
        );
    }
    workspace.global_items = vec![
        reference("global-shared", "shared"),
        reference("global", "global"),
    ];
    workspace.agent_states.get_mut(agent).unwrap().items = vec![
        reference("agent-shared", "shared"),
        reference("agent", "personal"),
    ];
    let mut items = vec![
        reference("project-shared", "shared"),
        reference("project-local", "local"),
    ];
    if let Some(tail) = &fixture.tail {
        workspace.pieces.insert(
            "tail".into(),
            Piece {
                id: "tail".into(),
                title: "tail".into(),
                body: format!("{}\n{tail}", "a".repeat(1200)),
                layer: PieceLayer::Project,
            },
        );
        items.push(reference("project-tail", "tail"));
    }
    workspace.projects.insert(
        "fixture".into(),
        ProjectConfig {
            id: "fixture".into(),
            name: "fixture".into(),
            dir: project.to_owned(),
            enabled_agents: [agent.to_owned()].into(),
            active_agent_id: agent.into(),
            eol: Eol::Lf,
            frontmatter_by_agent: BTreeMap::new(),
            paused: false,
            items,
        },
    );
    workspace
}

fn reference(uid: &str, id: &str) -> BoardItem {
    BoardItem {
        uid: uid.into(),
        enabled: true,
        piece_id: Some(id.into()),
        priv_piece: None,
    }
}
