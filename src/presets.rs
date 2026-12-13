//! Candidate presets and observed loading capabilities for the first Windows CLI adapters.

use crate::{
    fs_guard::ApprovedRoot,
    model::{
        AgentConfig, AgentState, Capability, Eol, ProjectMode, StoreError, Workspace, fresh_id,
    },
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

// Historical Windows CLI loading evidence, independent of file write permissions.
const RELEASED_ADAPTERS: &[(&str, &str)] = &[("codex", "0.174.0"), ("claude", "2.1.328")];

pub(crate) fn published_version(agent: &str) -> Option<&'static str> {
    RELEASED_ADAPTERS.iter().find_map(|(id, version)| {
        (cfg!(all(windows, target_arch = "x86_64")) && *id == agent).then_some(*version)
    })
}

pub fn initial_workspace(
    home: Option<&Path>,
    codex_home: Option<&Path>,
    claude_home: Option<&Path>,
) -> Workspace {
    let mut workspace = Workspace::default();
    let codex_directory = codex_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|dir| dir.join(".codex")));
    let claude_directory = claude_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|dir| dir.join(".claude")));
    use ProjectMode::*;
    let candidates = [
        (
            "codex",
            "Codex CLI",
            None,
            Some("AGENTS.override.md"),
            Some("AGENTS.md"),
            ReplaceOverride,
        ),
        (
            "claude",
            "Claude Code CLI",
            None,
            Some("CLAUDE.local.md"),
            Some("CLAUDE.md"),
            AdditiveLocal,
        ),
        (
            "dsh",
            "DeepSeek Harness",
            Some(".dsh/AGENTS.md"),
            Some("AGENTS.local.md"),
            Some("AGENTS.md"),
            AdditiveLocal,
        ),
        (
            "antigravity",
            "Antigravity",
            Some(".gemini/GEMINI.md"),
            Some(".agents/rules/local-prompts.md"),
            None,
            DirFrontmatter,
        ),
        (
            "cursor",
            "Cursor",
            None,
            Some(".cursor/rules/local-prompts.mdc"),
            None,
            DirFrontmatter,
        ),
        (
            "windsurf",
            "Windsurf",
            None,
            Some(".windsurf/rules/local-prompts.md"),
            None,
            DirFrontmatter,
        ),
        (
            "opencode",
            "OpenCode",
            Some(".config/opencode/AGENTS.md"),
            None,
            Some("AGENTS.md"),
            ManagedBlock,
        ),
        ("cline", "Cline / Roo Code", None, None, None, ManagedBlock),
        (
            "gemini_cli",
            "Gemini CLI",
            Some(".gemini/GEMINI.md"),
            Some("GEMINI.md"),
            Some("GEMINI.md"),
            ManagedBlock,
        ),
    ];
    for (id, name, personal, project, base, mode) in candidates {
        let user_file = match id {
            "codex" => codex_directory.as_ref().map(|dir| dir.join("AGENTS.md")),
            "claude" => claude_directory.as_ref().map(|dir| dir.join("CLAUDE.md")),
            _ => personal.and_then(|path| home.map(|dir| dir.join(path))),
        };
        let capability = capability(id, name);
        workspace
            .agent_states
            .insert(id.to_owned(), AgentState::default());
        workspace.agent_configs.insert(
            id.to_owned(),
            AgentConfig {
                id: id.to_owned(),
                name: name.to_owned(),
                enabled: matches!(id, "codex" | "claude"),
                custom: false,
                user_file,
                project_file: project.map(PathBuf::from),
                base_file: base.map(PathBuf::from),
                project_mode: mode,
                eol: Eol::Lf,
                limit_bytes: (id == "codex").then_some(32_768),
                default_frontmatter: match id {
                    "antigravity" | "windsurf" => Some("---\ntrigger: always_on\n---".to_owned()),
                    "cursor" => Some("---\nalwaysApply: true\n---".to_owned()),
                    _ => None,
                },
                capability,
                verified_cli: None,
            },
        );
    }
    workspace
}

