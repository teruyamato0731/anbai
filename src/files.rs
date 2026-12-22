//! Conservative same-directory file replacement for the first save command.
use crate::Result;
use std::{
    ffi::{CString, c_char, c_int},
    fs::{File, Metadata, Permissions},
    io::{self, Read, Write},
    os::{fd::{AsRawFd, FromRawFd}, unix::{ffi::OsStrExt, fs::{MetadataExt, PermissionsExt}}},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: usize = 1024 * 1024;
unsafe extern "C" {
    fn anbai_fs_open_directory(path: *const c_char) -> c_int;
    fn anbai_fs_open_source(directory: c_int, name: *const c_char) -> c_int;
    fn anbai_fs_create_temporary(directory: c_int, name: *const c_char) -> c_int;
    fn anbai_fs_has_xattrs(fd: c_int) -> c_int;
    fn anbai_fs_euid() -> u32;
    fn anbai_fs_replace(directory: c_int, from: *const c_char, to: *const c_char) -> c_int;
    fn anbai_fs_unlink(directory: c_int, name: *const c_char) -> c_int;
}

fn fd_result(fd: c_int) -> io::Result<File> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: each successful open creates a unique owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn checked(code: c_int) -> io::Result<()> {
    if code < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}
fn no_xattrs(file: &File) -> Result<()> {
    // SAFETY: file owns a valid descriptor for the call.
    match unsafe { anbai_fs_has_xattrs(file.as_raw_fd()) } {
        0 => Ok(()),
        1 => Err("extended attributes or ACLs are unsupported; file not saved".into()),
        _ => Err(io::Error::last_os_error().into()),
    }
}
fn owner() -> u32 {
    // SAFETY: no pointers or other preconditions.
    unsafe { anbai_fs_euid() }
}
fn directory(path: &CString) -> Result<File> {
    // SAFETY: path is a live NUL-terminated string.
    let file = fd_result(unsafe { anbai_fs_open_directory(path.as_ptr()) })?;
    let meta = file.metadata()?;
    if meta.uid() != owner() || meta.mode() & 0o022 != 0 {
        return Err("save requires a user-owned directory not writable by group/others".into());
    }
    Ok(file)
}

#[derive(Debug, PartialEq, Eq)]
struct Identity {
    dev: u64, ino: u64, len: u64, links: u64,
    mode: u32, uid: u32, gid: u32,
    modified: (i64, i64), changed: (i64, i64),
}
impl From<&Metadata> for Identity {
    fn from(m: &Metadata) -> Self {
        Self { dev: m.dev(), ino: m.ino(), len: m.size(), links: m.nlink(),
            mode: m.mode(), uid: m.uid(), gid: m.gid(),
            modified: (m.mtime(), m.mtime_nsec()), changed: (m.ctime(), m.ctime_nsec()) }
    }
}

#[derive(PartialEq, Eq)]
struct Snapshot {
    identity: Identity,
    source: String,
}

fn capture(parent: &File, name: &CString) -> Result<Snapshot> {
    // SAFETY: parent owns a valid descriptor; name is a live C string.
    let mut file = fd_result(unsafe { anbai_fs_open_source(parent.as_raw_fd(), name.as_ptr()) })?;
    let before = file.metadata()?;
    if !before.is_file() || before.nlink() != 1 || before.uid() != owner()
        || before.mode() & 0o7000 != 0 || before.mode() & 0o200 == 0
        || before.len() > MAX_BYTES as u64
    {
        return Err("save requires a writable owned regular file with one link and ordinary mode".into());
    }
    no_xattrs(&file)?;
    let mut data = Vec::new();
    (&mut file).take((MAX_BYTES + 1) as u64).read_to_end(&mut data)?;
    let identity = Identity::from(&before);
    if data.len() > MAX_BYTES || Identity::from(&file.metadata()?) != identity {
        return Err("YAML source changed while reading".into());
    }
    let source = String::from_utf8(data)?;
    if source.contains('\0') {
        return Err("NUL in YAML source".into());
    }
    Ok(Snapshot { identity, source })
}

pub(super) struct Source {
    directory: File,
    directory_path: CString,
    name: CString,
    original: Snapshot,
}
impl Source {
    pub(super) fn open(path: &Path) -> Result<Self> {
        let name = CString::new(path.file_name().ok_or("save requires a file name")?.as_bytes())?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let directory_path = CString::new(parent.as_os_str().as_bytes())?;
        let directory = directory(&directory_path)?;
        let original = capture(&directory, &name)?;
        Ok(Self { directory, directory_path, name, original })
    }
    pub(super) fn text(&self) -> &str { &self.original.source }

    fn recheck(&self) -> Result<()> {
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
        if candidate == self.text() { return Ok(()); }
        if candidate.len() > MAX_BYTES { return Err("candidate too large".into()); }
        self.recheck()?;
        let name = CString::new(format!(".anbai-{}-{}.tmp", std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()))?;
        let parent = self.directory.as_raw_fd();
        // SAFETY: parent and name are valid; exclusive creation never reuses a file.
        let mut file = fd_result(unsafe { anbai_fs_create_temporary(parent, name.as_ptr()) })?;
        let mut temporary = Temporary { directory: &self.directory, name, replaced: false };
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
        // SAFETY: both names are live C strings and refer to the pinned directory.
        // This is an atomic replacement, NOT a compare-and-swap. An independent
        // writer can still race after the recheck.
        checked(unsafe { anbai_fs_replace(parent, temporary.name.as_ptr(), self.name.as_ptr()) })?;
        temporary.replaced = true;
        self.directory.sync_all().map_err(|e| format!("YAML replacement visible but durability unknown: {e}; do not retry automatically"))?;
        Ok(())
    }
}

struct Temporary<'a> {
    directory: &'a File,
    name: CString,
    replaced: bool,
}
impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if !self.replaced {
            // SAFETY: only unlink the exclusively created name in our pinned directory.
            unsafe { anbai_fs_unlink(self.directory.as_raw_fd(), self.name.as_ptr()); }
        }
    }
}
