//! Repository discovery and byte-preserving management of local Git exclusions.

use crate::fs_guard::{ApprovedRoot, AuthorizedPath};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Output},
};

const BEGIN: &[u8] = b"# atelier-prompt-manager:start";
const END: &[u8] = b"# atelier-prompt-manager:end";
const OWNER: &str = "# atelier-target ";
const ADDED_BOUNDARY: &str = "# atelier-original-no-eol";

#[derive(Debug)]
pub enum GitError {
    Io(io::Error),
    Discovery,
    Unavailable,
    Tracked,
    InvalidExclude,
    NotIgnored,
}
impl From<io::Error> for GitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            other => write!(f, "{other:?}"),
        }
    }
}
impl std::error::Error for GitError {}

#[derive(Debug)]
pub struct GitExclude {
    project: ApprovedRoot,
    root: PathBuf,
    common: ApprovedRoot,
    pathspec: String,
}

impl GitExclude {
    pub fn discover(
        project: &ApprovedRoot,
        target: &AuthorizedPath,
    ) -> Result<Option<Self>, GitError> {
        let output = git(project.path(), &["rev-parse", "--show-toplevel"]);
        let no_marker = || {
            project.path().ancestors().all(|parent| {
            matches!(fs::symlink_metadata(parent.join(".git")), Err(error) if error.kind() == io::ErrorKind::NotFound)
        })
        };
        let output = match output {
            Ok(output) if output.status.success() => output,
            Ok(output)
                if no_marker() && output.stderr.starts_with(b"fatal: not a git repository") =>
            {
                return Ok(None);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && no_marker() => {
                return Ok(None);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(GitError::Unavailable);
            }
            _ => return Err(GitError::Discovery),
        };
        let root = ApprovedRoot::approve(&git_path(&output.stdout)?)?;
        if !project.path().starts_with(root.path()) || !target.path().starts_with(project.path()) {
            return Err(GitError::Discovery);
        }
        let common = ApprovedRoot::approve(&git_path(&required_git(
            project.path(),
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?)?)?;
        let git_dir = ApprovedRoot::approve(&git_path(&required_git(
            project.path(),
            &["rev-parse", "--absolute-git-dir"],
        )?)?)?;
        verify_metadata(&root, &git_dir, &common)?;
        let reported = git_path(&required_git(
            project.path(),
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "info/exclude",
            ],
        )?)?;
        let relative = Path::new("info/exclude");
        let exclude = common.authorize(relative)?;
        let reported_parent = ApprovedRoot::approve(reported.parent().ok_or(GitError::Discovery)?)?;
        if !reported_parent
            .authorize(Path::new(reported.file_name().ok_or(GitError::Discovery)?))?
            .aliases(&exclude)
        {
            return Err(GitError::Discovery);
        }
        let pathspec = target
            .canonical_path()
            .strip_prefix(root.path())
            .map_err(|_| GitError::Discovery)?
            .to_str()
            .ok_or(GitError::Discovery)?
            .replace('\\', "/");
        if pathspec.contains(['\n', '\r', '\0']) {
            return Err(GitError::InvalidExclude);
        }
        let guard = Self {
            project: project.clone(),
            root: root.path().to_owned(),
            common,
            pathspec,
        };
        guard.assert_untracked()?;
        Ok(Some(guard))
    }

    pub fn assert_untracked(&self) -> Result<(), GitError> {
        // Recheck the authorized project before asking Git about filesystem paths.
        if ApprovedRoot::approve(self.project.path())? != self.project {
            return Err(GitError::Discovery);
        }
        let mode = if cfg!(windows) {
            ":(top,literal,icase)"
        } else {
            ":(top,literal)"
        };
        let literal = format!("{mode}{}", self.pathspec);
        if !required_git(&self.root, &["ls-files", "-z", "--", &literal])?.is_empty() {
            return Err(GitError::Tracked);
        }
        Ok(())
    }

    pub fn exclude_path(&self) -> PathBuf {
        self.common.path().join("info/exclude")
    }

    pub fn assert_ignored(&self) -> Result<(), GitError> {
        self.assert_untracked()?;
        if git(&self.root, &["check-ignore", "-q", "--", &self.pathspec])?
            .status
            .success()
        {
            Ok(())
        } else {
            Err(GitError::NotIgnored)
        }
    }

    pub fn protect(&self, target_id: &str) -> Result<(), GitError> {
        self.modify(target_id, true)
    }

    pub fn release(&self, target_id: &str) -> Result<(), GitError> {
        self.modify(target_id, false)
    }

    fn modify(&self, target_id: &str, add: bool) -> Result<(), GitError> {
        if target_id.len() != 32 || !target_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(GitError::InvalidExclude);
        }

        let info = ApprovedRoot::approve(&self.common.path().join("info"))?;
        let lock = info.authorize(Path::new("atelier-exclude.lock"))?;
        lock.revalidate_for_write()?;
        let handle = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock.path())?;
        handle.lock()?;
        if ApprovedRoot::approve(self.common.path())? != self.common {
            return Err(GitError::Discovery);
        }
        self.assert_untracked()?;

