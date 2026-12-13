//! Local filesystem identity and explicit path authorization.

use serde::{Deserialize, Serialize};
use std::{
    fs::{self, Metadata},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    volume: u64,
    file: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedRoot {
    path: PathBuf,
    identity: FileIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizedPath {
    root: ApprovedRoot,
    relative: PathBuf,
    path: PathBuf,
    canonical_target: PathBuf,
    parent_chain: Vec<(PathBuf, FileIdentity)>,
    identity: Option<FileIdentity>,
    links: u64,
}

impl ApprovedRoot {
    /// Call after an explicit local selection; a candidate path alone conveys no authority.
    pub fn approve(path: &Path) -> io::Result<Self> {
        validate_absolute(path)?;
        let (existing, metadata) = walk_existing(path)?;
        if existing != path || !metadata.is_dir() {
            return Err(invalid("approved directory must exist"));
        }
        let canonical = existing.canonicalize()?;
        let (resolved, canonical_metadata) = walk_existing(&canonical)?;
        let identity = identity(&existing, &metadata)?.0;
        if resolved != canonical || identity != self::identity(&resolved, &canonical_metadata)?.0 {
            return Err(denied("approved directory changed during inspection"));
        }
        Ok(Self {
            path: canonical,
            identity,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn discover_directory(path: &Path) -> io::Result<Option<Self>> {
        validate_absolute(path)?;
        let (existing, metadata) = walk_existing(path)?;
        if existing != path || !metadata.is_dir() {
            return Ok(None);
        }
        Self::approve(path).map(Some)
    }

    pub(crate) fn inspect_directory(&self, relative: &Path) -> io::Result<bool> {
        if ApprovedRoot::approve(&self.path)? != *self {
            return Err(denied("approved directory identity changed"));
        }
        validate_relative(relative)?;
        let path = self.path.join(relative);
        let (resolved, metadata) = walk_existing(&path)?;
        Ok(resolved == path && metadata.is_dir())
    }

    pub fn authorize(&self, relative: &Path) -> io::Result<AuthorizedPath> {
        validate_relative(relative)?;
        let (current_root, root_metadata) = walk_existing(&self.path)?;
        if current_root != self.path || identity(&current_root, &root_metadata)?.0 != self.identity
        {
            return Err(denied("approved directory identity changed"));
        }
        let path = self.path.join(relative);
        let (existing, metadata) = walk_existing(&path)?;
        let exists = existing == path;
        if exists && !metadata.is_file() || !exists && !metadata.is_dir() {
            return Err(denied("target must be a regular file"));
        }

        let (file_id, links) = if exists {
            let (id, count) = identity(&existing, &metadata)?;
            (Some(id), count)
        } else {
            (None, 0)
        };
        let canonical_existing = existing.canonicalize()?;
        if !canonical_existing
            .ancestors()
            .any(|parent| same_path(parent, &self.path))
        {
            return Err(denied("resolved target is outside the approved directory"));
        }
        let remaining = path
            .strip_prefix(&existing)
            .map_err(|_| denied("resolved path prefix changed"))?;
        let canonical_target = if remaining.as_os_str().is_empty() {
            canonical_existing
        } else {
            canonical_existing.join(remaining)
        };
        let existing_parent = if exists {
            existing
                .parent()
                .expect("validated target has a parent")
                .to_path_buf()
        } else {
            existing
        };
        let mut parent_chain = Vec::new();
        for parent in existing_parent.ancestors() {
            parent_chain.push((
                parent.to_path_buf(),
                identity(parent, &fs::symlink_metadata(parent)?)?.0,
            ));
            if parent == self.path {
                break;
            }
        }

        Ok(AuthorizedPath {
            root: self.clone(),
            relative: relative.to_path_buf(),
            path,
            canonical_target,
            parent_chain,
            identity: file_id,
            links,
        })
    }
}

impl AuthorizedPath {
    pub(crate) fn discover_file(path: &Path) -> io::Result<Option<Self>> {
        validate_absolute(path)?;
        let (existing, _) = walk_existing(path)?;
        if existing != path {
            return Ok(None);
        }
        let parent = path.parent().ok_or_else(|| invalid("missing parent"))?;
        let name = path
            .file_name()
            .ok_or_else(|| invalid("missing filename"))?;
        ApprovedRoot::approve(parent)?
            .authorize(Path::new(name))
            .map(Some)
    }

    pub(crate) fn canonical_path(&self) -> &Path {
        &self.canonical_target
    }

    pub(crate) fn file_identity(&self) -> Option<&FileIdentity> {
        self.identity.as_ref()
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn root(&self) -> &ApprovedRoot {
        &self.root
    }

    pub fn is_missing(&self) -> bool {
        self.identity.is_none()
    }

    pub fn is_read_only(&self) -> bool {
        self.links > 1
    }

    pub fn aliases(&self, other: &Self) -> bool {
        same_path(&self.canonical_target, &other.canonical_target)
            || self
                .identity
                .as_ref()
                .is_some_and(|identity| Some(identity) == other.identity.as_ref())
    }

    /// A replacement or a changed parent requires freshly confirmed identity.
    pub fn revalidate(&self) -> io::Result<Self> {
        let now = self.root.authorize(&self.relative)?;
        if &now != self {
            return Err(denied("file or parent identity changed"));
        }
        Ok(now)
    }

    pub fn revalidate_for_write(&self) -> io::Result<Self> {
        let current = self.revalidate()?;
        if current.is_read_only() {
            return Err(denied("hard-linked targets are read-only"));
        }
        Ok(current)
    }

    pub(crate) fn reauthorize(&self) -> io::Result<Self> {
        self.root.authorize(&self.relative)
    }

    pub(crate) fn read_guarded(&self) -> io::Result<Option<Vec<u8>>> {
        self.revalidate()?;
        let contents = if self.is_missing() {
            None
        } else {
            Some(fs::read(self.path())?)
        };
        self.revalidate()?;
        Ok(contents)
    }

    pub(crate) fn read_guarded_limited(&self, limit: usize) -> io::Result<Vec<u8>> {
        self.revalidate()?;
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(&self.path)?;
        #[cfg(windows)]
        let (observed, links) = windows_identity(&file)?;
        #[cfg(unix)]
        let (observed, links) = identity(&self.path, &file.metadata()?)?;
        if self.identity.as_ref() != Some(&observed) || self.links != links {
            return Err(denied("opened file identity changed"));
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        self.revalidate()?;
        if bytes.len() > limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(bytes)
    }

    pub(crate) fn inspect_same_parents(&self) -> io::Result<Self> {
        let observed = self.reauthorize()?;
        if !observed.parent_chain.starts_with(&self.parent_chain)
            && !self
                .parent_chain
                .iter()
                .all(|entry| observed.parent_chain.contains(entry))
        {
            return Err(denied("registered parent directory identity changed"));
        }
        Ok(observed)
    }

    pub(crate) fn ensure_parent(&self) -> io::Result<Self> {
        self.revalidate_for_write()?;
        let mut directory = self.root.path().to_owned();
        let relative = self
            .relative
            .parent()
            .ok_or_else(|| invalid("missing target parent"))?;
        for component in relative.components() {
            directory.push(component);
            let (existing, metadata) = walk_existing(&directory)?;
            if existing == directory {
                if !metadata.is_dir() {
                    return Err(denied("target parent is not a directory"));
                }
            } else {
                fs::create_dir(&directory)?;
            }
        }
        self.inspect_same_parents()
    }

    pub(crate) fn sibling(&self, name: &str) -> io::Result<Self> {
        self.root.authorize(&self.relative.with_file_name(name))
    }
}

pub(crate) fn persist_staged(
    staged: tempfile::NamedTempFile,
    target: &AuthorizedPath,
) -> io::Result<()> {
    target.revalidate_for_write()?;
    if target.is_missing() {
        return staged
            .persist_noclobber(target.path())
            .map(|_| ())
            .map_err(|error| error.error);
    }
    let current = fs::metadata(target.path())?;
    if current.permissions().readonly() {
        return Err(denied("target is read-only"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;
        let target_name: Vec<u16> = target.path().as_os_str().encode_wide().chain([0]).collect();
        let temp_name: Vec<u16> = staged.path().as_os_str().encode_wide().chain([0]).collect();
        let (handle, path) = staged.into_parts();
        drop(handle);
        target.revalidate_for_write()?;
        // Both pointers are live NUL-terminated local paths. ReplaceFileW preserves the target's ACL.
        if unsafe {
            ReplaceFileW(
                target_name.as_ptr(),
                temp_name.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        drop(path);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        staged.as_file().set_permissions(current.permissions())?;
        staged.as_file().sync_all()?;
        target.revalidate_for_write()?;
        staged
            .persist(target.path())
            .map(|_| ())
            .map_err(|error| error.error)
    }
}

fn validate_absolute(path: &Path) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(invalid("expected an absolute local path"));
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(denied("only local drive paths are supported"));
    }
    for part in path.components() {
        match part {
            Component::Normal(name) => validate_name(name)?,
            Component::ParentDir | Component::CurDir => {
                return Err(denied("ambiguous path component"));
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn validate_relative(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty file path"));
    }
    for part in path.components() {
        match part {
            Component::Normal(name) => validate_name(name)?,
            _ => {
                return Err(denied(
                    "target must be strictly relative to its approved directory",
                ));
            }
        }
    }
    Ok(())
}

fn validate_name(name: &std::ffi::OsStr) -> io::Result<()> {
    let name = name
        .to_str()
        .ok_or_else(|| invalid("expected a Unicode file name"))?;
    if name.contains('\0') {
        return Err(invalid("file name contains NUL"));
    }
    #[cfg(windows)]
    {
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let serial = ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|digit| {
                ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&digit)
            })
        });
        if name.ends_with(['.', ' '])
            || name.contains([':', '*', '?', '"', '<', '>', '|'])
            || name.chars().any(|ch| ch.is_control())
            || serial
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
        {
            return Err(denied("ambiguous Windows file name"));
        }
    }
    Ok(())
}

fn walk_existing(path: &Path) -> io::Result<(PathBuf, Metadata)> {
    let mut inspected = PathBuf::new();
    let mut last_directory = None;
    for part in path.components() {
        inspected.push(part.as_os_str());
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&inspected) {
            Ok(metadata) if is_redirect(&metadata) => {
                return Err(denied("links and junctions cannot be used as targets"));
            }
            Ok(metadata) if metadata.is_dir() => {
                last_directory = Some((inspected.clone(), metadata))
            }
            Ok(metadata) if inspected == path => return Ok((inspected, metadata)),
            Ok(_) => return Err(denied("path parent is not a directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return last_directory.ok_or(error);
            }
            Err(error) => return Err(error),
        }
    }
    last_directory.ok_or_else(|| invalid("no existing parent directory"))
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    return left.to_string_lossy().to_uppercase() == right.to_string_lossy().to_uppercase();
    #[cfg(not(windows))]
    return left == right;
}

#[cfg(windows)]
fn is_redirect(metadata: &Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_redirect(metadata: &Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
fn identity(path: &Path, _: &Metadata) -> io::Result<(FileIdentity, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let handle = fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    windows_identity(&handle)
}

#[cfg(windows)]
fn windows_identity(handle: &fs::File) -> io::Result<(FileIdentity, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // The handle stays alive for the call, and info owns writable storage for the result.
    if unsafe { GetFileInformationByHandle(handle.as_raw_handle().cast(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(denied("target changed to a reparse point"));
    }
    Ok((
        FileIdentity {
            volume: info.dwVolumeSerialNumber.into(),
            file: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        },
        info.nNumberOfLinks.into(),
    ))
}

#[cfg(unix)]
fn identity(_: &Path, metadata: &Metadata) -> io::Result<(FileIdentity, u64)> {
    use std::os::unix::fs::MetadataExt;
    Ok((
        FileIdentity {
            volume: metadata.dev(),
            file: metadata.ino(),
        },
        metadata.nlink(),
    ))
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
