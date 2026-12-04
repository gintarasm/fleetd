//! What the role loader reads: a file (capped), a folder's names, whether
//! an entry exists. [`RealFs`] for the daemon, [`FakeFs`] for tests.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// The loader's view of a filesystem.
pub trait RoleFs {
    /// The bytes of the regular file at `path`, at most `cap + 1` of them
    /// (so the caller can tell a file over the cap). Not a regular file
    /// (a folder, a FIFO, a device) is an error, never a wait.
    ///
    /// With `confine`, the file must be inside that folder: a symlink as
    /// the last component is refused, and the file actually opened (after
    /// any symlinked folder on the way) must be under `confine`'s real
    /// path. A repository's role cannot read `~/.aws/credentials` through
    /// a link.
    fn read(&self, path: &Path, cap: u64, confine: Option<&Path>) -> io::Result<Vec<u8>>;
    /// The entry names in the folder `dir`, at most `cap + 1` of them;
    /// `NotFound` when it does not exist.
    fn list(&self, dir: &Path, cap: usize) -> io::Result<Vec<String>>;
    /// Whether `path` names an entry of any kind (not following a final
    /// symlink): `.git` is a folder or, in a linked worktree, a file.
    fn exists(&self, path: &Path) -> bool;
    /// Whether `path` is a regular file (following symlinks): a program
    /// found in a `PATH` folder.
    fn is_file(&self, path: &Path) -> bool;
}

/// The real filesystem.
pub struct RealFs;

impl RoleFs for RealFs {
    fn read(&self, path: &Path, cap: u64, confine: Option<&Path>) -> io::Result<Vec<u8>> {
        use std::os::unix::fs::OpenOptionsExt;
        // Non-blocking: opening a FIFO for reading would wait for a writer.
        let mut flags = libc::O_NONBLOCK;
        if confine.is_some() {
            flags |= libc::O_NOFOLLOW;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .map_err(|e| {
                // O_NOFOLLOW on a symlink: ELOOP (EMLINK on some BSDs).
                if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK)) {
                    escapes("a symlink")
                } else {
                    e
                }
            })?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        if let Some(root) = confine {
            // The path of the file opened, not of the name asked for: no
            // race with a folder swapped for a link after a check.
            let opened = fd_path(&file)?;
            let root = std::fs::canonicalize(root)?;
            if !opened.starts_with(&root) {
                return Err(escapes("outside its folder (through a symlink)"));
            }
        }
        let mut out = Vec::new();
        file.take(cap + 1).read_to_end(&mut out)?;
        Ok(out)
    }

    fn list(&self, dir: &Path, cap: usize) -> io::Result<Vec<String>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            out.push(entry?.file_name().to_string_lossy().into_owned());
            if out.len() > cap {
                break;
            }
        }
        Ok(out)
    }

    fn exists(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok()
    }

    fn is_file(&self, path: &Path) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_file())
    }
}

fn escapes(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, format!("refused: {what}"))
}

/// The real path of an open file.
#[cfg(target_os = "macos")]
fn fd_path(file: &std::fs::File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most MAXPATHLEN (= PATH_MAX) bytes.
    let r = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if r == -1 {
        return Err(io::Error::last_os_error());
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

/// The real path of an open file.
#[cfg(not(target_os = "macos"))]
fn fd_path(file: &std::fs::File) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// An in-memory filesystem, for tests and for a module's files as they
/// were hashed (ADR 0186): files with their bytes, and the folders that
/// hold them (added with each file) or that are empty.
#[derive(Clone, Debug, Default)]
pub struct FakeFs {
    files: BTreeMap<PathBuf, Vec<u8>>,
    dirs: BTreeSet<PathBuf>,
}

impl FakeFs {
    pub fn new() -> FakeFs {
        FakeFs::default()
    }

    /// Adds a file, and its folders.
    pub fn file(mut self, path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> FakeFs {
        let path = path.as_ref();
        self.add_parents(path);
        self.files
            .insert(path.to_path_buf(), bytes.as_ref().to_vec());
        self
    }

    /// Adds a folder, and its parents.
    pub fn dir(mut self, path: impl AsRef<Path>) -> FakeFs {
        let path = path.as_ref();
        self.add_parents(path);
        self.dirs.insert(path.to_path_buf());
        self
    }

    fn add_parents(&mut self, path: &Path) {
        for a in path.ancestors().skip(1) {
            self.dirs.insert(a.to_path_buf());
        }
    }
}

impl RoleFs for FakeFs {
    fn read(&self, path: &Path, cap: u64, confine: Option<&Path>) -> io::Result<Vec<u8>> {
        if confine.is_some_and(|root| !path.starts_with(root)) {
            return Err(escapes("outside its folder"));
        }
        match self.files.get(path) {
            Some(b) => Ok(b[..b.len().min(cap as usize + 1)].to_vec()),
            None if self.dirs.contains(path) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            )),
            None => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn list(&self, dir: &Path, cap: usize) -> io::Result<Vec<String>> {
        if self.files.contains_key(dir) {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "not a directory",
            ));
        }
        if !self.dirs.contains(dir) {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        }
        let children = self
            .files
            .keys()
            .chain(self.dirs.iter())
            .filter(|p| p.parent() == Some(dir))
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        Ok(children.take(cap + 1).collect())
    }

    fn exists(&self, path: &Path) -> bool {
        self.files.contains_key(path) || self.dirs.contains(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        self.files.contains_key(path)
    }
}
