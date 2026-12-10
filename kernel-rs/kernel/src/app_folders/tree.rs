use std::{ffi::OsStr, fs, path::Path};

use anyhow::Result;

pub(crate) fn visit_entries(
    root: &Path,
    include: impl Fn(&OsStr) -> bool,
    mut visit: impl FnMut(fs::DirEntry, fs::FileType) -> Result<()>,
) -> Result<()> {
    any_entry(root, include, |entry, kind| visit(entry, kind).map(|()| false)).map(|_| ())
}

pub(crate) fn any_entry(
    root: &Path,
    include: impl Fn(&OsStr) -> bool,
    mut matches: impl FnMut(fs::DirEntry, fs::FileType) -> Result<bool>,
) -> Result<bool> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if !include(&entry.file_name()) {
                continue;
            }
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if matches(entry, kind)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
