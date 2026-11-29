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
    fn read(&self, path: &Path, cap: u64) -> io::Result<Vec<u8>>;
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
    fn read(&self, path: &Path, cap: u64) -> io::Result<Vec<u8>> {
        use std::os::unix::fs::OpenOptionsExt;
        // Non-blocking: opening a FIFO for reading would wait for a writer.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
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

/// An in-memory filesystem for tests: files with their bytes, and the
/// folders that hold them (added with each file) or that are empty.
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
    fn read(&self, path: &Path, cap: u64) -> io::Result<Vec<u8>> {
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
