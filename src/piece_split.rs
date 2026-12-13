//! Split a draft without changing any external instruction file.

use crate::{
    compiler::validate_piece_body,
    model::{BoardItem, Piece, StoreError, Workspace, fresh_id},
    patches::PatchBoard,
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(crate) enum SplitLocation {
    Shared { piece_id: String },
    Private { board: PatchBoard, uid: String },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SplitResult {
    pub selection: [String; 2],
}

pub(crate) fn split(
    workspace: &mut Workspace,
    location: SplitLocation,
    offset: usize,
    titles: [String; 2],
) -> Result<SplitResult, StoreError> {
    match location {
        SplitLocation::Shared { piece_id } => {
            let original = workspace
                .pieces
                .get(&piece_id)
                .ok_or(StoreError::Invalid("unknown shared piece"))?;
            let [left, right] = split_piece(original, offset, titles)?;
            let ids = [&left.id, &right.id];
            replace_shared(&mut workspace.global_items, &piece_id, ids);
            for state in workspace.agent_states.values_mut() {
                replace_shared(&mut state.items, &piece_id, ids);
                if state.muted_global_piece_ids.remove(&piece_id) {
                    state.muted_global_piece_ids.extend(ids.map(String::clone));
                }
            }
            for project in workspace.projects.values_mut() {
                replace_shared(&mut project.items, &piece_id, ids);
            }
            if let Some(source) = workspace.imported_sources.remove(&piece_id) {
                workspace
                    .imported_sources
                    .insert(left.id.clone(), source.clone());
                workspace.imported_sources.insert(right.id.clone(), source);
            }
            if workspace.model_patches.patches.contains_key(&piece_id) {
                let lineage = workspace.model_patches.for_pieces(|id| id == piece_id);
                for id in ids {
                    workspace
                        .model_patches
                        .copy_guard_from(&lineage, &piece_id, id)?;
                }
                workspace.model_patches.patches.remove(&piece_id);
                workspace
                    .model_patches
                    .reviews
                    .retain(|_, review| review.piece_id != piece_id);
            }
            workspace.pieces.remove(&piece_id);
            let selection = ids.map(|id| format!("lib:{id}"));
            workspace.pieces.insert(left.id.clone(), left);
            workspace.pieces.insert(right.id.clone(), right);
            Ok(SplitResult { selection })
        }
        SplitLocation::Private { board, uid } => {
            let items = match board {
                PatchBoard::Global => &mut workspace.global_items,
                PatchBoard::Agent { id } => {
                    &mut workspace
                        .agent_states
                        .get_mut(&id)
                        .ok_or(StoreError::UnknownTarget)?
                        .items
                }
                PatchBoard::Project { id } => {
                    &mut workspace
                        .projects
                        .get_mut(&id)
                        .ok_or(StoreError::UnknownTarget)?
                        .items
                }
            };
            let index = items
                .iter()
                .position(|item| item.uid == uid && item.priv_piece.is_some())
                .ok_or(StoreError::Invalid("unknown private piece"))?;
            let original = &items[index];
            let parts = split_piece(
                original.priv_piece.as_ref().expect("private item"),
                offset,
                titles,
            )?;
            let selection = parts.each_ref().map(|piece| format!("split-{}", piece.id));
            let parts = parts.map(|piece| BoardItem {
                uid: format!("split-{}", piece.id),
                enabled: original.enabled,
                piece_id: None,
                priv_piece: Some(piece),
            });
            items.splice(index..=index, parts);
            Ok(SplitResult { selection })
        }
    }
}

fn split_piece(
    original: &Piece,
    offset: usize,
    [a, b]: [String; 2],
) -> Result<[Piece; 2], StoreError> {
    let Some((left, right)) = original.body.split_at_checked(offset) else {
        return Err(StoreError::Invalid("invalid split boundary"));
    };
    if [left, right]
        .iter()
        .any(|part| part.trim().is_empty() || validate_piece_body(part).is_err())
        || a.trim().is_empty()
        || b.trim().is_empty()
    {
        return Err(StoreError::Invalid(
            "both new pieces need titles and valid content",
        ));
    }
    Ok([
        Piece {
            id: fresh_id()?,
            layer: original.layer,
            title: a.trim().to_owned(),
            body: left.to_owned(),
        },
        Piece {
            id: fresh_id()?,
            layer: original.layer,
            title: b.trim().to_owned(),
            body: right.to_owned(),
        },
    ])
}

fn replace_shared(items: &mut Vec<BoardItem>, original: &str, replacement: [&String; 2]) {
    if let Some(index) = items
        .iter()
        .position(|item| item.piece_id.as_deref() == Some(original))
    {
        let enabled = items[index].enabled;
        let parts = replacement.map(|id| BoardItem {
            uid: format!("split-{id}"),
            enabled,
            piece_id: Some(id.clone()),
            priv_piece: None,
        });
        items.splice(index..=index, parts);
    }
}
