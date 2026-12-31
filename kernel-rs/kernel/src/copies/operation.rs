use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = ".copy-operations";
pub(crate) const PUBLISHING_APP: &str = "installing the database, sources and release record";

#[derive(Serialize, Deserialize)]
struct Record {
    subject: String,
    phase: String,
}

pub struct Pending {
    path: PathBuf,
    local_import: bool,
}

tokio::task_local! {
    static CATALOGUE_WRITES: std::cell::RefCell<Vec<Pending>>;
    static LOCAL_IMPORT: String;
}

impl Pending {
    pub(crate) fn unfinished(root: &Path, subject: &str, phase: &str) -> Result<Vec<Self>> {
        let mut pending = Vec::new();
        let Some(entries) = crate::optional_file(fs::read_dir(root.join(DIRECTORY)))? else {
            return Ok(pending);
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Some(bytes) = crate::optional_file(fs::read(&path))? else { continue };
            let record: Record = serde_json::from_slice(&bytes)?;
            if record.subject == subject && record.phase == phase {
                pending.push(Self { path, local_import: false });
            }
        }
        Ok(pending)
    }

    pub(crate) fn during_local_import<T>(id: &str, work: impl Future<Output = T>) -> impl Future<Output = T> {
        LOCAL_IMPORT.scope(id.to_owned(), work)
    }

    pub async fn through_catalogue<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
        CATALOGUE_WRITES
            .scope(Default::default(), async {
                let result = work.await?;
                for record in CATALOGUE_WRITES.with(|records| records.take()) {
                    let path = record.path.clone();
                    if let Err(error) = record.remove() {
                        eprintln!("Could not retire copy operation {}. {error:#}", path.display());
                    }
                }
                Ok(result)
            })
            .await
    }

    pub fn begin(root: &Path, subject: &str, phase: &str) -> Result<Self> {
        let directory = root.join(DIRECTORY);
        match fs::create_dir(&directory) {
            Ok(()) => fs::File::open(root)?.sync_all()?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let id = uuid::Uuid::new_v4();
        let local_import = LOCAL_IMPORT.try_with(Clone::clone).ok();
        let path = match &local_import {
            Some(import) => directory.join(format!("import-{import}-{id}.json")),
            None => directory.join(format!("{id}.json")),
        };
        let temp = path.with_extension("tmp");
        let record = Record { subject: subject.into(), phase: phase.into() };
        let mut file = fs::File::create_new(&temp)?;
        file.write_all(&serde_json::to_vec(&record)?)?;
        crate::temporary::commit_synced_file(file, &temp, &path)?;
        Ok(Self { path, local_import: local_import.is_some() })
    }

    pub fn finish(self) -> Result<()> {
        if self.local_import {
            return Ok(());
        }
        if CATALOGUE_WRITES
            .try_with(|records| records.borrow_mut().push(Pending { path: self.path.clone(), local_import: false }))
            .is_ok()
        {
            return Ok(());
        }
        self.remove()
    }

    fn remove(self) -> Result<()> {
        fs::remove_file(&self.path)?;
        fs::File::open(self.path.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}

pub(crate) fn retire_recovered_mail(root: &Path) -> Result<()> {
    retire_phase(root, "delivering mail and recording the provider outcome")
}

pub(crate) fn retire_recovered_publications(root: &Path) -> Result<()> {
    retire_phase(root, PUBLISHING_APP)
}

pub(crate) fn retire_local_import(root: &Path, id: &str) -> Result<()> {
    let prefix = format!("import-{id}-");
    retire_matching(root, |path| {
        Ok(path.file_stem().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(&prefix))
            && matches!(path.extension().and_then(|ext| ext.to_str()), Some("json" | "tmp")))
    })
}

pub(crate) const SCHEDULE_RUN: &str = "committing a scheduled action and its run";

pub(crate) fn retire_schedule_run(root: &Path, app: &str, action: &str, slot: i64) -> Result<()> {
    let prefix = format!("{app}/{action} slot ");
    retire_matching(root, |path| {
        if path.extension().and_then(|name| name.to_str()) != Some("json") {
            return Ok(false);
        }
        let Some(bytes) = crate::optional_file(fs::read(path))? else {
            return Ok(false);
        };
        let record: Record = serde_json::from_slice(&bytes)?;
        Ok(record.phase == SCHEDULE_RUN
            && record
                .subject
                .strip_prefix(&prefix)
                .and_then(|number| number.parse::<i64>().ok())
                .is_some_and(|pending| pending <= slot))
    })
}

fn retire_phase(root: &Path, phase: &str) -> Result<()> {
    retire_matching(root, |path| {
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            return Ok(false);
        }
        let record: Record = serde_json::from_slice(&fs::read(path)?)?;
        Ok(record.phase == phase)
    })
}

