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

/// Install the record before the first live write. A crash before the rename
/// leaves only a temporary file and the operation has yet to start.
pub struct Pending(PathBuf);

tokio::task_local! {
    static CATALOGUE_WRITES: std::cell::RefCell<Vec<Pending>>;
}

impl Pending {
    /// Keep the app's commit record until the owner catalogue has its receipt.
    pub async fn through_catalogue<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
        CATALOGUE_WRITES
            .scope(Default::default(), async {
                let result = work.await?;
                for record in CATALOGUE_WRITES.with(|records| records.take()) {
                    record.remove()?;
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
        let path = directory.join(format!("{id}.json"));
        let temp = path.with_extension("tmp");
        let record = Record {
            subject: subject.into(),
            phase: phase.into(),
        };
        let mut file = fs::File::create_new(&temp)?;
        file.write_all(&serde_json::to_vec(&record)?)?;
        file.sync_all()?;
        fs::rename(temp, &path)?;
        fs::File::open(directory)?.sync_all()?;
        Ok(Self(path))
    }

    pub fn finish(self) -> Result<()> {
        if CATALOGUE_WRITES
            .try_with(|records| records.borrow_mut().push(Pending(self.0.clone())))
            .is_ok()
        {
            return Ok(());
        }
        self.remove()
    }

    fn remove(self) -> Result<()> {
        fs::remove_file(&self.0)?;
        fs::File::open(self.0.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}

pub(crate) fn retire_recovered_mail(root: &Path) -> Result<()> {
    retire_phase(root, "delivering mail and recording the provider outcome")
}

pub(crate) fn retire_recovered_publications(root: &Path) -> Result<()> {
    retire_phase(root, PUBLISHING_APP)
}

fn retire_phase(root: &Path, phase: &str) -> Result<()> {
    let directory = root.join(DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") { continue; }
        let record: Record = serde_json::from_slice(&fs::read(&path)?)?;
        if record.phase == phase {
            fs::remove_file(path)?;
        }
    }
    fs::File::open(directory)?.sync_all()?;
    Ok(())
}

pub(super) fn check(root: &Path) -> Result<()> {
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
        anyhow::bail!("Unfinished operation for {} during {}. Inspect {}. Recover a complete installation point into an empty volume if the commits cannot be reconciled.",
            record.subject, record.phase, path.display());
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
    confirm_action(state, app, name, action, work).await
        .unwrap_or_else(|err| crate::error(axum::http::StatusCode::INTERNAL_SERVER_ERROR, &err.to_string()))
}

pub(crate) async fn confirm_action<T>(
    state: &crate::AppState,
    app: &str,
    name: &str,
    action: &crate::ActionDefinition,
    work: impl Future<Output = T>,
) -> Result<T> {
    if action.kind != "mutation" || (action.signal.is_none() && action.notify.is_none()) {
        return Ok(work.await);
    }
    let pending = Pending::begin(
        &state.data_root,
        &format!("{app}/{name}"),
        "writing the action row and its declared effects",
    )?;
    let outcome = crate::usage::confirmed_signals(work).await?;
    pending.finish()?;
    Ok(outcome)
}
