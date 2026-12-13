//! Pure byte-preserving assembly for user and project instructions.

use crate::{
    fs_guard::AuthorizedPath,
    model::{BoardItem, DiskVersion, Eol, Piece, ProjectMode, Workspace},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

pub const START_MARKER: &str = "<!-- prompt-manager:start -->";
pub const END_MARKER: &str = "<!-- prompt-manager:end -->";
const PIECE_MARKER_PREFIX: &str = "<!-- atelier:piece ";
const PIECE_END_PREFIX: &str = "<!-- atelier:piece-end ";
const BOM: &[u8] = b"\xef\xbb\xbf";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileError {
    InvalidUtf8,
    MarkerCorrupted,
    ReservedMarker,
    RepairChangesContent,
    UnknownAgent,
    UnknownProject,
    UnknownPiece,
    OverrideProtected,
    FrontmatterProtected,
    InvalidFrontmatter,
    TeamFileProtected,
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for CompileError {}

#[derive(Clone, Copy, Default)]
pub struct FileInput<'a> {
    pub current: Option<&'a [u8]>,
    /// Only supplied from the registry for a file exclusively created by ATELIER.
    pub exclusive_version: Option<&'a DiskVersion>,
    pub managed: Option<ManagedRange>,
}

#[derive(Clone, Copy, Default)]
pub struct ProjectInputs<'a> {
    pub target: FileInput<'a>,
    pub upstream: FileInput<'a>,
    pub team_base: Option<&'a [u8]>,
}

#[derive(Default)]
pub(crate) struct ProjectPaths<'a> {
    pub target: Option<&'a AuthorizedPath>,
    pub upstream: Option<&'a AuthorizedPath>,
    pub team_base: Option<&'a AuthorizedPath>,
    pub user_native: &'a [&'a AuthorizedPath],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "bytes", rename_all = "kebab-case")]
