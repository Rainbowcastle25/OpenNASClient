use std::{
    ffi::OsStr,
    fs,
    io::{self, ErrorKind},
    path::{Component, Path, PathBuf},
};

use cap_fs_ext::{DirExt, FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use opennas_core::{PathSegment, RemotePath};
use time::OffsetDateTime;

use crate::BackupError;

pub(crate) const CHUNK_SIZE: usize = 256 * 1024;

#[derive(Debug)]
pub(crate) struct LocalSource {
    root: PathBuf,
    relative: PathBuf,
}

impl LocalSource {
    pub(crate) fn new(root: &Path, relative: PathBuf) -> Result<Self, BackupError> {
        let root = std::path::absolute(root)?;
        // Keep the selected root. A symlink swapped into it later must not
        // retarget the durable source ID.
        open_root(&root)?;
        if root.to_str().is_none() || relative.to_str().is_none() {
            return Err(BackupError::Local(ErrorKind::InvalidInput));
        }
        relative_segments(&relative)?;
        let relative = relative.components().collect();
        Ok(Self { root, relative })
    }

    pub(crate) fn from_id(id: &str) -> Result<Self, BackupError> {
        // A NUL cannot occur in a filesystem path, including on Windows.
        let (root, relative) = id.split_once('\0').ok_or(BackupError::InvalidRecord)?;
        Ok(Self {
            root: root.into(),
            relative: relative.into(),
        })
    }

    pub(crate) fn id(&self) -> Result<String, BackupError> {
        let root = self.root.to_str().ok_or(BackupError::InvalidRecord)?;
        let relative = self.relative.to_str().ok_or(BackupError::InvalidRecord)?;
        Ok(format!("{root}\0{relative}"))
    }

    pub(crate) fn remote_path(&self, device: &PathSegment) -> Result<RemotePath, BackupError> {
        let mut path = RemotePath::parse(&format!("{device}/Files"))?;
        for part in relative_segments(&self.relative)? {
            path = path.join(&part)?;
        }
        Ok(path)
    }

    pub(crate) fn open(&self) -> Result<(fs::File, SourceFacts), BackupError> {
        relative_segments(&self.relative)?;
        let dir = open_root(&self.root)?;
        let (dir, name) = parent_and_name(dir, &self.relative, false)?;
        let file = open_regular(&dir, &name)?.into_std();
        let canonical_root = self.root.canonicalize()?;
        if !self
            .root
            .join(&self.relative)
            .canonicalize()?
            .starts_with(canonical_root)
        {
            return Err(BackupError::Local(ErrorKind::InvalidInput));
        }
        let facts = SourceFacts::read(&file)?;
        Ok((file, facts))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SourceFacts {
    pub(crate) size: u64,
    pub(crate) mtime: OffsetDateTime,
}

impl SourceFacts {
    pub(crate) fn read(file: &fs::File) -> Result<Self, BackupError> {
        let metadata = file.metadata()?;
        Ok(Self {
            size: metadata.len(),
            mtime: metadata.modified()?.into(),
        })
    }
}

fn relative_segments(path: &Path) -> Result<Vec<PathSegment>, BackupError> {
    let parts = path
        .components()
        .map(|part| {
            let Component::Normal(part) = part else {
                return Err(BackupError::Local(ErrorKind::InvalidInput));
            };
            Ok(PathSegment::parse(
                part.to_str()
                    .ok_or(BackupError::Local(ErrorKind::InvalidInput))?,
            )?)
        })
        .collect::<Result<Vec<_>, _>>()?;
    if parts.is_empty() {
        return Err(BackupError::Local(ErrorKind::InvalidInput));
    }
    Ok(parts)
}

pub(crate) fn open_root(path: &Path) -> io::Result<Dir> {
    if !path.is_absolute() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut components = path.components().peekable();
    let mut anchor = PathBuf::new();
    while let Some(part @ (Component::Prefix(_) | Component::RootDir)) = components.peek().copied()
    {
        anchor.push(part.as_os_str());
        components.next();
    }
    let mut dir = Dir::open_ambient_dir(anchor, ambient_authority())?;
    for part in components {
        let Component::Normal(name) = part else {
            return Err(ErrorKind::InvalidInput.into());
        };
        dir = open_directory(&dir, name, false)?;
    }
    Ok(dir)
}

pub(crate) fn parent_and_name(
    mut dir: Dir,
    relative: &Path,
    create: bool,
) -> io::Result<(Dir, PathBuf)> {
    let mut parts = relative.components().peekable();
    while let Some(Component::Normal(name)) = parts.next() {
        if parts.peek().is_none() {
            return Ok((dir, PathBuf::from(name)));
        }
        dir = open_directory(&dir, name, create)?;
    }
    Err(ErrorKind::InvalidInput.into())
}

fn open_directory(dir: &Dir, name: &OsStr, create: bool) -> io::Result<Dir> {
    let metadata = dir.symlink_metadata(name);
    match metadata {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(ErrorKind::InvalidInput.into()),
        Err(error) if create && error.kind() == ErrorKind::NotFound => match dir.create_dir(name) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        },
        Err(error) => return Err(error),
    }
    // The open itself refuses a symlink swapped in after symlink_metadata.
    dir.open_dir_nofollow(name)
}

pub(crate) fn open_regular(dir: &Dir, name: &Path) -> io::Result<cap_std::fs::File> {
    if !dir.symlink_metadata(name)?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let file = dir.open_with(
        name,
        OpenOptions::new().read(true).follow(FollowSymlinks::No),
    )?;
    if !file.metadata()?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(file)
}
