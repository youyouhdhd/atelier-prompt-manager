//! Discover and copy existing local instructions without registering write targets.

use crate::{
    compiler::{self, CompileError},
    fs_guard::{ApprovedRoot, AuthorizedPath, same_path},
    model::{BoardItem, DiskVersion, Piece, PieceLayer, StoreError, Workspace, fresh_id},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};

const MAX_FILE_BYTES: usize = 128 * 1024;
const MAX_PREVIEW_BYTES: usize = 2 * 1024 * 1024;
const MAX_DIRECTORY_ENTRIES: usize = 192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Source {
    paths: BTreeSet<PathBuf>,
    agents: BTreeSet<String>,
    global: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<crate::fs_guard::FileIdentity>,
}

#[derive(Default)]
pub(crate) struct Locations {
    home: Option<PathBuf>,
    codex: Option<PathBuf>,
    claude: Option<PathBuf>,
    gemini_home: Option<PathBuf>,
    opencode: Option<PathBuf>,
}

impl Locations {
    pub(crate) fn from_environment() -> Self {
        let location = |key| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        Self {
            home: location("USERPROFILE").or_else(|| location("HOME")),
            codex: location("CODEX_HOME"),
            claude: location("CLAUDE_CONFIG_DIR"),
            gemini_home: location("GEMINI_CLI_HOME"),
            opencode: location("XDG_CONFIG_HOME").map(|dir| dir.join("opencode")),
        }
    }

    fn candidates(&self, workspace: &Workspace, scan: &mut Scan, boundary: Option<&ApprovedRoot>) {
        let home = self.home.as_ref();
        let codex = self
            .codex
            .clone()
            .or_else(|| home.map(|p| p.join(".codex")));
        let claude = self
            .claude
            .clone()
            .or_else(|| home.map(|p| p.join(".claude")));
        let gemini = self.gemini_rule("gemini_cli");
        let opencode = self
            .opencode
            .clone()
            .or_else(|| home.map(|p| p.join(".config/opencode")));
        let mut add = |owner: &str, path: PathBuf| {
            if owner.is_empty() || workspace.agent_configs.contains_key(owner) {
                scan.add_path(owner, path, boundary);
            }
        };
        if let Some(home) = home {
            add("", home.join(".agents/AGENTS.md"));
            add("", home.join("AGENTS.md"));
            if let Some(file) = self.gemini_rule("antigravity") {
                add("antigravity", file);
            }
            add("antigravity", home.join(".gemini/AGENTS.md"));
            add("dsh", home.join(".dsh/AGENTS.md"));
            add(
                "windsurf",
                home.join(".codeium/windsurf/memories/global_rules.md"),
            );
        }
        if let Some(file) = gemini {
            add("gemini_cli", file);
        }
        if let Some(folder) = codex {
            add("codex", folder.join("AGENTS.md"));
            add("codex", folder.join("AGENTS.override.md"));
        }
        if let Some(folder) = &claude {
            add("claude", folder.join("CLAUDE.md"));
        }
        if let Some(folder) = opencode {
            add("opencode", folder.join("AGENTS.md"));
        }
        for (id, config) in &workspace.agent_configs {
            let Some(path) = &config.user_file else {
                continue;
            };
            // A process override takes precedence over a default saved by an earlier launch.
            let default = match id.as_str() {
                "codex" if self.codex.is_some() => Some(".codex/AGENTS.md"),
                "claude" if self.claude.is_some() => Some(".claude/CLAUDE.md"),
                "gemini_cli" if self.gemini_home.is_some() => Some(".gemini/GEMINI.md"),
                "opencode" if self.opencode.is_some() => Some(".config/opencode/AGENTS.md"),
                _ => None,
            };
            if !config.custom
                && default
                    .zip(home)
                    .is_some_and(|(name, root)| path == &root.join(name))
            {
                continue;
            }
            if matches!(path.extension().and_then(|ext| ext.to_str()), Some(ext) if ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("mdc"))
            {
                add(id, path.clone());
            }
        }
        if let Some(folder) = claude
            && workspace.agent_configs.contains_key("claude")
        {
            scan.add_directory("claude", folder.join("rules"), boundary);
        }
        if let Some(home) = home
            && workspace.agent_configs.contains_key("cline")
        {
            scan.add_directory("cline", home.join("Documents/Cline/Rules"), boundary);
            scan.add_directory("cline", home.join(".roo/rules"), boundary);
        }
    }