pub enum FileAction {
    Unchanged,
    Write(Vec<u8>),
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Global,
    Agent,
    Project,
    External,
    Team,
    Frontmatter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Inclusion {
    Included,
    Inherited,
    Disabled,
    Muted,
    Paused,
    Duplicate,
    Empty,
    ActivationOnly,
    NativeSource,
    ExternalGlobalSource,
    SourceUnverified,
    PatchOff,
    PatchRetired,
    PatchModelUnset,
    PatchMismatch,
    PatchPending,
    PatchFixed,
    PatchRevise,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Segment {
    pub source: Source,
    pub inclusion: Inclusion,
    pub piece_id: Option<String>,
    pub uid: Option<String>,
    pub title: String,
    pub text: String,
    pub number: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub action: FileAction,
    pub segs: Vec<Segment>,
    pub file_bytes: usize,
    pub effective_bytes: usize,
    pub result_version: DiskVersion,
    #[serde(skip)]
    pub(crate) managed: Option<ManagedRange>,
}

impl Preview {
    pub fn managed_range(&self) -> Option<ManagedRange> {
        self.managed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedRange {
    start: usize,
    body: usize,
    end: usize,
}

impl ManagedRange {
    pub(crate) fn split(self, bytes: &[u8]) -> Result<ManagedBlock<'_>, CompileError> {
        let text = std::str::from_utf8(bytes).map_err(|_| CompileError::InvalidUtf8)?;
        let get = |range: std::ops::Range<usize>| {
            text.get(range)
                .map(str::as_bytes)
                .ok_or(CompileError::MarkerCorrupted)
        };
        Ok(ManagedBlock {
            before: get(0..self.start)?,
            separator: get(self.start..self.body)?,
            body: get(self.body..self.end)?,
            after: get(self.end..text.len())?,
        })
    }

    pub(crate) fn locate(self, old: &[u8], current: &[u8]) -> Result<Self, CompileError> {
        let parts = self.split(old)?;
        if old == current {
            return Ok(self);
        }
        let text = std::str::from_utf8(current).map_err(|_| CompileError::InvalidUtf8)?;
        let body = std::str::from_utf8(parts.body).expect("validated UTF-8");
        if !body.is_empty() {
            let mut hits = text.match_indices(body).filter(|(start, _)| {
                *start == 0 || current[..*start].ends_with(b"\n") || &current[..*start] == BOM
            });
            if let Some((at, _)) = hits.next() {
                if hits.next().is_some() {
                    return Err(CompileError::MarkerCorrupted);
                }
                let start = if current[..at] == old[..self.body] {
                    self.start
                } else {
                    at
                };
                return Ok(Self {
                    start,
                    body: at,
                    end: at + body.len(),
                });
            }
        }
        let body_end = current
            .len()
            .checked_sub(parts.after.len())
            .ok_or(CompileError::MarkerCorrupted)?;
        if body_end < self.body
            || !current.starts_with(&old[..self.body])
            || !current.ends_with(parts.after)
        {
            return Err(CompileError::MarkerCorrupted);
        }
        if body.is_empty() {
            return Ok(Self {
                end: self.body,
                ..self
            });
        }
        let middle = text
            .get(self.body..body_end)
            .ok_or(CompileError::MarkerCorrupted)?;
        let changes = similar::TextDiff::from_lines(body, middle);
        let mut from = 0;
        let mut until = middle.len();
        for change in changes.ops() {
            let old = change.old_range();
            let new = change.new_range();
            if change.tag() == similar::DiffTag::Insert {
                let inserted = changes.new_slices()[new.clone()]
                    .iter()
                    .map(|line| line.len())
                    .sum::<usize>();
                if old.start == 0 {
                    from = inserted;
                }
                if old.start == changes.old_slices().len() {
                    until -= inserted;
                }
            }
            if change.tag() == similar::DiffTag::Replace
                && new.len() > old.len()
                && ((old.start == 0 && (parts.before.is_empty() || parts.before == BOM))
                    || (old.end == changes.old_slices().len() && parts.after.is_empty()))
            {
                return Err(CompileError::MarkerCorrupted);
            }
        }
        let start = if from == 0 {
            self.start
        } else {
            self.body + from
        };
        Ok(Self {
            start,
            body: self.body + from,
            end: self.body + until,
        })
    }
}

type Output = (Option<Vec<u8>>, Option<ManagedRange>);

#[derive(Debug, PartialEq, Eq)]
pub struct ManagedBlock<'a> {
    pub before: &'a [u8],
    pub body: &'a [u8],
    pub after: &'a [u8],
    separator: &'a [u8],
}

pub fn parse_block(bytes: &[u8]) -> Result<Option<ManagedBlock<'_>>, CompileError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CompileError::InvalidUtf8)?;
    let bom = if bytes.starts_with(BOM) { BOM.len() } else { 0 };
    let mut offsets = None;
    let mut closed = None;
    let mut pos = bom;
    for line in text[bom..].split_inclusive('\n') {
        let content = trim_marker_line(line);
        if content == START_MARKER {
            if offsets.replace((pos, pos + line.len())).is_some() {
                return Err(CompileError::MarkerCorrupted);
            }
        } else if content == END_MARKER
            && (offsets.is_none() || closed.replace((pos, pos + line.len())).is_some())
        {
            return Err(CompileError::MarkerCorrupted);
        }
        pos += line.len();
    }
    match (offsets, closed) {
        (None, None) => Ok(None),
        (Some((start, body)), Some((end, after))) => Ok(Some(ManagedBlock {
            before: &bytes[..start],
            body: &bytes[body..end],
            after: &bytes[after..],
            separator: &[],
        })),
        _ => Err(CompileError::MarkerCorrupted),
    }
}

pub(crate) fn file_block(
    bytes: &[u8],
    managed: Option<ManagedRange>,
) -> Result<Option<ManagedBlock<'_>>, CompileError> {
    match managed {
        Some(range) => range.split(bytes).map(Some),
        None => parse_block(bytes),
    }
}

