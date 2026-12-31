//! Bounded YAML snapshots and conservative same-directory file replacement.
use crate::Result;
use rustix::{
    fs::{self, AtFlags, Mode, OFlags},
    process::geteuid,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, Metadata, Permissions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) const MAX_BYTES: usize = 1024 * 1024;

fn no_xattrs(file: &File) -> Result<()> {
    if fs::flistxattr_query(file)? != 0 {
        return Err("extended attributes or ACLs are unsupported; file not saved".into());
    }
    Ok(())
}

fn owner() -> u32 {
    geteuid().as_raw()
}

fn directory(path: &Path) -> Result<File> {
    let file = File::from(fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let meta = file.metadata()?;
    if meta.uid() != owner() || meta.mode() & 0o022 != 0 {
        return Err("save requires a user-owned directory not writable by group/others".into());
    }
    Ok(file)
}

#[derive(Debug, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
    len: u64,
    links: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl From<&Metadata> for Identity {
    fn from(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.size(),
            links: m.nlink(),
            mode: m.mode(),
            uid: m.uid(),
            gid: m.gid(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        }
    }
}

// Inspect the descriptor that will actually be read. O_NONBLOCK avoids
// hanging if the path is a FIFO (including a replaced path). Read-only
// commands intentionally allow symlinks to regular files; save is stricter.
pub(super) fn read_source(path: &Path) -> Result<String> {
    Ok(capture_read(path)?.source)
}

fn capture_read(path: &Path) -> Result<Snapshot> {
    // Refuse known special files before opening, and check again on the
    // opened descriptor to avoid relying on the path-based check.
    if !std::fs::metadata(path)?.is_file() {
        return Err("YAML source must be a regular file".into());
    }
    let file = File::from(fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let before = file.metadata()?;
    Ok(Snapshot {
        identity: Identity::from(&before),
        source: read_snapshot(&file, &before)?,
    })
}

fn read_snapshot(mut file: &File, before: &Metadata) -> Result<String> {
    if !before.is_file() {
        return Err("YAML source must be a regular file".into());
    }
    if before.len() > MAX_BYTES as u64 {
        return Err("YAML file too large".into());
    }
    let mut data = Vec::new();
    (&mut file)
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut data)?;
    if data.len() > MAX_BYTES {
        return Err("YAML file too large".into());
    }
    if Identity::from(&file.metadata()?) != Identity::from(before) {
        return Err("YAML source changed while reading".into());
    }
    let source = String::from_utf8(data)?;
    if source.contains('\0') {
        return Err("NUL in YAML source".into());
    }
    Ok(source)
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    identity: Identity,
    source: String,
}

// TUI apply freezes the same descriptor-checked bytes and identity shown in
// the preview. Symlinks to regular files remain supported for read/apply.
pub(super) struct ReadSource {
    path: PathBuf,
    original: Snapshot,
}
impl ReadSource {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            path: path.to_owned(),
            original: capture_read(path)?,
        })
    }
    pub(super) fn text(&self) -> &str {
        &self.original.source
    }
    pub(super) fn recheck(&self) -> Result<()> {
        if capture_read(&self.path)
            .map_err(|e| format!("YAML source unavailable during preflight: {e}; no update sent"))?
            != self.original
        {
            return Err("YAML source changed since preview; no update sent".into());
        }
        Ok(())
    }
}

fn capture(parent: &File, name: &OsStr) -> Result<Snapshot> {
    let file = File::from(fs::openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let before = file.metadata()?;
    if !before.is_file()
        || before.nlink() != 1
        || before.uid() != owner()
        || before.mode() & 0o7000 != 0
        || before.mode() & 0o200 == 0
        || before.len() > MAX_BYTES as u64
    {
        return Err(
            "save requires a writable owned regular file with one link and ordinary mode".into(),
        );
    }
    no_xattrs(&file)?;
    let source = read_snapshot(&file, &before)?;
    let identity = Identity::from(&before);
    Ok(Snapshot { identity, source })
}

pub(super) struct Source {
    directory: File,
    directory_path: PathBuf,
    name: OsString,
    original: Snapshot,
}
impl Source {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .ok_or("save requires a file name")?
            .to_owned();
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let directory_path = parent.to_owned();
        let directory = directory(&directory_path)?;
        let original = capture(&directory, &name)?;
        Ok(Self {
            directory,
            directory_path,
            name,
            original,
        })
    }
    pub(super) fn text(&self) -> &str {
        &self.original.source
    }

    pub(super) fn recheck(&self) -> Result<()> {
        let current = directory(&self.directory_path)?;
        let a = self.directory.metadata()?;
        let b = current.metadata()?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino())
            || capture(&self.directory, &self.name)? != self.original
        {
            return Err("YAML source changed since preview; file not saved".into());
        }
        Ok(())
    }

    pub(super) fn commit(&self, candidate: &str) -> Result<()> {
        if candidate == self.text() {
            return Ok(());
        }
        if candidate.len() > MAX_BYTES {
            return Err("candidate too large".into());
        }
        self.recheck()?;
        let name = format!(
            ".anbai-{}-{}.tmp",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        );
        let parent = &self.directory;
        let mut file = File::from(fs::openat(
            parent,
            name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )?);
        let mut temporary = Temporary {
            directory: &self.directory,
            name,
            replaced: false,
        };
        let original = &self.original.identity;
        let meta = file.metadata()?;
        if meta.uid() != original.uid || meta.gid() != original.gid {
            return Err("cannot preserve YAML owner/group; file not saved".into());
        }
        no_xattrs(&file)?;
        file.write_all(candidate.as_bytes())?;
        file.flush()?;
        file.set_permissions(Permissions::from_mode(original.mode & 0o777))?;
        file.sync_all()?;
        self.recheck()?;
        // This is an atomic replacement, NOT a compare-and-swap. An independent
        // writer can still race after the recheck.
        fs::renameat(
            parent,
            temporary.name.as_str(),
            parent,
            self.name.as_os_str(),
        )?;
        temporary.replaced = true;
        self.directory.sync_all().map_err(|e| {
            format!(
                "YAML replacement visible but durability unknown: {e}; do not retry automatically"
            )
        })?;
        Ok(())
    }
}

struct Temporary<'a> {
    directory: &'a File,
    name: String,
    replaced: bool,
}
impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if !self.replaced {
            // Only unlink the exclusively created name in our pinned directory.
            let _ = fs::unlinkat(self.directory, self.name.as_str(), AtFlags::empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_snapshot_when_open_file_metadata_changes() {
        let path = std::env::temp_dir().join(format!(
            "anbai-read-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        // Keep just the descriptor: no persistent test file is needed.
        std::fs::remove_file(path).unwrap();
        file.set_len(1).unwrap();
        let before = file.metadata().unwrap();
        file.set_len(2).unwrap();
        let error = read_snapshot(&file, &before).unwrap_err();
        assert_eq!(error.to_string(), "YAML source changed while reading");
    }
}