    pub(crate) fn scan(&self, workspace: &Workspace, boundary: Option<&ApprovedRoot>) -> Scan {
        let mut scan = Scan::default();
        self.candidates(workspace, &mut scan, boundary);
        scan
    }

    fn gemini_rule(&self, agent: &str) -> Option<PathBuf> {
        let location = match agent {
            "antigravity" => self.home.as_ref(),
            "gemini_cli" => self.gemini_home.as_ref().or(self.home.as_ref()),
            _ => None,
        }?;
        Some(location.join(".gemini/GEMINI.md"))
    }

    pub(crate) fn shared_gemini(&self, boundary: Option<&ApprovedRoot>) -> Option<AuthorizedPath> {
        let a = self.gemini_rule("antigravity")?;
        let b = self.gemini_rule("gemini_cli")?;
        if !in_scan_scope(&a, boundary) || !in_scan_scope(&b, boundary) {
            return None;
        }
        let a = ApprovedRoot::approve(a.parent()?)
            .ok()?
            .authorize(Path::new("GEMINI.md"))
            .ok()?;
        let b = ApprovedRoot::approve(b.parent()?)
            .ok()?
            .authorize(Path::new("GEMINI.md"))
            .ok()?;
        (within(a.root(), boundary)
            && within(b.root(), boundary)
            && same_path(a.canonical_path(), b.canonical_path()))
        .then_some(a)
    }

    /// Read the current built-in primary rule without registering a write target.
    pub(crate) fn read_primary(
        &self,
        workspace: &Workspace,
        agent: &str,
        boundary: Option<&ApprovedRoot>,
    ) -> Option<(AuthorizedPath, Vec<u8>)> {
        let config = workspace.agent_configs.get(agent)?;
        let paths = match agent {
            "codex" => {
                let dir = self
                    .codex
                    .clone()
                    .or_else(|| self.home.as_ref().map(|p| p.join(".codex")))?;
                vec![dir.join("AGENTS.override.md"), dir.join("AGENTS.md")]
            }
            "claude" => {
                let dir = self
                    .claude
                    .clone()
                    .or_else(|| self.home.as_ref().map(|p| p.join(".claude")))?;
                vec![dir.join("CLAUDE.md")]
            }
            "antigravity" | "gemini_cli" => vec![self.gemini_rule(agent)?],
            "opencode" => vec![
                self.opencode
                    .clone()
                    .or_else(|| self.home.as_ref().map(|home| home.join(".config/opencode")))?
                    .join("AGENTS.md"),
            ],
            "windsurf" => vec![
                self.home
                    .as_ref()?
                    .join(".codeium/windsurf/memories/global_rules.md"),
            ],
            _ => vec![config.user_file.clone()?],
        };
        for path in paths {
            if !in_scan_scope(&path, boundary) {
                return None;
            }
            let Some(file) = AuthorizedPath::discover_file(&path).ok()? else {
                continue;
            };
            if !within(file.root(), boundary) {
                return None;
            }
            let bytes = file.read_guarded_limited(MAX_FILE_BYTES).ok()?;
            if agent == "codex"
                && path.ends_with("AGENTS.override.md")
                && std::str::from_utf8(&bytes)
                    .ok()?
                    .trim_start_matches('\u{feff}')
                    .trim()
                    .is_empty()
            {
                continue;
            }
            compiler::native_file(Some(&file), Some(&bytes))?;
            return Some((file, bytes));
        }
        None
    }
}

pub(crate) struct Candidate {
    file: AuthorizedPath,
    source: Source,
    aliases: Vec<AuthorizedPath>,
    codex_paths: Vec<AuthorizedPath>,
}

#[derive(Default)]
pub(crate) struct Scan {
    candidates: Vec<Candidate>,
    pub skipped: Vec<Skipped>,
}

#[derive(Serialize)]
pub(crate) struct Skipped {
    path: PathBuf,
    reason: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Preview {
    id: Option<usize>,
    #[serde(flatten)]
    source: Source,
    body: Option<String>,
    piece_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    piece_ids: Vec<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    shadowed_agents: BTreeSet<String>,
}

pub(crate) struct PlannedImport {
    candidate: Candidate,
    version: DiskVersion,
    shadowed_agents: BTreeSet<String>,
}

impl Scan {
    fn add_path(&mut self, owner: &str, path: PathBuf, boundary: Option<&ApprovedRoot>) {
        self.add_source(Some(owner), path, boundary);
    }