pub(crate) fn remove_legacy_markers(
    bytes: &[u8],
) -> Result<(Vec<u8>, Option<ManagedRange>), CompileError> {
    let Some(block) = parse_block(bytes)? else {
        return Ok((bytes.to_vec(), None));
    };
    let body = std::str::from_utf8(block.body)
        .expect("validated UTF-8")
        .split_inclusive('\n')
        .filter(|line| piece_marker_id(line).is_none())
        .collect::<String>();
    let start = block.before.len();
    let range = ManagedRange {
        start,
        body: start,
        end: start + body.len(),
    };
    Ok((
        [block.before, body.as_bytes(), block.after].concat(),
        Some(range),
    ))
}

pub fn validate_piece_body(body: &str) -> Result<(), CompileError> {
    let parsed = parse_block(body.trim_start_matches('\u{feff}').as_bytes());
    if matches!(parsed, Ok(None))
        && !body.contains('\r')
        && !body.lines().any(|line| piece_marker_id(line).is_some())
    {
        Ok(())
    } else {
        Err(CompileError::ReservedMarker)
    }
}

pub fn piece_marker(uid: &str) -> String {
    format!("{PIECE_MARKER_PREFIX}{uid} -->")
}

fn trim_marker_line(line: &str) -> &str {
    line.trim_end_matches([' ', '\t', '\r', '\n'])
}

pub(crate) fn is_legacy_marker(line: &str) -> bool {
    matches!(trim_marker_line(line), START_MARKER | END_MARKER) || piece_marker_id(line).is_some()
}

