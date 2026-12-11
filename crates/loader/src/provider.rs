//! Where the loader reads files from (RFC-0005 §4.6 #1).

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};

/// What a directory listing says about one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
}

/// One entry of a directory listing: its name, byte for byte as the file
/// system stores it, and whether it is a file or a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// The entry's name, without any directory part.
    pub name: String,
    /// Whether it is a file or a directory.
    pub kind: EntryKind,
}

/// The files of a program: how the loader reads a module and lists a
/// directory.
///
/// The loader finds module files only through [`SourceProvider::list_dir`]
/// and compares names byte for byte (RFC-0005 §4.2 #3), so a case-insensitive
/// file system never makes `import Geo` find `geo.ty`.
pub trait SourceProvider {
    /// The text of the file at `path`.
    ///
    /// # Errors
    ///
    /// Any error reading it, including invalid UTF-8.
    fn read_file(&self, path: &Path) -> io::Result<String>;

    /// The entries of the directory at `path`, in any order; the empty path
    /// is the current directory.
    ///
    /// # Errors
    ///
    /// Any error listing it, including a `path` that is no directory.
    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>>;
}

/// The file system, as the command-line compiler sees it.
#[derive(Debug, Clone, Copy, Default)]
pub struct FsProvider;

impl SourceProvider for FsProvider {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let dir = if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        };
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            // A name that is not UTF-8 can name no module.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // `Path::is_dir` follows symbolic links, as reading a module does.
            let kind = if entry.path().is_dir() {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            entries.push(DirEntry { name, kind });
        }
        Ok(entries)
    }
}

/// Files held in memory, for tests: every directory on the way to a file
/// exists, and nothing else does.
#[derive(Debug, Clone, Default)]
pub struct MemoryProvider {
    files: BTreeMap<PathBuf, String>,
}

impl MemoryProvider {
    /// An empty set of files.
    pub fn new() -> MemoryProvider {
        MemoryProvider::default()
    }

    /// Adds the file at the relative `path`, written with `/`.
    pub fn add(&mut self, path: impl AsRef<Path>, text: impl Into<String>) -> &mut Self {
        self.files.insert(normalize(path.as_ref()), text.into());
        self
    }

    /// The files of `entries`, as [`MemoryProvider::add`] takes them.
    pub fn with<P: AsRef<Path>>(entries: impl IntoIterator<Item = (P, &'static str)>) -> Self {
        let mut provider = MemoryProvider::new();
        for (path, text) in entries {
            provider.add(path, text);
        }
        provider
    }
}

impl SourceProvider for MemoryProvider {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        self.files
            .get(&normalize(path))
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        let dir = normalize(path);
        let mut entries: Vec<DirEntry> = Vec::new();
        for file in self.files.keys() {
            let Ok(rest) = file.strip_prefix(&dir) else {
                continue;
            };
            let mut parts = rest.components();
            let Some(Component::Normal(first)) = parts.next() else {
                continue;
            };
            let name = first.to_string_lossy().into_owned();
            let kind = if parts.next().is_some() {
                EntryKind::Dir
            } else {
                EntryKind::File
            };
            if !entries.iter().any(|e| e.name == name) {
                entries.push(DirEntry { name, kind });
            }
        }
        if entries.is_empty() && !dir.as_os_str().is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "no such directory"));
        }
        Ok(entries)
    }
}

/// `path` without `.` components, so that `./a.ty` and `a.ty` agree.
fn normalize(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}
