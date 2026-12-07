use std::{ffi::OsStr, fs, path::Path};

use anyhow::Result;

pub(crate) fn visit_entries(
    root: &Path,
    include: impl Fn(&OsStr) -> bool,
    mut visit: impl FnMut(fs::DirEntry, fs::FileType) -> Result<()>,
) -> Result<()> {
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
            } else {
                visit(entry, kind)?;
            }
        }
    }
    Ok(())
}