pub(crate) fn piece_marker_id(line: &str) -> Option<(bool, &str)> {
    let line = trim_marker_line(line);
    let (end, value) = if let Some(value) = line.strip_prefix(PIECE_MARKER_PREFIX) {
        (false, value)
    } else {
        (true, line.strip_prefix(PIECE_END_PREFIX)?)
    };
    let uid = value.strip_suffix(" -->")?;
    (!uid.is_empty()
        && uid.len() <= 128
        && uid
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'))
    .then_some((end, uid))
}

/// Check an explicit marker repair without changing any non-marker bytes.
pub fn preview_marker_repair(current: &[u8], corrected: &[u8]) -> Result<Preview, CompileError> {
    if !matches!(parse_block(current), Err(CompileError::MarkerCorrupted)) {
        return Err(CompileError::MarkerCorrupted);
    }
    parse_block(corrected)?;
    if without_markers(current) != without_markers(corrected) {
        return Err(CompileError::RepairChangesContent);
    }
    Ok(preview(
        Some(current),
        (Some(corrected.to_vec()), None),
        Vec::new(),
        0,
    ))
}

fn without_markers(bytes: &[u8]) -> Vec<u8> {
    let mut original = Vec::with_capacity(bytes.len());
    let mut remaining = bytes;
    if let Some(body) = remaining.strip_prefix(BOM) {
        original.extend_from_slice(BOM);
        remaining = body;
    }
    for line in remaining.split_inclusive(|byte| *byte == b'\n') {
        let outer_marker = std::str::from_utf8(line)
            .is_ok_and(|line| matches!(trim_marker_line(line), START_MARKER | END_MARKER));
        if !outer_marker {
            original.extend_from_slice(line);
        }
    }
    original
}

pub fn compile_user(
    workspace: &Workspace,
    agent: &str,
    target: FileInput<'_>,
) -> Result<Preview, CompileError> {
    compile_user_with_sources(workspace, agent, target, None, &[])
}

pub(crate) fn compile_user_with_sources(
    workspace: &Workspace,
    agent: &str,
    target: FileInput<'_>,
    path: Option<&AuthorizedPath>,
    additional_native: &[&AuthorizedPath],
) -> Result<Preview, CompileError> {
    let config = workspace
        .agent_configs
        .get(agent)
        .ok_or(CompileError::UnknownAgent)?;
    let mut native = additional_native.to_vec();
    native.extend(native_file_with_range(path, target.current, target.managed));
    let mut selection = user_selection(workspace, agent, &native, None)?;
    let current = target.current.unwrap_or_default();
    let block = file_block(current, target.managed)?;
    let rendered = render_block(&selection.segments, config.eol);
    let output = splice(target, block.as_ref(), &rendered, config.eol, false);
    let mut segments = outside(current, block.as_ref(), false);
    segments.append(&mut selection.segments);
    segments.extend(outside(current, block.as_ref(), true));
    Ok(preview(target.current, output, segments, 0))
}

/// The first confirmed write moves the imported source into the managed block.
/// Later compilations retain all current bytes outside that block.
pub(crate) fn compile_shared_gemini(
    workspace: &Workspace,
    agent: &str,
    path: &AuthorizedPath,
    current: &[u8],
    managed: Option<ManagedRange>,
) -> Result<Preview, CompileError> {
    let block = file_block(current, managed)?;
    let mut selection = user_selection(workspace, agent, &[], Some(path))?;
    let eol = if let Some(block) = &block {
        block.body
    } else {
        current
    };
    let eol = if eol
        .split_inclusive(|&b| b == b'\n')
        .find(|line| line.ends_with(b"\n"))
        .is_some_and(|line| line.ends_with(b"\r\n"))
    {
        Eol::CrLf
    } else {
        Eol::Lf
    };
    if block.is_none()
        && !selection.segments.iter().any(|seg| {
            seg.inclusion == Inclusion::Included
                && seg
                    .piece_id
                    .as_ref()
                    .and_then(|id| workspace.imported_sources.get(id))
                    .is_some_and(|source| source.matches(path))
        })
    {
        return Err(CompileError::ReservedMarker);
    }
    let rendered = render_block(&selection.segments, eol);
    let input = FileInput {
        current: Some(if block.is_some() {
            current
        } else {
            current.strip_prefix(BOM).map_or(&[][..], |_| BOM)
        }),
        ..Default::default()
    };
    let output = splice(input, block.as_ref(), &rendered, eol, true);
    let mut segments = Vec::new();
    if block.is_some() {
        segments.extend(outside(current, block.as_ref(), false));
    }
    segments.append(&mut selection.segments);
    if block.is_some() {
        segments.extend(outside(current, block.as_ref(), true));
    }
    Ok(preview(Some(current), output, segments, 0))
}

pub fn compile_project(
    workspace: &Workspace,
    project: &str,
    agent: &str,
    inputs: ProjectInputs<'_>,
) -> Result<Preview, CompileError> {
    compile_project_with_sources(workspace, project, agent, inputs, ProjectPaths::default())
}

pub(crate) fn compile_project_with_sources(
    workspace: &Workspace,
    project: &str,
    agent: &str,
    inputs: ProjectInputs<'_>,
    paths: ProjectPaths<'_>,
) -> Result<Preview, CompileError> {
    let config = workspace
        .agent_configs
        .get(agent)
        .ok_or(CompileError::UnknownAgent)?;
    let project = workspace
        .projects
        .get(project)
        .ok_or(CompileError::UnknownProject)?;
    if !project.enabled_agents.contains(agent) {
        return Err(CompileError::UnknownAgent);
    }

    let mut local_native = Vec::new();
    local_native.extend(native_file_with_range(
        paths.upstream,
        inputs.upstream.current,
        inputs.upstream.managed,
    ));
    if matches!(
        config.project_mode,
        ProjectMode::ReplaceOverride | ProjectMode::AdditiveLocal
    ) {
        local_native.extend(native_file(paths.team_base, inputs.team_base));
    }
    if config.project_mode != ProjectMode::ReplaceOverride {
        local_native.extend(native_file_with_range(
            paths.target,
            inputs.target.current,
            inputs.target.managed,
        ));
    }
    let mut user_native = paths.user_native.to_vec();
    user_native.extend(local_native.iter().copied());
    let upstream = compile_user_with_sources(
        workspace,
        agent,
        inputs.upstream,
        paths.upstream,
        &user_native,
    )?;
    let inherited = upstream
        .segs
        .iter()
        .filter(|seg| seg.inclusion == Inclusion::Included)
        .filter_map(|seg| seg.piece_id.clone())
        .collect();
    let mut local = Selection::new(inherited, &local_native);
    local.select(
        workspace,
        agent,
        &project.items,
        Source::Project,
        project.paused,
        &BTreeSet::new(),
    )?;
    let rendered = render_block(&local.segments, project.eol);
    let raw = inputs.target.current.unwrap_or_default();
    let block = file_block(raw, inputs.target.managed)?;
    let mut segments = upstream.segs;
    let mut added_context = upstream.file_bytes;
    let mut non_instruction_bytes = 0;
    let base = inputs.team_base.unwrap_or_default();
    let ownership = exclusively_owned(inputs.target);

    use ProjectMode::*;
    let output = match config.project_mode {
        ReplaceOverride => {
            if inputs.target.current.is_some() && !ownership {
                return Err(CompileError::OverrideProtected);
            }
            if rendered.is_empty() {
                // On detach, the Agent gets the original file directly again.
                push_context(
                    &mut segments,
                    Source::Team,
                    "Team instructions",
                    base,
                    Inclusion::Included,
                )?;
                added_context += base.len();
                (None, None)
            } else {
                validate_raw_base(base)?;
                push_context(
                    &mut segments,
                    Source::Team,
                    "Mirrored team instructions",
                    base,
                    Inclusion::Included,
                )?;
                let mut bytes = base.to_vec();
                let range = append_managed(&mut bytes, &rendered, project.eol, None);
                (Some(bytes), Some(range))
            }
        }
        AdditiveLocal => {
            push_context(
                &mut segments,
                Source::Team,
                "Team instructions",
                base,
                Inclusion::Included,
            )?;
            added_context += base.len();
            segments.extend(outside(raw, block.as_ref(), false));
            splice(inputs.target, block.as_ref(), &rendered, project.eol, false)
        }
        DirFrontmatter => {
            let head = project
                .frontmatter_by_agent
                .get(agent)
                .or(config.default_frontmatter.as_ref())
                .ok_or(CompileError::InvalidFrontmatter)?;
            let header = parse_frontmatter(head.trim_end().as_bytes())?;
            if header.end != head.trim_end().len() {
                return Err(CompileError::InvalidFrontmatter);
            }
            let mut desired = generated_eol(head.trim_end(), project.eol).into_bytes();
            desired.extend_from_slice(project.eol.as_str().as_bytes());
            if inputs.target.current.is_some() {
                if !ownership {
                    return Err(CompileError::FrontmatterProtected);
                }
                let existing = parse_frontmatter(raw)?;
                if existing.yaml != header.yaml {
                    return Err(CompileError::FrontmatterProtected);
                }
                non_instruction_bytes = existing.end;
            }
            if rendered.is_empty() && inputs.target.current.is_none() {
                (None, None)
            } else {
                push_context(
                    &mut segments,
                    Source::Frontmatter,
                    "Rule activation",
                    &desired,
                    Inclusion::ActivationOnly,
                )?;
                if inputs.target.current.is_some() {
                    let start = non_instruction_bytes;
                    let before = block.as_ref().map_or(raw.len(), |block| block.before.len());
                    if before < start {
                        return Err(CompileError::MarkerCorrupted);
                    }
                    push_context(
                        &mut segments,
                        Source::External,
                        "Unmanaged content before block",
                        &raw[start..before],
                        Inclusion::Included,
                    )?;
                    splice(inputs.target, block.as_ref(), &rendered, project.eol, false)
                } else {
                    non_instruction_bytes = desired.len();
                    let range = append_managed(&mut desired, &rendered, project.eol, None);
                    (Some(desired), Some(range))
                }
            }
        }
        ManagedBlock => {
            if config.project_file.is_some()
                && config.project_file == config.base_file
                && !config.uses_project_file_in_place()
            {
                return Err(CompileError::TeamFileProtected);
            }
            segments.extend(outside(raw, block.as_ref(), false));
            splice(inputs.target, block.as_ref(), &rendered, project.eol, false)
        }
    };
    segments.append(&mut local.segments);
    if matches!(
        config.project_mode,
        AdditiveLocal | ManagedBlock | DirFrontmatter
    ) {
        segments.extend(outside(raw, block.as_ref(), true));
    }
    let mut result = preview(inputs.target.current, output, segments, added_context);
    result.effective_bytes -= non_instruction_bytes;
    Ok(result)
}

fn validate_raw_base(base: &[u8]) -> Result<(), CompileError> {
    match parse_block(base) {
        Ok(None) => Ok(()),
        Err(CompileError::InvalidUtf8) => Err(CompileError::InvalidUtf8),
        _ => Err(CompileError::ReservedMarker),
    }
}

pub(crate) fn native_file<'a>(
    file: Option<&'a AuthorizedPath>,
    bytes: Option<&[u8]>,
) -> Option<&'a AuthorizedPath> {
    native_file_with_range(file, bytes, None)
}