fn retire_matching(root: &Path, matches: impl Fn(&Path) -> Result<bool>) -> Result<()> {
    let directory = root.join(DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if matches(&path)? {
            fs::remove_file(path)?;
        }
    }
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

pub(crate) fn check(root: &Path) -> Result<()> {
    let entries = match fs::read_dir(root.join(DIRECTORY)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "tmp") {
            continue;
        }
        let record: Record = serde_json::from_slice(&fs::read(&path)?)
            .with_context(|| format!("Cannot verify operation record {}", path.display()))?;
        anyhow::bail!(
            "Unfinished operation for {} during {}. Inspect {}. Recover a complete installation point into an empty volume if the commits cannot be reconciled.",
            record.subject,
            record.phase,
            path.display()
        );
    }
    Ok(())
}

pub(crate) async fn action(
    state: &crate::AppState,
    app: &str,
    name: &str,
    action: &crate::ActionDefinition,
    work: impl Future<Output = axum::response::Response>,
) -> axum::response::Response {
    confirm_action(state, app, name, action, work)
        .await
        .unwrap_or_else(|err| crate::error(axum::http::StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()))
}

pub(crate) async fn confirm_action<T>(
    state: &crate::AppState,
    app: &str,
    name: &str,
    action: &crate::ActionDefinition,
    work: impl Future<Output = T>,
) -> Result<T> {
    if action.kind == "signal" && state.copies.replica.requires(app, name) {
        return crate::usage::confirmed_signals(work).await.context("Could not confirm the Signal in Usage.");
    }
    if action.kind != "mutation" || (action.signal.is_none() && action.notify.is_none()) {
        return Ok(work.await);
    }
    let pending =
        Pending::begin(&state.data_root, &format!("{app}/{name}"), "writing the action row and its declared effects")?;
    let outcome = crate::usage::confirmed_signals(work).await?;
    pending.finish()?;
    Ok(outcome)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalogue_receipt_clears_the_app_record_only_on_success() {
        let root = std::env::temp_dir().join(format!("konae-copy-operation-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join(DIRECTORY)).unwrap();
        fs::write(root.join(DIRECTORY).join("uncommitted.tmp"), b"incomplete").unwrap();
        check(&root).unwrap();

        Pending::through_catalogue(async {
            let pending = Pending::begin(&root, "app", PUBLISHING_APP)?;
            pending.finish()?;
            assert!(check(&root).is_err());
            Ok(())
        })
        .await
        .unwrap();
        check(&root).unwrap();

        let failed = Pending::through_catalogue::<()>(async {
            Pending::begin(&root, "app", PUBLISHING_APP)?.finish()?;
            anyhow::bail!("Catalogue write failed.")
        })
        .await
        .unwrap_err();
        assert_eq!(failed.to_string(), "Catalogue write failed.");
        assert!(check(&root).unwrap_err().to_string().contains("Unfinished operation for app"));
        retire_recovered_publications(&root).unwrap();
        check(&root).unwrap();
        fs::remove_dir_all(root).unwrap();
    }
}
