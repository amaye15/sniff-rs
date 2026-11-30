//! A folder walk in the order of Python's `os.walk` with sorted file names:
//! the folder's own files first (sorted), then each subfolder in the order
//! that the file system lists it. The old scripts used this order for their
//! corpus modes. The order does not change what a check finds.

use std::path::{Path, PathBuf};

/// The files below `root` whose extension is one of `exts` (without the
/// dot). Folders named `skip` are not entered.
pub fn files_with_ext(root: &Path, exts: &[&str]) -> Vec<PathBuf> {
    files_with_ext_skipping(root, exts, &[])
}

pub fn files_with_ext_skipping(root: &Path, exts: &[&str], skip: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, exts, skip, &mut out);
    out
}

fn walk(dir: &Path, exts: &[&str], skip: &[&str], out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for entry in read.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !skip.contains(&name.as_str()) {
                dirs.push(path);
            }
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| exts.contains(&e))
        {
            files.push(path);
        }
    }
    files.sort();
    dirs.sort();
    out.extend(files);
    for d in dirs {
        walk(&d, exts, skip, out);
    }
}
