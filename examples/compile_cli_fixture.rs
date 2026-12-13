//! Build the installed-CLI acceptance inputs using the production pure compiler.
use atelier_prompt_manager::{
    compiler::{FileAction, FileInput, ProjectInputs, compile_project, compile_user},
    model::{BoardItem, Eol, Piece, PieceLayer, ProjectConfig},
    presets::initial_workspace,
};
use serde::Deserialize;
use std::{collections::BTreeMap, io};

#[derive(Deserialize)]
struct Fixture {
    agent: String,
    shared: String,
    global: String,
    personal: String,
    project: String,
    team: String,
    tail: Option<String>,
}

fn reference(uid: &str, piece: &str) -> BoardItem {
    BoardItem {
        uid: uid.into(),
        enabled: true,
        piece_id: Some(piece.into()),
        priv_piece: None,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let fixture: Fixture = serde_json::from_reader(io::stdin().lock())?;
    let mut workspace = initial_workspace(None, None, None);
    let agent = fixture.agent.as_str();
    if !matches!(agent, "codex" | "claude") {
        return Err("unsupported test fixture".into());
    }
    for (id, body, layer) in [
        ("shared", fixture.shared, PieceLayer::Global),
        ("global", fixture.global, PieceLayer::Global),
        ("personal", fixture.personal, PieceLayer::Agent),
        ("local", fixture.project, PieceLayer::Project),
    ] {
        workspace.pieces.insert(
            id.into(),
            Piece {
                id: id.into(),
                title: id.into(),
                layer,
                body,
            },
        );
    }
    workspace.global_items = vec![reference("g-shared", "shared"), reference("g", "global")];
    workspace.agent_states.get_mut(agent).unwrap().items =
        vec![reference("a-shared", "shared"), reference("a", "personal")];
    let mut slots = vec![reference("p-shared", "shared"), reference("p", "local")];
    if let Some(tail) = fixture.tail {
        workspace.pieces.insert(
            "tail".into(),
            Piece {
                id: "tail".into(),
                title: "tail".into(),
                layer: PieceLayer::Project,
                body: format!("{}\n{tail}", "a".repeat(1200)),
            },
        );
        slots.push(reference("p-tail", "tail"));
    }
    workspace.projects.insert(
        "fixture".into(),
        ProjectConfig {
            id: "fixture".into(),
            name: "fixture".into(),
            dir: std::env::current_dir()?,
            enabled_agents: [agent.to_owned()].into(),
            active_agent_id: agent.into(),
            eol: Eol::Lf,
            frontmatter_by_agent: BTreeMap::new(),
            paused: false,
            items: slots,
        },
    );
    workspace.validate().map_err(io::Error::other)?;
    let user = compile_user(&workspace, agent, FileInput::default())?;
    let project = compile_project(
        &workspace,
        "fixture",
        agent,
        ProjectInputs {
            team_base: Some(fixture.team.as_bytes()),
            ..Default::default()
        },
    )?;
    let (FileAction::Write(user), FileAction::Write(project)) = (user.action, project.action)
    else {
        return Err("expected two generated rule files".into());
    };
    serde_json::to_writer(
        io::stdout().lock(),
        &serde_json::json!({
            "user": String::from_utf8(user)?,
            "project": String::from_utf8(project)?,
        }),
    )?;
    Ok(())
}