        let target = self.common.authorize(Path::new("info/exclude"))?;
        let original = read_exclude(&target)?;
        let original_bytes = original.as_deref().unwrap_or_default();
        let block = parse(original_bytes)?;
        let pattern = escape(&self.pathspec);
        let changed = update(block, target_id, &pattern, add)?;
        if changed != original_bytes {
            let parent = target.path().parent().ok_or(GitError::Discovery)?;
            let mut staged = tempfile::NamedTempFile::new_in(parent)?;
            staged.write_all(&changed)?;
            staged.as_file().sync_all()?;
            target.revalidate_for_write()?;
            if read_exclude(&target)? != original {
                return Err(GitError::InvalidExclude);
            }
            self.assert_untracked()?;
            crate::fs_guard::persist_staged(staged, &target)?;
        }
        if add {
            self.assert_ignored()?;
        }
        Ok(())
    }
}

fn read_exclude(target: &AuthorizedPath) -> Result<Option<Vec<u8>>, GitError> {
    let target = target.revalidate_for_write()?;
    if target.is_missing() {
        return Ok(None);
    }
    let bytes = fs::read(target.path())?;
    target.revalidate_for_write()?;
    Ok(Some(bytes))
}

fn verify_metadata(
    root: &ApprovedRoot,
    git_dir: &ApprovedRoot,
    common: &ApprovedRoot,
) -> Result<(), GitError> {
    if git_dir.path() == root.path().join(".git") && git_dir == common {
        return Ok(());
    }
    // A linked worktree's Git directory points back to this checkout.
    let checkout_marker = root.path().join(".git");
    if !checkout_marker.is_file() || root.authorize(Path::new(".git"))?.is_missing() {
        return Err(GitError::Discovery);
    }
    if git_dir.path().starts_with(common.path().join("worktrees")) && git_dir != common {
        let marker = git_dir.authorize(Path::new("gitdir"))?;
        let back = git_path(&fs::read(marker.path())?)?.canonicalize()?;
        if back == checkout_marker.canonicalize()? {
            return Ok(());
        }
    }
    // An initialized submodule stores its metadata under its superproject's Git directory.
    let superproject = required_git(
        root.path(),
        &["rev-parse", "--show-superproject-working-tree"],
    )?;
    if !superproject.is_empty() && git_dir == common {
        let superproject = ApprovedRoot::approve(&git_path(&superproject)?)?;
        let parent_git = ApprovedRoot::approve(&git_path(&required_git(
            superproject.path(),
            &["rev-parse", "--absolute-git-dir"],
        )?)?)?;
        if root.path().starts_with(superproject.path())
            && common.path().starts_with(parent_git.path().join("modules"))
        {
            return Ok(());
        }
    }
    Err(GitError::Discovery)
}

fn git(directory: &Path, args: &[&str]) -> io::Result<Output> {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(directory)
        .args(args)
        .output()
}