pub(crate) fn native_file_with_range<'a>(
    file: Option<&'a AuthorizedPath>,
    bytes: Option<&[u8]>,
    managed: Option<ManagedRange>,
) -> Option<&'a AuthorizedPath> {
    let file = file?;
    let bytes = bytes?;
    let has_text = |part| {
        std::str::from_utf8(part)
            .is_ok_and(|text| !text.trim_start_matches('\u{feff}').trim().is_empty())
    };
    match file_block(bytes, managed) {
        Ok(Some(block)) if has_text(block.before) || has_text(block.after) => Some(file),
        Ok(None) if has_text(bytes) => Some(file),
        _ => None,
    }
}

struct Selection<'a> {
    seen: BTreeSet<String>,
    inherited: BTreeSet<String>,
    segments: Vec<Segment>,
    native: &'a [&'a AuthorizedPath],
    shared_target: Option<&'a AuthorizedPath>,
}

impl<'a> Selection<'a> {
    fn new(inherited: BTreeSet<String>, native: &'a [&'a AuthorizedPath]) -> Self {
        Self {
            seen: inherited.clone(),
            inherited,
            segments: Vec::new(),
            native,
            shared_target: None,
        }
    }

    fn select(
        &mut self,
        workspace: &Workspace,
        agent: &str,
        items: &[BoardItem],
        source: Source,
        paused: bool,
        muted: &BTreeSet<String>,
    ) -> Result<(), CompileError> {
        for item in items {
            let piece = match (&item.piece_id, &item.priv_piece) {
                (Some(id), None) => workspace.pieces.get(id).ok_or(CompileError::UnknownPiece)?,
                (None, Some(piece)) => piece,
                _ => return Err(CompileError::UnknownPiece),
            };
            validate_piece_body(&piece.body)?;
            let mut source_path = None;
            let inclusion = if paused {
                Inclusion::Paused
            } else if !item.enabled {
                Inclusion::Disabled
            } else if piece.body.trim().is_empty() {
                Inclusion::Empty
            } else if item.piece_id.as_ref().is_some_and(|id| muted.contains(id)) {
                Inclusion::Muted
            } else if let Some(exclusion) = item
                .piece_id
                .as_deref()
                .and_then(|id| workspace.model_patches.exclusion(id, agent))
            {
                use crate::patches::Exclusion::*;
                match exclusion {
                    Off => Inclusion::PatchOff,
                    Retired => Inclusion::PatchRetired,
                    ModelUnset => Inclusion::PatchModelUnset,
                    ModelMismatch => Inclusion::PatchMismatch,
                    Pending => Inclusion::PatchPending,
                    Fixed => Inclusion::PatchFixed,
                    Revise => Inclusion::PatchRevise,
                }
            } else if let Some((cause, path)) = item
                .piece_id
                .as_deref()
                .and_then(|id| self.native_resolution(workspace, agent, id))
            {
                source_path = Some(path.to_owned());
                cause
            } else if item
                .piece_id
                .as_ref()
                .is_some_and(|id| self.inherited.contains(id))
            {
                Inclusion::Inherited
            } else if item
                .piece_id
                .as_ref()
                .is_some_and(|id| !self.seen.insert(id.clone()))
            {
                Inclusion::Duplicate
            } else {
                Inclusion::Included
            };
            let mut segment = piece_segment(piece, item, source, inclusion);
            segment.source_path = source_path;
            self.segments.push(segment);
        }
        Ok(())
    }

    fn native_resolution<'b>(
        &'b self,
        workspace: &'b Workspace,
        agent: &str,
        id: &str,
    ) -> Option<(Inclusion, &'b Path)> {
        let source = workspace.imported_sources.get(id)?;
        // A standalone global file keeps its own scope, even when its piece is reused.
        if source.is_global() {
            return source
                .primary_path()
                .map(|path| (Inclusion::ExternalGlobalSource, path));
        }
        if self.shared_target.is_some_and(|path| source.matches(path)) {
            return None;
        }
        if let Some(file) = self.native.iter().find(|file| source.matches(file)) {
            return Some((Inclusion::NativeSource, file.canonical_path()));
        }
        if !workspace.agent_configs[agent].custom && source.expects_native_loading(agent) {
            return source
                .primary_path()
                .map(|path| (Inclusion::SourceUnverified, path));
        }
        None
    }
}

