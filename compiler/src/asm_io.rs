//! Shared file checks for the native assembler and disassembler.
#[cfg(unix)]
use std::fs;
use std::path::{Path, PathBuf};

// Canonicalize the parent as well, since two not-yet-created outputs can
// refer to the same file, for example via a symlink to a directory.
fn resolved(path: &Path) -> PathBuf {
    if let Ok(existing) = path.canonicalize() {
        return existing;
    }
    if let Some(name) = path.file_name() {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let Ok(dir) = parent.canonicalize() {
            return dir.join(name);
        }
    }
    path.to_owned()
}

pub(super) fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(a), Ok(b)) = (fs::metadata(a), fs::metadata(b)) {
        use std::os::unix::fs::MetadataExt;
        return a.ino() == b.ino() && a.dev() == b.dev();
    }
    resolved(a) == resolved(b)
}
