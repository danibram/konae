mod references;
pub use references::validate_references;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_INDEX: u64 = 24 * 1024 * 1024;
pub const MAX_UPLOAD: u64 = MAX_BYTES + MAX_INDEX;
const MAX_FILES: usize = 50_000;

#[derive(Clone)]
pub struct Upload {
    file: PathBuf,
    sha256: String,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: u64,
    sha256: String,
    #[serde(default, skip_serializing)]
    reuse: bool,
}

fn valid_key(key: &str) -> bool {
    crate::safe_relative_path(key)
        && key.len() <= 512
        && key.split('/').count() <= 32
        && !key
            .chars()
            .any(|c| c.is_control() || matches!(c, ':' | '?' | '#' | '%'))
        && key
            .split('/')
            .all(|part| !part.starts_with('.') && part.len() <= 255)
        && !matches!(
            Path::new(key)
                .extension()
                .and_then(|ext| ext.to_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str(),
            "html" | "htm" | "js" | "mjs" | "cjs" | "css" | "wasm" | "xhtml"
        )
}

fn checked_file(root: &Path, key: &str) -> Result<PathBuf> {
    ensure!(valid_key(key), "Invalid asset path.");
    let mut path = root.to_owned();
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "Expected an assets directory."
    );
    let mut parts = key.split('/').peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        let meta = path.symlink_metadata()?;
        ensure!(
            if parts.peek().is_some() {
                meta.is_dir()
            } else {
                meta.is_file()
            },
            "Invalid asset file."
        );
    }
    Ok(path)
}

pub async fn inventory(root: PathBuf) -> Result<BTreeMap<String, String>> {
    tokio::task::spawn_blocking(move || {
        let mut files = BTreeMap::new();
        if !root.try_exists()? {
            return Ok(files);
        }
        ensure!(
            root.symlink_metadata()?.is_dir(),
            "Expected an assets directory."
        );
        let mut dirs = vec![root.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let path = entry.path();
                let key = path
                    .strip_prefix(&root)?
                    .to_str()
                    .context("Expected a UTF-8 asset path.")?
                    .replace(std::path::MAIN_SEPARATOR, "/");
                if entry.file_type()?.is_dir() {
                    dirs.push(path);
                } else {
                    ensure!(
                        entry.file_type()?.is_file() && files.len() < MAX_FILES,
                        "Invalid asset or too many files."
                    );
                    ensure!(valid_key(&key), "Invalid asset path {key}.");
                    files.insert(key, crate::copies::checksum_file(&path)?.1);
                }
            }
        }
        Ok(files)
    })
    .await?
}

pub async fn copy_tree(source: PathBuf, target: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        if !source.try_exists()? {
            return Ok(());
        }
        ensure!(
            source.symlink_metadata()?.is_dir(),
            "Expected an assets directory."
        );
        konae_backup::copy_tree_with(&source, &target, &mut |entry, to| {
            let kind = entry.file_type()?;
            if kind.is_dir() {
                return Ok(true);
            }
            ensure!(kind.is_file(), "Expected a regular asset file.");
            fs::copy(entry.path(), to)?;
            Ok(false)
        })
    })
    .await?
}

pub(crate) async fn backup(source: PathBuf, folder: &Path) -> Result<()> {
    let files = inventory(source.clone()).await?;
    if files.is_empty() {
        return Ok(());
    }
    let file = folder.join("assets.bin");
    tokio::task::spawn_blocking(move || {
        let mut output = io::BufWriter::new(File::create_new(file)?);
        let mut index = Vec::new();
        for (path, sha256) in &files {
            let size = source.join(path).metadata()?.len();
            index.push(serde_json::json!({"path":path,"size":size,"sha256":sha256}));
        }
        serde_json::to_writer(&mut output, &index)?;
        output.write_all(b"\n")?;
        for (key, expected) in files {
            let file = File::open(checked_file(&source, &key)?)?;
            let (_, actual) = konae_backup::checksum_copy(file, &mut output)?;
            ensure!(actual == expected, "assets/{key} changed during backup.");
        }
        output.flush()?;
        Ok(())
    })
    .await?
}

pub(crate) async fn restore(backup: &Path, staged: PathBuf) -> Result<()> {
    let file = backup.join("assets.bin");
    if !file.try_exists()? {
        tokio::fs::create_dir_all(staged).await?;
        return Ok(());
    }
    tokio::task::spawn_blocking(move || {
        fs::create_dir(&staged)?;
        process(&file, None, Some(&staged), &HashSet::new()).map(|_| ())
    })
    .await?
}

impl Upload {
    pub fn from_transfer(
        state: &crate::AppState,
        principal: &str,
        project: &str,
        id: &str,
    ) -> Result<Self> {
        let record =
            crate::transfers::transfer(state, principal, &serde_json::json!({"transferId":id}))?;
        ensure!(
            record["direction"] == "upload"
                && record["complete"] == true
                && record["component"] == "assets"
                && record["projectId"] == project,
            "Expected a completed assets upload for this project."
        );
        Ok(Self {
            file: crate::transfers::transfer_path(state, id)?,
            sha256: record["sha256"]
                .as_str()
                .context("Missing assets checksum.")?
                .to_owned(),
        })
    }

