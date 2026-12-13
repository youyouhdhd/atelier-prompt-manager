//! Model-specific eligibility for shared prompts, independent of their board position.

use crate::model::{BoardItem, Piece, PieceLayer, Workspace};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelVersion {
    pub model: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchTarget {
    pub agent: String,
    pub model: String,
    pub version: String,
}

impl PatchTarget {
    fn for_model(agent: &str, model: &ModelVersion) -> Self {
        Self {
            agent: agent.to_owned(),
            model: model.model.clone(),
            version: model.version.clone(),
        }
    }

    fn valid(&self, workspace: &Workspace) -> bool {
        workspace.agent_configs.contains_key(&self.agent)
            && valid_label(&self.model)
            && valid_label(&self.version)
    }

    fn trim(&mut self) {
        self.agent = self.agent.trim().to_owned();
        self.model = self.model.trim().to_owned();
        self.version = self.version.trim().to_owned();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelPatch {
    pub enabled: bool,
    pub retired: bool,
    pub targets: BTreeSet<PatchTarget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Supports,
    Fixed,
    Revise,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReviewDecision {
    pub verdict: Verdict,
    pub note: String,
    pub at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchReview {
    pub piece_id: String,
    pub previous: ModelVersion,
    pub target: PatchTarget,
    pub pending: bool,
    pub history: Vec<ReviewDecision>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelPatches {
    pub models: BTreeMap<String, ModelVersion>,
    pub model_history: BTreeMap<String, BTreeSet<ModelVersion>>,
    pub patches: BTreeMap<String, ModelPatch>,
    pub reviews: BTreeMap<String, PatchReview>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exclusion {
    Off,
    Retired,
    ModelUnset,
    ModelMismatch,
    Pending,
    Fixed,
    Revise,
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum PatchChange {
    SetModel {
        agent: String,
        model: String,
        version: String,
    },
    Create {
        title: String,
        body: String,
        targets: Vec<PatchTarget>,
        board: Option<PatchBoard>,
    },
    Configure {
        piece_id: String,
        targets: Vec<PatchTarget>,
    },
    SetEnabled {
        piece_id: String,
        enabled: bool,
    },
    SetRetired {
        piece_id: String,
        retired: bool,
    },
    Review {
        review_id: String,
        verdict: Verdict,
        note: String,
    },
    Reopen {
        review_id: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum PatchBoard {
    Global,
    Agent { id: String },
    Project { id: String },
}

impl ModelPatches {
    pub(crate) fn validate(&self, workspace: &Workspace) -> Result<(), &'static str> {
        if self.models.iter().any(|(agent, model)| {
            !workspace.agent_configs.contains_key(agent)
                || !valid_label(&model.model)
                || !valid_label(&model.version)
        }) {
            return Err("invalid Agent model binding");
        }
        if self.model_history.iter().any(|(agent, models)| {
            !workspace.agent_configs.contains_key(agent)
                || models
                    .iter()
                    .any(|model| !valid_label(&model.model) || !valid_label(&model.version))
        }) {
            return Err("invalid Agent model history");
        }
        for (id, patch) in &self.patches {
            if !workspace.pieces.contains_key(id)
                || patch.targets.is_empty()
                || patch.targets.len() > 64
                || patch.targets.iter().any(|target| !target.valid(workspace))
            {
                return Err("invalid model patch or orphaned shared piece");
            }
        }
        let mut unique = BTreeSet::new();
        for review in self.reviews.values() {
            if !self.patches.contains_key(&review.piece_id)
                || !review.target.valid(workspace)
                || !valid_label(&review.previous.model)
                || !valid_label(&review.previous.version)
                || !unique.insert((&review.piece_id, &review.target))
                || (!review.pending && review.history.is_empty())
                || review.history.iter().any(|entry| !valid_note(&entry.note))
            {
                return Err("invalid model patch review");
            }
        }
        Ok(())
    }

    pub fn exclusion(&self, piece_id: &str, agent: &str) -> Option<Exclusion> {
        let patch = self.patches.get(piece_id)?;
        if patch.retired {
            return Some(Exclusion::Retired);
        }
        if !patch.enabled {
            return Some(Exclusion::Off);
        }
        let Some(model) = self.models.get(agent) else {
            return Some(Exclusion::ModelUnset);
        };
        let target = PatchTarget::for_model(agent, model);
        if let Some(review) = self
            .reviews
            .values()
            .find(|review| review.piece_id == piece_id && review.target == target)
        {
            if review.pending {
                return Some(Exclusion::Pending);
            }
            match review.history.last().map(|decision| decision.verdict) {
                Some(Verdict::Fixed) => return Some(Exclusion::Fixed),
                Some(Verdict::Revise) => return Some(Exclusion::Revise),
                _ => {}
            }
        }
        (!patch.targets.contains(&target)).then_some(Exclusion::ModelMismatch)
    }

    pub(crate) fn copy_guard_from(
        &mut self,
        source: &Self,
        from: &str,
        to: &str,
    ) -> std::io::Result<()> {
        let Some(patch) = source.patches.get(from).cloned() else {
            return Ok(());
        };
        let inherited: Vec<_> = source
            .reviews
            .values()
            .filter(|review| review.piece_id == from)
            .cloned()
            .collect();
        for mut review in inherited {
            review.piece_id = to.to_owned();
            self.reviews.insert(crate::snapshot::new_id()?, review);
        }
        self.patches.insert(to.to_owned(), patch);
        Ok(())
    }

    pub(crate) fn for_pieces(&self, contains: impl Fn(&str) -> bool) -> Self {
        let mut subset = self.clone();
        subset.patches.retain(|id, _| contains(id));
        subset
            .reviews
            .retain(|_, review| contains(&review.piece_id));
        subset
    }
}

impl Workspace {
    pub(crate) fn change_model_patch(
        &mut self,
        change: PatchChange,
    ) -> Result<(), crate::model::StoreError> {
        use crate::model::StoreError::Invalid;
        match change {
            PatchChange::SetModel {
                agent,
                model,
                version,
            } => {
                self.set_model(
                    agent,
                    ModelVersion {
                        model: model.trim().to_owned(),
                        version: version.trim().to_owned(),
                    },
                )?;
            }
            PatchChange::Create {
                title,
                body,
                targets,
                board,
            } => {
                let targets = self.normalize_targets(targets)?;
                if title.trim().is_empty() || body.trim().is_empty() {
                    return Err(Invalid("patch title and body are required"));
                }
                let id = crate::snapshot::new_id()?;
                let layer = match &board {
                    Some(PatchBoard::Agent { .. }) => PieceLayer::Agent,
                    Some(PatchBoard::Project { .. }) => PieceLayer::Project,
                    _ => PieceLayer::Global,
                };
                self.pieces.insert(
                    id.clone(),
                    Piece {
                        id: id.clone(),
                        layer,
                        title: title.trim().to_owned(),
                        body,
                    },
                );
                self.model_patches.patches.insert(
                    id.clone(),
                    ModelPatch {
                        enabled: true,
                        retired: false,
                        targets,
                    },
                );
                if let Some(board) = board {
                    let items = match board {
                        PatchBoard::Global => &mut self.global_items,
                        PatchBoard::Agent { id } => {
                            &mut self
                                .agent_states
                                .get_mut(&id)
                                .ok_or(Invalid("unknown Agent board"))?
                                .items
                        }
                        PatchBoard::Project { id } => {
                            &mut self
                                .projects
                                .get_mut(&id)
                                .ok_or(Invalid("unknown project board"))?
                                .items
                        }
                    };
                    items.push(BoardItem {
                        uid: crate::snapshot::new_id()?,
                        piece_id: Some(id),
                        enabled: true,
                        priv_piece: None,
                    });
                }
            }
            PatchChange::Configure { piece_id, targets } => {
                if !self.pieces.contains_key(&piece_id) {
                    return Err(Invalid("unknown shared piece"));
                }
                let targets = self.normalize_targets(targets)?;
                let patch = self
                    .model_patches
                    .patches
                    .entry(piece_id)
                    .or_insert_with(|| ModelPatch {
                        enabled: true,
                        retired: false,
                        targets: BTreeSet::new(),
                    });
                patch.targets = targets;
            }
            PatchChange::SetEnabled { piece_id, enabled } => {
                let patch = self
                    .model_patches
                    .patches
                    .get_mut(&piece_id)
                    .ok_or(Invalid("unknown model patch"))?;
                if patch.retired {
                    return Err(Invalid("restore the patch before changing its switch"));
                }
                patch.enabled = enabled;
            }
            PatchChange::SetRetired { piece_id, retired } => {
                let patch = self
                    .model_patches
                    .patches
                    .get_mut(&piece_id)
                    .ok_or(Invalid("unknown model patch"))?;
                patch.retired = retired;
            }
            PatchChange::Review {
                review_id,
                verdict,
                note,
            } => {
                let review = self
                    .model_patches
                    .reviews
                    .get_mut(&review_id)
                    .ok_or(Invalid("unknown review"))?;
                let note = note.trim();
                if !review.pending || !valid_note(note) {
                    return Err(Invalid("a pending review and its note are required"));
                }
                if verdict == Verdict::Supports {
                    self.model_patches
                        .patches
                        .get_mut(&review.piece_id)
                        .expect("validated patch")
                        .targets
                        .insert(review.target.clone());
                }
                let at_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                review.history.push(ReviewDecision {
                    verdict,
                    note: note.to_owned(),
                    at_ms,
                });
                review.pending = false;
            }
            PatchChange::Reopen { review_id } => {
                self.model_patches
                    .reviews
                    .get_mut(&review_id)
                    .ok_or(Invalid("unknown review"))?
                    .pending = true;
            }
        }
        Ok(())
    }

    fn normalize_targets(
        &self,
        mut input: Vec<PatchTarget>,
    ) -> Result<BTreeSet<PatchTarget>, crate::model::StoreError> {
        for target in &mut input {
            target.trim();
        }
        let targets: BTreeSet<_> = input.into_iter().collect();
        if targets.is_empty()
            || targets.len() > 64
            || targets.iter().any(|target| !target.valid(self))
        {
            return Err(crate::model::StoreError::Invalid(
                "at least one valid Agent/model/version is required",
            ));
        }
        Ok(targets)
    }

    fn set_model(
        &mut self,
        agent: String,
        next: ModelVersion,
    ) -> Result<(), crate::model::StoreError> {
        if !self
            .agent_configs
            .get(&agent)
            .is_some_and(|config| config.enabled)
            || !valid_label(&next.model)
            || !valid_label(&next.version)
        {
            return Err(crate::model::StoreError::Invalid(
                "invalid Agent, model or version",
            ));
        }
        let target = PatchTarget::for_model(&agent, &next);
        if let Some(previous) = self
            .model_patches
            .models
            .get(&agent)
            .cloned()
            .filter(|value| value != &next)
        {
            let seen = self
                .model_patches
                .model_history
                .entry(agent.clone())
                .or_default();
            seen.insert(previous.clone());
            let returning = seen.contains(&next);
            let active: Vec<_> = self
                .model_patches
                .patches
                .keys()
                .filter(|id| {
                    self.model_patches.exclusion(id, &agent).is_none()
                        && self.referenced_on_agent(id, &agent)
                        && !(returning && self.model_patches.patches[*id].targets.contains(&target))
                        && !self
                            .model_patches
                            .reviews
                            .values()
                            .any(|review| review.piece_id == **id && review.target == target)
                })
                .cloned()
                .collect();
            for piece_id in active {
                let id = crate::snapshot::new_id()?;
                self.model_patches.reviews.insert(
                    id,
                    PatchReview {
                        piece_id,
                        previous: previous.clone(),
                        target: target.clone(),
                        pending: true,
                        history: Vec::new(),
                    },
                );
            }
        }
        self.model_patches
            .model_history
            .entry(agent.clone())
            .or_default()
            .insert(next.clone());
        self.model_patches.models.insert(agent, next);
        Ok(())
    }

    fn referenced_on_agent(&self, id: &str, agent: &str) -> bool {
        if self
            .pieces
            .get(id)
            .is_none_or(|piece| piece.body.trim().is_empty())
        {
            return false;
        }
        let board = &self.agent_states[agent];
        let enabled = |items: &[BoardItem]| {
            items
                .iter()
                .any(|item| item.enabled && item.piece_id.as_deref() == Some(id))
        };
        (!board.paused
            && (enabled(&board.items)
                || (!board.muted_global_piece_ids.contains(id) && enabled(&self.global_items))))
            || self.projects.values().any(|project| {
                project.enabled_agents.contains(agent) && !project.paused && enabled(&project.items)
            })
    }
}

fn valid_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value.trim() == value
        && !value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '*' | '?'))
}

fn valid_note(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 16_384
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compiler::{self, FileAction, FileInput, Inclusion},
        model::WorkspaceStore,
        presets::initial_workspace,
        snapshot::Snapshots,
    };

    fn targets() -> Vec<PatchTarget> {
        vec![PatchTarget {
            agent: "codex".into(),
            model: "model-a".into(),
            version: "1".into(),
        }]
    }

    fn add(workspace: &mut Workspace, id: &str, body: &str) {
        workspace.pieces.insert(
            id.into(),
            Piece {
                id: id.into(),
                layer: PieceLayer::Global,
                title: id.into(),
                body: body.into(),
            },
        );
        workspace.global_items.push(BoardItem {
            uid: id.into(),
            enabled: true,
            piece_id: Some(id.into()),
            priv_piece: None,
        });
    }

    fn switch(workspace: &mut Workspace, version: &str) {
        workspace
            .change_model_patch(PatchChange::SetModel {
                agent: "codex".into(),
                model: "model-a".into(),
                version: version.into(),
            })
            .unwrap();
    }

    #[test]
    fn legacy_workspace_migrates_without_altering_ordinary_rule_bytes() {
        let mut old = initial_workspace(None, None, None);
        add(&mut old, "legacy", "old rules");
        let before = compiler::compile_user(&old, "codex", FileInput::default()).unwrap();
        let mut value = serde_json::to_value(old).unwrap();
        value["schemaVersion"] = 1.into();
        value.as_object_mut().unwrap().remove("modelPatches");
        let mut upgraded: Workspace = serde_json::from_value(value).unwrap();
        upgraded.validate().unwrap();
        assert_eq!(upgraded.schema_version, 2);
        assert_eq!(upgraded.model_patches, ModelPatches::default());
        let after = compiler::compile_user(&upgraded, "codex", FileInput::default()).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn review_is_scoped_and_reopening_preserves_prior_decisions() {
        let mut workspace = initial_workspace(None, None, None);
        add(&mut workspace, "patch", "guarded");
        let mut versions = targets();
        versions.push(PatchTarget {
            version: "2".into(),
            ..versions[0].clone()
        });
        workspace
            .change_model_patch(PatchChange::Configure {
                piece_id: "patch".into(),
                targets: versions,
            })
            .unwrap();
        switch(&mut workspace, "1");
        assert_eq!(workspace.model_patches.exclusion("patch", "codex"), None);
        switch(&mut workspace, "2");
        assert_eq!(
            workspace.model_patches.exclusion("patch", "codex"),
            Some(Exclusion::Pending)
        );
        let id = workspace
            .model_patches
            .reviews
            .keys()
            .next()
            .unwrap()
            .clone();
        workspace
            .change_model_patch(PatchChange::Review {
                review_id: id.clone(),
                verdict: Verdict::Fixed,
                note: "recorded".into(),
            })
            .unwrap();
        assert_eq!(
            workspace.model_patches.exclusion("patch", "codex"),
            Some(Exclusion::Fixed)
        );
        switch(&mut workspace, "1");
        assert_eq!(workspace.model_patches.exclusion("patch", "codex"), None);
        switch(&mut workspace, "2");
        workspace
            .change_model_patch(PatchChange::Reopen {
                review_id: id.clone(),
            })
            .unwrap();
        assert_eq!(
            workspace.model_patches.exclusion("patch", "codex"),
            Some(Exclusion::Pending)
        );
        let review = &workspace.model_patches.reviews[&id];
        assert!(review.pending);
        assert_eq!(review.history.len(), 1);
        workspace.validate().unwrap();
    }

    #[test]
    fn global_snapshot_restore_brings_back_text_without_unretiring_patch_copies() {
        let temp = tempfile::tempdir().unwrap();
        let mut workspace = initial_workspace(None, None, None);
        add(&mut workspace, "patch", "old guarded text");
        workspace
            .change_model_patch(PatchChange::Configure {
                piece_id: "patch".into(),
                targets: targets(),
            })
            .unwrap();
        switch(&mut workspace, "1");
        let mut store = WorkspaceStore::open(temp.path(), workspace).unwrap();
        let snapshots = Snapshots::new(temp.path());
        let baseline = snapshots.save_global(store.view().unwrap()).unwrap();
        store
            .update_registrations(|workspace, _| {
                workspace.pieces.get_mut("patch").unwrap().body = "new guarded text".into();
                workspace.change_model_patch(PatchChange::SetRetired {
                    piece_id: "patch".into(),
                    retired: true,
                })
            })
            .unwrap();
        snapshots.restore_global(&mut store, &baseline).unwrap();
        let current = store.view().unwrap();
        let original = current.global_items[0].piece_id.as_deref().unwrap();
        assert_ne!(original, "patch");
        assert_eq!(current.pieces[original].body, "old guarded text");
        assert_eq!(
            current.model_patches.exclusion(original, "codex"),
            Some(Exclusion::Retired)
        );
        let result = compiler::compile_user(current, "codex", FileInput::default()).unwrap();
        assert!(matches!(result.action, FileAction::Unchanged));
        assert_eq!(result.segs[0].inclusion, Inclusion::PatchRetired);
    }
}