fn piece_segment(piece: &Piece, item: &BoardItem, source: Source, inclusion: Inclusion) -> Segment {
    Segment {
        source,
        inclusion,
        piece_id: item.piece_id.clone(),
        uid: Some(item.uid.clone()),
        title: piece.title.clone(),
        text: piece.body.clone(),
        number: None,
        source_path: None,
    }
}

fn user_selection<'a>(
    workspace: &Workspace,
    agent: &str,
    native: &'a [&'a AuthorizedPath],
    shared_target: Option<&'a AuthorizedPath>,
) -> Result<Selection<'a>, CompileError> {
    let board = workspace
        .agent_states
        .get(agent)
        .ok_or(CompileError::UnknownAgent)?;
    let mut selection = Selection::new(BTreeSet::new(), native);
    selection.shared_target = shared_target;
    selection.select(
        workspace,
        agent,
        &workspace.global_items,
        Source::Global,
        board.paused,
        &board.muted_global_piece_ids,
    )?;
    selection.select(
        workspace,
        agent,
        &board.items,
        Source::Agent,
        board.paused,
        &BTreeSet::new(),
    )?;
    Ok(selection)
}

fn outside(current: &[u8], block: Option<&ManagedBlock<'_>>, after: bool) -> Vec<Segment> {
    let content = match (block, after) {
        (Some(block), true) => block.after,
        (Some(block), false) => block.before,
        (None, false) => current,
        (None, true) => &[],
    };
    let mut segments = Vec::new();
    // parse_block validated the whole input and split only at ASCII line boundaries.
    push_context(
        &mut segments,
        Source::External,
        "Unmanaged instructions",
        content,
        Inclusion::Included,
    )
    .expect("validated file content");
    segments
}