    pub fn retain(&self, directory: &Path, available: u64) -> Result<()> {
        let target = directory.join(&self.sha256);
        ensure!(
            target.try_exists()? || self.file.metadata()?.len() <= available,
            "Too many assets in retained builds. Wait for old builds to expire."
        );
        match fs::hard_link(&self.file, &target) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            result => Ok(result?),
        }
    }

    pub fn retained(directory: &Path, sha256: &str) -> Result<Self> {
        ensure!(crate::is_lower_sha256(sha256), "Invalid assets checksum.");
        Ok(Self {
            file: directory.join(sha256),
            sha256: sha256.to_owned(),
        })
    }

    pub async fn check(&self, live: PathBuf, dist: HashSet<String>) -> Result<serde_json::Value> {
        let upload = self.clone();
        let (files, bytes, digest) =
            tokio::task::spawn_blocking(move || process(&upload.file, Some(&live), None, &dist))
                .await??;
        Ok(serde_json::json!({"files":files,"bytes":bytes,"sha256":self.sha256,"digest":digest}))
    }

    pub async fn stage(&self, live: PathBuf, staged: PathBuf) -> Result<()> {
        let upload = self.clone();
        tokio::task::spawn_blocking(move || {
            fs::create_dir(&staged)?;
            process(&upload.file, Some(&live), Some(&staged), &HashSet::new()).map(|_| ())
        })
        .await?
    }
}

fn process(
    file: &Path,
    live: Option<&Path>,
    staged: Option<&Path>,
    dist: &HashSet<String>,
) -> Result<(usize, u64, String)> {
    let mut input = BufReader::new(File::open(file)?);
    let entries = read_index(&mut input)?;
    let mut total = 0u64;
    let mut seen = HashSet::new();
    for entry in &entries {
        let key = &entry.path;
        ensure!(
            valid_key(key) && crate::is_lower_sha256(&entry.sha256),
            "Invalid assets/{key} path or SHA-256."
        );
        ensure!(seen.insert(key.to_lowercase()), "Duplicate assets/{key}.");
        ensure!(
            !dist.contains(&format!("assets/{key}")),
            "assets/{key} also exists in dist/."
        );
        ensure!(entry.size <= MAX_BYTES - total, "assets/ exceeds 256 MiB.");
        total += entry.size;
    }
    for entry in &entries {
        let key = &entry.path;
        ensure!(
            !key.match_indices('/')
                .any(|(i, _)| seen.contains(&key[..i].to_lowercase())),
            "A parent of assets/{key} is a file."
        );
        let reader: Box<dyn Read + '_> = if entry.reuse {
            Box::new(File::open(
                checked_file(live.context("Backups must contain all asset bytes.")?, key)
                    .with_context(|| format!("Cannot reuse assets/{key}."))?,
            )?)
        } else {
            Box::new(input.by_ref().take(entry.size))
        };
        let output: Box<dyn Write> = if let Some(staged) = staged {
            let path = staged.join(key);
            fs::create_dir_all(path.parent().unwrap())?;
            Box::new(File::create_new(path)?)
        } else {
            Box::new(io::sink())
        };
        let (size, hash) = konae_backup::checksum_copy(reader, output)?;
        ensure!(
            entry.size == size && entry.sha256 == hash,
            "Size or SHA-256 mismatch for assets/{key}."
        );
    }
    ensure!(
        input.fill_buf()?.is_empty(),
        "Unexpected bytes after the last asset."
    );
    let mut ordered = entries;
    ordered.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok((
        ordered.len(),
        total,
        crate::digest(&serde_json::to_vec(&ordered)?),
    ))
}

pub(crate) async fn serve(root: &Path, key: &str, headers: &HeaderMap) -> Response {
    let missing = || crate::error(StatusCode::NOT_FOUND, "Asset not found.");
    let Ok(path) = checked_file(root, key) else {
        return missing();
    };
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return missing();
    };
    let Ok(meta) = file.metadata().await else {
        return missing();
    };
    let size = meta.len();
    let range = match crate::files::requested_range(headers, size) {
        Ok(range) => range,
        Err(()) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{size}"))],
            )
                .into_response();
        }
    };
    let mut response_headers = HeaderMap::new();
    let mut status = StatusCode::OK;
    let mut length = size;
    if let Some(range) = range {
        if range.is_empty() || file.seek(io::SeekFrom::Start(range.start)).await.is_err() {
            return missing();
        }
        length = range.end - range.start;
        status = StatusCode::PARTIAL_CONTENT;
        response_headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{size}", range.start, range.end - 1)
                .parse()
                .unwrap(),
        );
    }
    let mime = crate::content_type(key);
    response_headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    response_headers.insert(header::CONTENT_LENGTH, length.into());
    response_headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    response_headers.insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    response_headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response_headers.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; sandbox".parse().unwrap(),
    );
    (
        status,
        response_headers,
        Body::from_stream(tokio_util::io::ReaderStream::new(file.take(length))),
    )
        .into_response()
}

fn read_index(mut input: impl BufRead) -> Result<Vec<Entry>> {
    let mut header = Vec::new();
    input
        .by_ref()
        .take(MAX_INDEX)
        .read_until(b'\n', &mut header)?;
    ensure!(
        header.last() == Some(&b'\n'),
        "Expected an assets JSON index ending in a newline."
    );
    let entries: Vec<Entry> =
        serde_json::from_slice(&header).context("Invalid assets JSON index.")?;
    ensure!(
        entries.len() <= MAX_FILES,
        "assets/ exceeds {MAX_FILES} files."
    );
    Ok(entries)
}
