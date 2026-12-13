//! Native project selection and scoped, fixed-name discovery.

use crate::{fs_guard::ApprovedRoot, snapshot::new_id};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    io,
    path::Path,
    time::{Duration, Instant},
};

const KNOWN: &[(&str, &str)] = &[
    ("AGENTS.md", "codex"),
    ("AGENTS.override.md", "codex"),
    ("CLAUDE.md", "claude"),
    ("CLAUDE.local.md", "claude"),
    (".cursor/rules", "cursor"),
    (".agents/rules", "antigravity"),
    (".windsurf/rules", "windsurf"),
    ("GEMINI.md", "gemini_cli"),
];

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectProbe {
    pub directory: std::path::PathBuf,
    pub proposed_name: String,
    pub candidates: Vec<&'static str>,
    pub git_marker_present: bool,
}

struct Grant {
    session: String,
    root: ApprovedRoot,
    expires: Instant,
    probed: bool,
}

#[derive(Default)]
pub struct ProbeGrants {
    pending: BTreeMap<String, Grant>,
}

impl ProbeGrants {
    #[cfg(windows)]
    pub fn pick(&mut self, session: &str) -> io::Result<Option<String>> {
        self.issue_for_selection(
            session,
            rfd::FileDialog::new().pick_folder().as_deref(),
            Duration::from_secs(120),
        )
    }

    pub fn issue_for_selection(
        &mut self,
        session: &str,
        selected: Option<&Path>,
        ttl: Duration,
    ) -> io::Result<Option<String>> {
        let Some(selected) = selected else {
            return Ok(None);
        };
        if session.is_empty() {
            return Err(denied());
        }
        let root = ApprovedRoot::approve(selected)?;
        let now = Instant::now();
        self.pending.retain(|_, grant| now < grant.expires);
        let ticket = new_id()?;
        self.pending.insert(
            ticket.clone(),
            Grant {
                session: session.to_owned(),
                root,
                expires: now + ttl,
                probed: false,
            },
        );
        Ok(Some(ticket))
    }

    pub fn probe(&mut self, session: &str, ticket: &str) -> io::Result<ProjectProbe> {
        let grant = self.valid_grant(session, ticket)?;
        if grant.probed {
            return Err(denied());
        }
        let probe = probe_registered(&grant.root)?;
        grant.probed = true;
        Ok(probe)
    }

    /// Resolve the exact selected root for the separate, explicit registration step.
    pub fn for_registration(&mut self, session: &str, ticket: &str) -> io::Result<ApprovedRoot> {
        let grant = self.valid_grant(session, ticket)?;
        if !grant.probed || ApprovedRoot::approve(grant.root.path())? != grant.root {
            return Err(denied());
        }
        let root = grant.root.clone();
        self.pending.remove(ticket);
        Ok(root)
    }

    fn valid_grant(&mut self, session: &str, ticket: &str) -> io::Result<&mut Grant> {
        let grant = self.pending.get_mut(ticket).ok_or_else(denied)?;
        if grant.session != session || Instant::now() >= grant.expires {
            return Err(denied());
        }
        Ok(grant)
    }
}

pub fn probe_registered(root: &ApprovedRoot) -> io::Result<ProjectProbe> {
    if ApprovedRoot::approve(root.path())? != *root {
        return Err(denied());
    }
    let mut candidates = Vec::new();
    for (relative, agent) in KNOWN {
        let path = Path::new(relative);
        let found = if relative.contains('/') {
            root.inspect_directory(path)?
        } else {
            !root.authorize(path)?.is_missing()
        };
        if found && !candidates.contains(agent) {
            candidates.push(*agent);
        }
    }
    let git_marker_present = match std::fs::symlink_metadata(root.path().join(".git")) {
        Ok(metadata) if metadata.is_dir() => root.inspect_directory(Path::new(".git"))?,
        Ok(_) => !root.authorize(Path::new(".git"))?.is_missing(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let proposed_name = root
        .path()
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Project".into());
    Ok(ProjectProbe {
        directory: root.path().to_owned(),
        proposed_name,
        candidates,
        git_marker_present,
    })
}

fn denied() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "invalid directory selection",
    )
}