fn push_context(
    segments: &mut Vec<Segment>,
    source: Source,
    title: &str,
    bytes: &[u8],
    inclusion: Inclusion,
) -> Result<(), CompileError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CompileError::InvalidUtf8)?;
    if !text.trim_start_matches('\u{feff}').trim().is_empty() {
        segments.push(Segment {
            source,
            inclusion,
            piece_id: None,
            uid: None,
            title: title.to_owned(),
            text: text.to_owned(),
            number: None,
            source_path: None,
        });
    }
    Ok(())
}

fn generated_eol(value: &str, eol: Eol) -> String {
    value.replace("\r\n", "\n").replace('\n', eol.as_str())
}

fn render_block(items: &[Segment], eol: Eol) -> Vec<u8> {
    let eol = eol.as_str();
    let paragraphs: Vec<_> = items
        .iter()
        .filter(|item| item.inclusion == Inclusion::Included)
        .filter_map(|item| {
            item.uid.as_deref()?;
            let text = item.text.trim_end_matches('\n');
            (!text.trim().is_empty()).then(|| text.replace('\n', eol))
        })
        .collect();
    if paragraphs.is_empty() {
        Vec::new()
    } else {
        let separator = format!("{eol}{eol}");
        let content = format!("{}{eol}", paragraphs.join(&separator));
        content.into_bytes()
    }
}

