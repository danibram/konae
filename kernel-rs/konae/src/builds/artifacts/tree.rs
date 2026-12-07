use std::{
    collections::BTreeMap,
    fs::{self, Metadata, OpenOptions},
    io::{ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{Context, Result, bail, ensure};
use kernel::{functions, size};

pub(super) type Files = BTreeMap<String, Vec<u8>>;

const MAX_NODES: usize = 10_000;
pub(super) const MAX_STATIC_FILES: usize = 1_000;
const MAX_OUTPUT_PATH: usize = 4_096;

pub(super) fn check_path(path: &str) -> Result<()> {
    ensure!(
        path.len() <= MAX_OUTPUT_PATH
            && kernel::safe_relative_path(path)
            && !path.contains(':')
            && !path.chars().any(char::is_control),
        "Invalid output path."
    );
    Ok(())
}

pub(super) fn collect(root: &Path) -> Result<Files> {
    ensure!(
        fs::symlink_metadata(root)?.is_dir(),
        "Frozen build output must be a directory."
    );
    let mut files = read_tree(root, false)?;
    files.append(&mut read_tree(root, true)?);
    Ok(files)
}

fn read_tree(root: &Path, server: bool) -> Result<Files> {
    let tree = if server { "server" } else { "dist" };
    let directory = root.join(tree);
    match fs::symlink_metadata(&directory) {
        Ok(meta) => ensure!(
            meta.is_dir(),
            "{tree}/ must be a directory of regular files."
        ),
        Err(err) if err.kind() == ErrorKind::NotFound && server => return Ok(Files::new()),
        Err(err) => return Err(err).with_context(|| format!("Cannot read {tree}/.")),
    }
    let mut entries = BTreeMap::new();
    let mut pending = vec![tree.to_owned()];
    let mut nodes = 0;
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(root.join(&parent))? {
            let entry = entry?;
            nodes += 1;
            ensure!(nodes <= MAX_NODES, "{tree}/ has too many entries.");
            let name = entry.file_name();
            let name = name.to_str().context("Output paths must be UTF-8.")?;
            let path = format!("{parent}/{name}");
            check_path(&path)?;
            let info = fs::symlink_metadata(entry.path())?;
            if !server && info.is_dir() {
                pending.push(path);
                continue;
            }
            ensure!(
                info.is_file() && info.nlink() == 1,
                "{path} must be a regular file with one link."
            );
            if server {
                ensure!(
                    entries.len() <= functions::MAX_FUNCTIONS,
                    "Server directory contains a missing or undeclared file."
                );
                if name == "manifest.json" {
                    ensure!(
                        info.len() <= functions::MAX_MANIFEST as u64,
                        "Invalid server manifest file."
                    );
                } else {
                    let name = name
                        .strip_suffix(".mjs")
                        .context("Server directory contains a missing or undeclared file.")?;
                    ensure!(
                        (1..=functions::MAX_BUNDLE as u64).contains(&info.len()),
                        kernel::refusal::refuse(
                            "function.bundle-size",
                            format!(
                                "Function {name} bundle must contain 1 to 1048576 UTF-8 bytes."
                            ),
                        )
                    );
                }
            } else {
                ensure!(
                    entries.len() < MAX_STATIC_FILES,
                    "Artifact has too many files."
                );
            }
            entries.insert(path, info);
        }
    }
    if server {
        let bundle_bytes: u64 = entries
            .iter()
            .filter(|(path, _)| path.as_str() != super::SERVER_MANIFEST)
            .map(|(_, info)| info.len())
            .sum();
        ensure!(
            bundle_bytes <= functions::MAX_SERVER as u64,
            kernel::refusal::refuse(
                "function.artifact-size",
                "Server Artifact exceeds 8388608 UTF-8 bytes.",
            )
        );
    } else {
        let bytes = entries
            .values()
            .fold(0_u64, |total, info| total.saturating_add(info.len()));
        if bytes > size::ARTIFACT_BYTES as u64 {
            let sizes = entries.iter().map(|(path, info)| {
                (
                    &path["dist/".len()..],
                    info.len().min(usize::MAX as u64 / MAX_STATIC_FILES as u64) as usize,
                )
            });
            bail!(size::artifact_refused(sizes));
        }
    }
    entries
        .into_iter()
        .map(|(path, info)| {
            let contents = read_regular(&root.join(&path), &info, &path)?;
            Ok((path, contents))
        })
        .collect()
}

fn read_regular(path: &Path, expected: &Metadata, logical: &str) -> Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let info = file.metadata()?;
    ensure!(
        info.is_file()
            && info.nlink() == 1
            && info.ino() == expected.ino()
            && info.dev() == expected.dev()
            && info.len() == expected.len(),
        "{logical} changed during collection."
    );
    let mut bytes = Vec::with_capacity(info.len() as usize);
    file.take(info.len() + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == info.len(),
        "{logical} changed during collection."
    );
    Ok(bytes)
}