pub(crate) fn create_custom_agent(
    workspace: &mut Workspace,
    name: String,
) -> Result<String, StoreError> {
    let name = custom_agent_name(name)?;
    let id = format!("custom-{}", fresh_id()?);
    let config = AgentConfig {
        id: id.clone(),
        capability: capability(&id, &name),
        name,
        enabled: true,
        custom: true,
        user_file: None,
        project_file: None,
        base_file: None,
        project_mode: ProjectMode::ManagedBlock,
        eol: Eol::Lf,
        limit_bytes: None,
        default_frontmatter: None,
        verified_cli: None,
    };
    workspace.agent_configs.insert(id.clone(), config);
    workspace
        .agent_states
        .insert(id.clone(), AgentState::default());
    Ok(id)
}

pub(crate) fn custom_agent_name(name: String) -> Result<String, StoreError> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(StoreError::Invalid("Agent 名称应为 1 到 128 个字符"));
    }
    Ok(name.to_owned())
}

fn capability(id: &str, name: &str) -> Capability {
    let verified = cfg!(windows);
    let (version, order, activation, reload) = match id {
        "codex" => (
            verified.then_some("0.174.0"),
            "user scope, then repository root to working directory",
            "first nonempty rule per directory; AGENTS.override.md precedes AGENTS.md",
            "start a new CLI session",
        ),
        "claude" => (
            verified.then_some("2.1.328"),
            "user CLAUDE.md, team CLAUDE.md, then CLAUDE.local.md at the project level",
            "native scoped Markdown discovery",
            "start a new CLI session",
        ),
        _ => (
            None,
            "depends on the Agent and the selected file",
            "local rule file",
            "reload according to the Agent",
        ),
    };
    Capability {
        platform: if verified && version.is_some() {
            "Windows".to_owned()
        } else {
            "unverified".to_owned()
        },
        entry: name.to_owned(),
        tested_version: version.map(str::to_owned),
        load_order: order.to_owned(),
        activation: activation.to_owned(),
        reload: reload.to_owned(),
        evidence: version.map(|_| {
            if published_version(id).is_some() {
                format!("windows-x64-verified-{id}")
            } else {
                "windows-x64-rule-loading-verified".to_owned()
            }
        }),
        writes_released: published_version(id).is_some(),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodexUserSource {
    ManagedCandidate(PathBuf),
    ExistingOverride(PathBuf),
}

/// Resolve precedence within the explicitly selected Codex home.
pub fn codex_user_source(directory: &ApprovedRoot) -> io::Result<CodexUserSource> {
    let user_file = directory.authorize(Path::new("AGENTS.md"))?;
    if let Some(override_path) = codex_shadowing_file(&user_file)? {
        return Ok(CodexUserSource::ExistingOverride(override_path));
    }
    Ok(CodexUserSource::ManagedCandidate(
        user_file.path().to_owned(),
    ))
}

pub(crate) fn codex_shadowing_file(
    user_file: &crate::fs_guard::AuthorizedPath,
) -> io::Result<Option<PathBuf>> {
    let override_path = user_file.sibling("AGENTS.override.md")?;
    if !override_path.is_missing() {
        let inspected = override_path.revalidate()?;
        let bytes = fs::read(inspected.path())?;
        override_path.revalidate()?;
        let raw = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
        if !raw.trim_start_matches('\u{feff}').trim().is_empty() {
            return Ok(Some(inspected.path().to_owned()));
        }
    }
    Ok(None)
}

pub fn codex_user_budget(directory: &ApprovedRoot) -> io::Result<usize> {
    let config = directory.authorize(Path::new("config.toml"))?;
    if config.is_missing() {
        return Ok(32_768);
    }
    let text = fs::read_to_string(config.revalidate()?.path())?;
    config.revalidate()?;
    let config: toml::Value = toml::from_str(&text).map_err(io::Error::other)?;
    match config.get("project_doc_max_bytes") {
        None => Ok(32_768),
        Some(value) => value
            .as_integer()
            .and_then(|number| usize::try_from(number).ok())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "project_doc_max_bytes must be nonnegative",
                )
            }),
    }
}