    pub(crate) fn selected_file(
        path: PathBuf,
        boundary: Option<&ApprovedRoot>,
    ) -> io::Result<Self> {
        validate_extension(&path)?;
        if !in_scan_scope(&path, boundary) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut scan = Self::default();
        scan.add_source(None, path, boundary);
        Ok(scan)
    }

    fn add_source(&mut self, owner: Option<&str>, path: PathBuf, boundary: Option<&ApprovedRoot>) {
        if !in_scan_scope(&path, boundary) {
            return;
        }
        let file = match AuthorizedPath::discover_file(&path) {
            Ok(Some(file)) if !file.is_missing() && within(file.root(), boundary) => file,
            Ok(_) => return,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) => {
                if !self.skipped.iter().any(|row| row.path == path) {
                    self.skipped.push(Skipped {
                        path,
                        reason: "无法安全读取",
                    });
                }
                return;
            }
        };
        let index = self
            .candidates
            .iter()
            .position(|row| row.file.aliases(&file));
        let row = match index {
            Some(index) => &mut self.candidates[index],
            None => {
                self.candidates.push(Candidate {
                    file: file.clone(),
                    source: Source {
                        paths: BTreeSet::new(),
                        agents: BTreeSet::new(),
                        global: false,
                        identity: file.file_identity().cloned(),
                    },
                    aliases: Vec::new(),
                    codex_paths: Vec::new(),
                });
                self.candidates.last_mut().expect("inserted candidate")
            }
        };
        let saved_path = file.canonical_path().to_owned();
        if owner == Some("codex")
            && !row
                .codex_paths
                .iter()
                .any(|path| same_path(path.canonical_path(), &saved_path))
        {
            row.codex_paths.push(file.clone());
        }
        if row.source.paths.insert(saved_path) {
            row.aliases.push(file);
        }
        match owner {
            Some("") => row.source.global = true,
            Some(id) => {
                row.source.agents.insert(id.to_owned());
            }
            None => {}
        }
    }

    fn add_directory(&mut self, owner: &str, path: PathBuf, boundary: Option<&ApprovedRoot>) {
        if !in_scan_scope(&path, boundary) {
            return;
        }
        let mut pending = VecDeque::from([path.clone()]);
        let mut remaining = MAX_DIRECTORY_ENTRIES;
        while let Some(directory) = pending.pop_front() {
            let root = match ApprovedRoot::discover_directory(&directory) {
                Ok(Some(root)) => root,
                Ok(None) => continue,
                Err(_) => {
                    self.skipped.push(Skipped {
                        path: directory,
                        reason: "无法安全读取目录",
                    });
                    continue;
                }
            };
            if !within(&root, boundary) {
                continue;
            }
            let Ok(entries) = fs::read_dir(root.path()) else {
                self.skipped.push(Skipped {
                    path: directory,
                    reason: "无法读取目录",
                });
                continue;
            };
            let mut entries = entries.take(remaining + 1).collect::<Result<Vec<_>, _>>();
            if let Ok(entries) = &mut entries {
                if entries.len() > remaining {
                    self.skipped.push(Skipped {
                        path,
                        reason: "目录项过多，请手动导入所需文件",
                    });
                    return;
                }
                remaining -= entries.len();
                entries.sort_by_key(fs::DirEntry::file_name);
                for entry in entries {
                    let kind = entry.file_type();
                    let path = entry.path();
                    if kind.as_ref().is_ok_and(|kind| kind.is_dir()) {
                        pending.push_back(path);
                    } else if path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                    {
                        self.add_path(owner, path, boundary);
                    }
                }
            } else {
                self.skipped.push(Skipped {
                    path: directory,
                    reason: "无法完整读取目录",
                });
            }
        }
    }