fn append_managed(
    bytes: &mut Vec<u8>,
    rendered: &[u8],
    eol: Eol,
    separator: Option<&[u8]>,
) -> ManagedRange {
    let start = bytes.len();
    if !rendered.is_empty() {
        if let Some(separator) = separator {
            bytes.extend_from_slice(separator);
        } else if !bytes.is_empty() && bytes.as_slice() != BOM {
            let trailing = bytes
                .iter()
                .rev()
                .take_while(|&&byte| byte == b'\r' || byte == b'\n')
                .filter(|&&byte| byte == b'\n')
                .count();
            for _ in trailing..2 {
                bytes.extend_from_slice(eol.as_str().as_bytes());
            }
        }
    }
    let body = bytes.len();
    bytes.extend_from_slice(rendered);
    ManagedRange {
        start,
        body,
        end: bytes.len(),
    }
}

fn exclusively_owned(target: FileInput<'_>) -> bool {
    target
        .exclusive_version
        .is_some_and(|version| *version == DiskVersion::from_bytes(target.current))
}

fn splice(
    target: FileInput<'_>,
    block: Option<&ManagedBlock<'_>>,
    rendered: &[u8],
    eol: Eol,
    keep_empty_range: bool,
) -> Output {
    let mut updated = block
        .map_or(target.current.unwrap_or_default(), |block| block.before)
        .to_vec();
    let range = append_managed(
        &mut updated,
        rendered,
        eol,
        block.map(|block| block.separator),
    );
    if let Some(block) = block {
        updated.extend_from_slice(block.after);
    }
    if updated.is_empty()
        && rendered.is_empty()
        && !keep_empty_range
        && (target.current.is_none() || exclusively_owned(target))
    {
        (None, None)
    } else {
        (
            Some(updated),
            (!rendered.is_empty() || keep_empty_range).then_some(range),
        )
    }
}

struct Header {
    yaml: serde_yaml_ng::Value,
    end: usize,
}

fn parse_frontmatter(bytes: &[u8]) -> Result<Header, CompileError> {
    let skip = if bytes.starts_with(BOM) { BOM.len() } else { 0 };
    let text = std::str::from_utf8(&bytes[skip..]).map_err(|_| CompileError::InvalidUtf8)?;
    let mut lines = text.split_inclusive('\n');
    let first = lines.next().ok_or(CompileError::InvalidFrontmatter)?;
    if first.trim_end_matches(['\r', '\n']) != "---" {
        return Err(CompileError::InvalidFrontmatter);
    }
    let mut pos = first.len();
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text[first.len()..pos])
                .map_err(|_| CompileError::InvalidFrontmatter)?;
            if !yaml.is_mapping()
                || !(yaml
                    .get("trigger")
                    .and_then(|key| key.as_str())
                    .is_some_and(|mode| {
                        matches!(mode, "always_on" | "glob" | "model_decision" | "manual")
                    })
                    || yaml
                        .get("alwaysApply")
                        .and_then(|key| key.as_bool())
                        .is_some())
            {
                return Err(CompileError::InvalidFrontmatter);
            }
            return Ok(Header {
                yaml,
                end: skip + pos + line.len(),
            });
        }
        pos += line.len();
    }
    Err(CompileError::InvalidFrontmatter)
}

fn preview(
    current: Option<&[u8]>,
    (output, managed): Output,
    mut segs: Vec<Segment>,
    added_context: usize,
) -> Preview {
    let file_bytes = output.as_ref().map_or(0, Vec::len);
    let result_version = DiskVersion::from_bytes(output.as_deref());
    let action = if output.as_deref() == current {
        FileAction::Unchanged
    } else if let Some(bytes) = output {
        FileAction::Write(bytes)
    } else {
        FileAction::Delete
    };
    let mut count = 0;
    for segment in &mut segs {
        if matches!(
            segment.inclusion,
            Inclusion::Included | Inclusion::ActivationOnly
        ) {
            count += 1;
            segment.number = Some(count);
        }
    }
    Preview {
        action,
        segs,
        file_bytes,
        effective_bytes: file_bytes + added_context,
        result_version,
        managed,
    }
}
