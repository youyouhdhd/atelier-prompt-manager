//! Line-based, byte-preserving comparison of confirmed and externally edited rule files.

use crate::compiler::{CompileError, ManagedRange, file_block, is_legacy_marker, piece_marker_id};
use serde::Serialize;
use similar::{ChangeTag, DiffTag, TextDiff};
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: LineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Equal,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedSection {
    pub uid: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedChange {
    pub kind: ManagedChangeKind,
    pub old_lines: Vec<String>,
    pub new_lines: Vec<String>,
    pub affected: Vec<String>,
    pub next_uid: Option<String>,
    pub unambiguous_insertion: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ManagedChangeKind {
    Insert,
    Delete,
    Replace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictReview {
    pub lines: Vec<DiffLine>,
    pub outside_changed: bool,
    pub managed_changes: Vec<ManagedChange>,
    pub ambiguous: bool,
}

pub fn diff(before: &[u8], after: &[u8]) -> Result<Vec<DiffLine>, CompileError> {
    let before = decode(before)?;
    let after = decode(after)?;
    Ok(TextDiff::from_lines(before, after)
        .iter_all_changes()
        .map(|change| DiffLine {
            kind: match change.tag() {
                ChangeTag::Equal => LineKind::Equal,
                ChangeTag::Delete => LineKind::Removed,
                ChangeTag::Insert => LineKind::Added,
            },
            old_line: change.old_index().map(|idx| idx + 1),
            new_line: change.new_index().map(|idx| idx + 1),
            text: change.value().to_owned(),
        })
        .collect())
}

/// Compare just the rule text without changing the bytes used for writes or snapshots.
pub(crate) fn rule_diff(before: &[u8], after: &[u8]) -> Result<Vec<DiffLine>, CompileError> {
    let before = rule_text(decode(before)?);
    let after = rule_text(decode(after)?);
    diff(before.as_bytes(), after.as_bytes())
}

fn rule_text(text: &str) -> Cow<'_, str> {
    let (bom, body) = text
        .strip_prefix('\u{feff}')
        .map_or(("", text), |body| ("\u{feff}", body));
    if !body.split_inclusive('\n').any(is_legacy_marker) {
        return Cow::Borrowed(text);
    }
    let mut clean = String::with_capacity(text.len());
    clean.push_str(bom);
    for line in body
        .split_inclusive('\n')
        .filter(|line| !is_legacy_marker(line))
    {
        clean.push_str(line);
    }
    Cow::Owned(clean)
}

pub fn review(
    before: &[u8],
    after: &[u8],
    sections: &[ManagedSection],
) -> Result<ConflictReview, CompileError> {
    review_with_ranges(before, after, sections, None, None)
}

pub(crate) fn review_with_ranges(
    before: &[u8],
    after: &[u8],
    sections: &[ManagedSection],
    old_range: Option<ManagedRange>,
    new_range: Option<ManagedRange>,
) -> Result<ConflictReview, CompileError> {
    let lines = rule_diff(before, after)?;
    let original = file_block(before, old_range)?;
    let observed = file_block(after, new_range)?;
    let old_raw = decode(original.as_ref().map_or(&[][..], |block| block.body))?;
    let new_raw = decode(observed.as_ref().map_or(&[][..], |block| block.body))?;
    let outside = |bytes: &[u8], block: Option<&crate::compiler::ManagedBlock<'_>>| {
        if let Some(block) = block {
            [block.before, block.after].concat()
        } else {
            bytes.to_vec()
        }
    };
    let outside_changed = outside(before, original.as_ref()) != outside(after, observed.as_ref());
    let (old, old_ids) = managed_text(old_raw);
    let (new, new_ids) = managed_text(new_raw);
    let markers_match = old_ids == new_ids
        && (old != new || old_raw == new_raw)
        && (old_ids.is_empty()
            || !TextDiff::from_lines(old_raw, new_raw)
                .iter_all_changes()
                .any(|line| {
                    line.tag() != ChangeTag::Equal && piece_marker_id(line.value()).is_some()
                }));
    let lengths = markers_match
        .then(|| locate_sections(&old, sections))
        .flatten();
    let delta = TextDiff::from_lines(&old, &new);
    let mut managed_changes = Vec::new();
    for operation in delta
        .ops()
        .iter()
        .filter(|operation| operation.tag() != DiffTag::Equal)
    {
        let range = operation.old_range();
        let is_insert = operation.tag() == DiffTag::Insert;
        let affected = lengths.as_ref().map_or_else(Vec::new, |parts| {
            parts
                .iter()
                .filter(|(_, begin, end)| {
                    if is_insert {
                        *begin < range.start && range.start < *end
                    } else {
                        *begin < range.end && range.start < *end
                    }
                })
                .map(|(uid, _, _)| uid.clone())
                .collect()
        });
        let unique = is_insert
            && !sections.is_empty()
            && lengths.is_some()
            && affected.is_empty()
            && original.is_some()
            && observed.is_some();
        let next_uid = lengths
            .as_ref()
            .and_then(|parts| parts.iter().find(|(_, begin, _)| *begin >= range.start))
            .map(|(uid, _, _)| uid.clone());
        managed_changes.push(ManagedChange {
            kind: match operation.tag() {
                DiffTag::Insert => ManagedChangeKind::Insert,
                DiffTag::Delete => ManagedChangeKind::Delete,
                DiffTag::Replace => ManagedChangeKind::Replace,
                DiffTag::Equal => unreachable!(),
            },
            old_lines: delta.old_slices()[range]
                .iter()
                .map(|line| (*line).to_owned())
                .collect(),
            new_lines: delta.new_slices()[operation.new_range()]
                .iter()
                .map(|line| (*line).to_owned())
                .collect(),
            affected,
            next_uid,
            unambiguous_insertion: unique,
        });
    }
    let ambiguous = !markers_match
        || original.is_some() != observed.is_some()
        || managed_changes
            .iter()
            .any(|change| !change.unambiguous_insertion);
    Ok(ConflictReview {
        lines,
        outside_changed,
        managed_changes,
        ambiguous,
    })
}

fn managed_text(text: &str) -> (String, Vec<(bool, &str)>) {
    let mut body = String::with_capacity(text.len());
    let mut ids = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(uid) = piece_marker_id(line) {
            ids.push(uid);
        } else {
            body.push_str(line);
        }
    }
    (body, ids)
}

fn locate_sections(text: &str, sections: &[ManagedSection]) -> Option<Vec<(String, usize, usize)>> {
    let text = text.replace("\r\n", "\n");
    let normalized: Vec<_> = sections
        .iter()
        .map(|section| section.text.trim_end_matches('\n'))
        .collect();
    let mut expected = normalized.join("\n\n");
    if !expected.is_empty() {
        expected.push('\n');
    }
    if expected != text {
        return None;
    }
    let mut position = 0;
    Some(
        sections
            .iter()
            .zip(normalized)
            .map(|(section, body)| {
                let start = position;
                let end = start + body.lines().count();
                position = end + 1;
                (section.uid.clone(), start, end)
            })
            .collect(),
    )
}

fn decode(value: &[u8]) -> Result<&str, CompileError> {
    std::str::from_utf8(value).map_err(|_| CompileError::InvalidUtf8)
}