    pub(crate) fn preview(
        mut self,
        workspace: &Workspace,
    ) -> (Vec<Preview>, Vec<Skipped>, Vec<PlannedImport>) {
        let mut rows = Vec::new();
        let mut plans = Vec::new();
        let mut remaining = MAX_PREVIEW_BYTES;
        for candidate in self.candidates {
            let existing: Vec<_> = workspace
                .imported_sources
                .iter()
                .filter(|(_, imported)| candidate.aliases.iter().any(|file| imported.matches(file)))
                .map(|(id, _)| id.clone())
                .collect();
            if let Some(piece) = existing.first() {
                let source = workspace.imported_sources[piece].clone();
                rows.push(Preview {
                    id: None,
                    source,
                    body: None,
                    piece_id: Some(piece.clone()),
                    piece_ids: existing,
                    shadowed_agents: BTreeSet::new(),
                });
                continue;
            }
            match candidate.read() {
                Ok((_, body)) if body.len() > remaining => self.skipped.push(Skipped {
                    path: candidate.file.path().to_owned(),
                    reason: "本次预览已达容量上限，请分批导入",
                }),
                Ok((version, body)) => {
                    remaining -= body.len();
                    let shadowed_agents = candidate.shadowed_agents();
                    rows.push(Preview {
                        id: Some(plans.len()),
                        source: candidate.source.clone(),
                        body: Some(body),
                        piece_id: None,
                        piece_ids: Vec::new(),
                        shadowed_agents: shadowed_agents.clone(),
                    });
                    plans.push(PlannedImport {
                        candidate,
                        version,
                        shadowed_agents,
                    });
                }
                Err(reason) => self.skipped.push(Skipped {
                    path: candidate.file.path().to_owned(),
                    reason,
                }),
            }
        }
        (rows, self.skipped, plans)
    }
}

fn within(root: &ApprovedRoot, boundary: Option<&ApprovedRoot>) -> bool {
    boundary.is_none_or(|boundary| root.path().starts_with(boundary.path()))
}

fn in_scan_scope(path: &Path, boundary: Option<&ApprovedRoot>) -> bool {
    let Some(boundary) = boundary else {
        return true;
    };
    #[cfg(windows)]
    {
        let to_local = |path: &Path| {
            let spelling = path.to_string_lossy().replace('/', "\\");
            PathBuf::from(spelling.strip_prefix(r"\\?\").unwrap_or(&spelling))
        };
        let root = to_local(boundary.path());
        to_local(path)
            .ancestors()
            .any(|parent| same_path(parent, &root))
    }
    #[cfg(not(windows))]
    path.starts_with(boundary.path())
}

impl Candidate {
    fn shadowed_agents(&self) -> BTreeSet<String> {
        if !self.codex_paths.is_empty()
            && self.codex_paths.iter().all(|file| {
                file.path()
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("AGENTS.md"))
                    && file
                        .sibling("AGENTS.override.md")
                        .and_then(|override_file| {
                            if override_file.is_missing() {
                                return Ok(false);
                            }
                            let bytes = override_file.read_guarded_limited(MAX_FILE_BYTES)?;
                            let text = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
                            Ok(!text.trim_start_matches('\u{feff}').trim().is_empty())
                        })
                        .unwrap_or(true)
            })
        {
            BTreeSet::from(["codex".to_owned()])
        } else {
            BTreeSet::new()
        }
    }

    fn read(&self) -> Result<(DiskVersion, String), &'static str> {
        for alias in &self.aliases {
            alias.revalidate().map_err(|_| "源文件或路径已改变")?;
        }
        let bytes = self
            .file
            .read_guarded_limited(MAX_FILE_BYTES)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::FileTooLarge {
                    "超过 128 KiB，请手动拆解"
                } else {
                    "无法安全读取"
                }
            })?;
        let version = DiskVersion::from_bytes(Some(&bytes));
        let text = std::str::from_utf8(&bytes).map_err(|_| "需要 UTF-8 Markdown")?;
        // Parse after normalizing line endings so a bare CR cannot hide a managed marker.
        let normalized = text
            .trim_start_matches('\u{feff}')
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let body = match compiler::parse_block(normalized.as_bytes()) {
            Ok(None) => normalized,
            Ok(Some(block)) => {
                let before = std::str::from_utf8(block.before).expect("normalized UTF-8");
                let after = std::str::from_utf8(block.after).expect("normalized UTF-8");
                [before, after].concat()
            }
            Err(CompileError::MarkerCorrupted) => return Err("已有受控区块标记残缺"),
            Err(_) => return Err("无法读取规则正文"),
        };
        if body.trim().is_empty() {
            return Err("没有可导入的区块外正文");
        }
        Ok((version, body))
    }
}

pub(crate) fn validate_extension(path: &Path) -> io::Result<()> {
    if path.extension().is_some_and(|ext| {
        ["md", "mdc", "markdown", "txt"]
            .iter()
            .any(|suffix| ext.eq_ignore_ascii_case(suffix))
    }) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请选择 Markdown 或纯文本规则文件",
        ))
    }
}

impl Source {
    pub(crate) fn matches(&self, file: &AuthorizedPath) -> bool {
        self.paths
            .iter()
            .any(|path| same_path(path, file.canonical_path()))
            || self
                .identity
                .as_ref()
                .is_some_and(|identity| Some(identity) == file.file_identity())
    }