fn required_git(directory: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let output = git(directory, args)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(GitError::Discovery)
    }
}

fn git_path(bytes: &[u8]) -> Result<PathBuf, GitError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| GitError::Discovery)?
        .trim_end_matches(['\r', '\n']);
    if text.is_empty() || text.contains(['\n', '\r', '\0']) {
        return Err(GitError::Discovery);
    }
    let path = PathBuf::from(text);
    if !path.is_absolute() {
        return Err(GitError::Discovery);
    }
    Ok(path)
}

fn escape(path: &str) -> String {
    let mut pattern = String::from("/");
    for ch in path.chars() {
        if matches!(ch, '\\' | '[' | ']' | '!' | '#' | '*' | '?' | ' ') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern
}

type Entry = (String, String);
struct Block<'a> {
    before: &'a [u8],
    after: &'a [u8],
    entries: BTreeSet<Entry>,
    added_boundary: bool,
}

fn parse(bytes: &[u8]) -> Result<Block<'_>, GitError> {
    let mut pair = (None, None);
    let mut offset = 0;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        if content == BEGIN {
            if pair.0.replace((offset, offset + line.len())).is_some() {
                return Err(GitError::InvalidExclude);
            }
        } else if content == END
            && (pair.0.is_none() || pair.1.replace((offset, offset + line.len())).is_some())
        {
            return Err(GitError::InvalidExclude);
        }
        offset += line.len();
    }

    let (before, inside, after) = match pair {
        (None, None) => (bytes, &[][..], &[][..]),
        (Some((start, from)), Some((end, to))) => {
            (&bytes[..start], &bytes[from..end], &bytes[to..])
        }
        _ => return Err(GitError::InvalidExclude),
    };
    let lines = std::str::from_utf8(inside)
        .map_err(|_| GitError::InvalidExclude)?
        .lines();
    let mut lines = lines.peekable();
    let added_boundary = lines.next_if(|line| *line == ADDED_BOUNDARY).is_some();
    let mut entries = BTreeSet::new();
    while let Some(line) = lines.next() {
        // Older blocks held literal patterns without target IDs. Keep those entries.
        if line.starts_with('/') {
            entries.insert(("legacy".to_owned(), line.to_owned()));
            continue;
        }
        let id = line
            .strip_prefix(OWNER)
            .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or(GitError::InvalidExclude)?;
        let pattern = lines
            .next()
            .filter(|line| line.starts_with('/'))
            .ok_or(GitError::InvalidExclude)?;
        entries.insert((id.to_owned(), pattern.to_owned()));
    }
    Ok(Block {
        before,
        after,
        entries,
        added_boundary,
    })
}

fn update(mut block: Block<'_>, id: &str, pattern: &str, add: bool) -> Result<Vec<u8>, GitError> {
    let entry = (id.to_owned(), pattern.to_owned());
    if add {
        if block
            .entries
            .iter()
            .any(|(owner, existing)| owner == id && existing != pattern)
        {
            return Err(GitError::InvalidExclude);
        }
        block.entries.insert(entry);
    } else {
        block.entries.remove(&entry);
    }
    let mut bytes = block.before.to_vec();
    if !block.entries.is_empty() {
        let needs_boundary = !bytes.is_empty() && !bytes.ends_with(b"\n");
        if needs_boundary {
            bytes.push(b'\n');
        }
        bytes.extend_from_slice(BEGIN);
        bytes.push(b'\n');
        if needs_boundary || block.added_boundary {
            writeln!(bytes, "{ADDED_BOUNDARY}")?;
        }
        for (owner, pattern) in block.entries {
            if owner != "legacy" {
                writeln!(bytes, "{OWNER}{owner}")?;
            }
            writeln!(bytes, "{pattern}")?;
        }
        bytes.extend_from_slice(END);
        bytes.push(b'\n');
    } else if block.added_boundary && block.after.is_empty() && bytes.ends_with(b"\n") {
        bytes.pop();
    }
    bytes.extend_from_slice(block.after);
    Ok(bytes)
}