    pub(crate) fn expects_native_loading(&self, agent: &str) -> bool {
        self.agents.contains(agent)
    }

    pub(crate) fn is_global(&self) -> bool {
        self.global
    }

    pub(crate) fn primary_path(&self) -> Option<&Path> {
        self.paths.first().map(PathBuf::as_path)
    }
}

pub(crate) fn assign_pending(
    workspace: &mut Workspace,
    piece: &str,
    agent: &str,
) -> Result<(), StoreError> {
    let Some(source) = workspace
        .imported_sources
        .get_mut(piece)
        .filter(|source| !source.global && source.agents.is_empty())
    else {
        return Err(StoreError::Invalid("这块拼图已归属，请刷新后查看"));
    };
    let state = workspace
        .agent_states
        .get_mut(agent)
        .ok_or(StoreError::UnknownTarget)?;
    if !state
        .items
        .iter()
        .any(|item| item.piece_id.as_deref() == Some(piece))
    {
        state.items.push(imported_item(piece, false));
    }
    source.agents.insert(agent.to_owned());
    Ok(())
}

fn imported_item(piece: &str, enabled: bool) -> BoardItem {
    BoardItem {
        uid: format!("import-{piece}"),
        enabled,
        piece_id: Some(piece.to_owned()),
        priv_piece: None,
    }
}

impl PlannedImport {
    pub(crate) fn global(&self) -> bool {
        self.candidate.source.global
    }

    pub(crate) fn approved_content(&self) -> Result<String, &'static str> {
        let (version, text) = self.candidate.read()?;
        if version != self.version || self.candidate.shadowed_agents() != self.shadowed_agents {
            return Err("文件已改变");
        }
        Ok(text)
    }

    pub(crate) fn insert(
        &self,
        workspace: &mut Workspace,
        body: String,
        activate_global: bool,
    ) -> Result<String, StoreError> {
        let source = &self.candidate.source;
        let id = fresh_id()?;
        let name = self
            .candidate
            .file
            .path()
            .file_name()
            .expect("authorized filename")
            .to_string_lossy();
        let scopes = source
            .global
            .then_some("全局通用基线")
            .into_iter()
            .chain(
                source
                    .agents
                    .iter()
                    .map(|id| workspace.agent_configs[id].name.as_str()),
            )
            .collect::<Vec<_>>()
            .join(" / ");
        let title = if scopes.is_empty() {
            name.into_owned()
        } else {
            format!("{scopes} · {name}")
        };
        workspace.pieces.insert(
            id.clone(),
            Piece {
                id: id.clone(),
                layer: if source.global {
                    PieceLayer::Global
                } else {
                    PieceLayer::Agent
                },
                title,
                body,
            },
        );
        if source.global {
            workspace
                .global_items
                .push(imported_item(&id, activate_global));
        }
        for agent in &source.agents {
            if let Some(state) = workspace.agent_states.get_mut(agent) {
                state
                    .items
                    .push(imported_item(&id, !self.shadowed_agents.contains(agent)));
            }
        }
        workspace
            .imported_sources
            .insert(id.clone(), source.clone());
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_override_uses_the_codex_path_of_a_shared_file() {
        let profile = tempfile::tempdir().unwrap();
        let global = profile.path().join(".agents");
        let codex = profile.path().join(".codex");
        fs::create_dir(&global).unwrap();
        fs::create_dir(&codex).unwrap();
        fs::write(global.join("AGENTS.md"), "Shared text\n").unwrap();
        fs::hard_link(global.join("AGENTS.md"), codex.join("AGENTS.md")).unwrap();
        fs::write(global.join("AGENTS.override.md"), "Unrelated text\n").unwrap();
        let workspace = crate::presets::initial_workspace(Some(profile.path()), None, None);
        let locations = Locations {
            home: Some(profile.path().to_owned()),
            ..Default::default()
        };
        let scan = || locations.scan(&workspace, None).preview(&workspace).0;

        let rows = scan();
        let shared = rows.iter().find(|row| row.source.global).unwrap();
        assert_eq!(shared.source.agents, BTreeSet::from(["codex".to_owned()]));
        assert!(shared.shadowed_agents.is_empty());

        fs::write(codex.join("AGENTS.override.md"), "Actual Codex override\n").unwrap();
        let rows = scan();
        let shared = rows.iter().find(|row| row.source.global).unwrap();
        assert_eq!(shared.shadowed_agents, BTreeSet::from(["codex".to_owned()]));
    }
}
