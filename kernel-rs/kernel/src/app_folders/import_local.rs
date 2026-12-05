use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use super::{
    DatabaseBackup, HOLDS_DATA, RestorePurpose, forget_unlisted, prepare_source_restore,
    restore_backup_held,
};
use crate::{AppState, Deployment, copies, installation::database, layout, replace_database_file};

const MARKER: &str = "local-import.json";
const CONFIRMATIONS: &str = "installation_local_imports";

pub(super) struct Identity {
    _guard: crate::NamedLockGuard,
}

impl Identity {
    pub(super) async fn acquire(state: &AppState, app: &str) -> Self {
        Self {
            _guard: crate::AppLock::Identity.acquire(state, app, true).await,
        }
    }
}

pub(super) async fn identity_if_needed(
    state: &AppState,
    app: &str,
    held: Option<&Identity>,
) -> Option<Identity> {
    match held {
        Some(_) => None,
        None => Some(Identity::acquire(state, app).await),
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Record {
    Preparing,
    Ready(LocalImport),
}

pub(super) struct Preparation {
    path: PathBuf,
    recorded: bool,
}

impl Preparation {
    pub(super) fn begin(root: &Path, app: &str) -> Result<Self> {
        let path = marker(root, app);
        ensure!(
            !path.try_exists()?,
            "App {app} has an unfinished local import. Restart to recover it before importing again."
        );
        let preparation = Self {
            path,
            recorded: false,
        };
        write_record(&preparation.path, &Record::Preparing)?;
        Ok(preparation)
    }

    pub(super) fn record(
        mut self,
        state: &AppState,
        previous: &Deployment,
        backup: &DatabaseBackup,
    ) -> Result<LocalImport> {
        let import = LocalImport::capture(state, previous, backup)?;
        let record = Record::Ready(import);
        write_record(&self.path, &record)?;
        self.recorded = true;
        let Record::Ready(import) = record else {
            unreachable!()
        };
        Ok(import)
    }
}

impl Drop for Preparation {
    fn drop(&mut self) {
        if !self.recorded
            && let Err(error) = remove_record(&self.path)
        {
            eprintln!(
                "Could not retire the local import preparation at {}. {error:#}",
                self.path.display()
            );
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct LocalImport {
    version: u8,
    backup: String,
    previous: Deployment,
    schema: String,
    has_sources: bool,
    has_database: bool,
    has_identity: bool,
    has_index: bool,
    replaces_data: bool,
    has_file_archive: bool,
    has_usage: bool,
}

impl LocalImport {
    fn capture(state: &AppState, previous: &Deployment, backup: &DatabaseBackup) -> Result<Self> {
        let root = &state.data_root;
        let app = &previous.id;
        let backups = layout::backups(root, app);
        let snapshot = backups.join(&backup.key);
        let import = Self {
            version: 1,
            backup: backup.id.clone(),
            previous: previous.clone(),
            schema: previous.released_schema.clone(),
            has_sources: layout::sources(root, app).try_exists()?,
            has_database: layout::database(root, app).try_exists()?,
            has_identity: layout::identity(root, app).try_exists()?,
            has_index: layout::files(root, app).join("index.json").try_exists()?,
            replaces_data: backup.holds.iter().any(|part| part == HOLDS_DATA),
            has_file_archive: snapshot.join("files.tar").try_exists()?,
            has_usage: snapshot.join(crate::usage::USAGE_DATABASE).try_exists()?,
        };
        import.check_backup(&snapshot)?;
        sync_tree(&snapshot)?;
        fs::File::open(backups.join(format!("{}.json", import.backup)))?.sync_all()?;
        fs::File::open(&backups)?.sync_all()?;
        Ok(import)
    }

    pub(super) fn id(&self) -> &str {
        &self.backup
    }

    pub(crate) fn confirm(&self, tx: &Transaction<'_>) -> Result<()> {
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS installation_local_imports (
              app TEXT PRIMARY KEY NOT NULL, backup TEXT NOT NULL
            )",
        )?;
        tx.execute(
            "INSERT INTO installation_local_imports(app, backup) VALUES (?1, ?2)
             ON CONFLICT(app) DO UPDATE SET backup = excluded.backup",
            params![self.previous.id, self.backup],
        )?;
        Ok(())
    }

    fn is_confirmed(&self, root: &Path) -> Result<bool> {
        let db = database::open(root)?;
        if !crate::table_exists(&db, CONFIRMATIONS)? {
            return Ok(false);
        }
        let backup: Option<String> = db
            .query_row(
                "SELECT backup FROM installation_local_imports WHERE app=?1",
                [&self.previous.id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(backup.as_deref() == Some(&self.backup))
    }

    pub(super) async fn rollback(
        &self,
        state: &AppState,
        backup: &DatabaseBackup,
        identity: &Identity,
    ) -> Result<()> {
        let root = &state.data_root;
        let app = &self.previous.id;
        let snapshot = layout::backups(root, app).join(&backup.key);
        self.check_backup(&snapshot)?;
        let mut previous = self.previous.clone();
        previous.released_schema.clone_from(&self.schema);
        let publication = prepare_source_restore(state, app, backup, RestorePurpose::Rollback)
            .await?
            .context("The local import backup has no publication.")?;
        restore_backup_held(
            state,
            &previous,
            backup,
            Some(publication),
            RestorePurpose::Rollback,
            Some(identity),
        )
        .await?;

        let main = layout::database(root, app);
        if self.has_database && !self.replaces_data {
            let staged = layout::private(root, app).join("local-import-rollback.sqlite");
            remove_file(&staged)?;
            copies::vacuum_into(&snapshot.join("database.sqlite"), &staged)?;
            replace_database_file(&staged, &main)?;
        }
        if !self.has_database {
            remove_database(&main)?;
        }
        if !self.has_identity {
            remove_database(&layout::identity(root, app))?;
        }
        if !self.has_sources {
            fs::remove_dir_all(layout::sources(root, app)).or_else(allow_missing)?;
        }
        if self.replaces_data && !self.has_index {
            let directory = layout::files(root, app);
            remove_file(&directory.join("index.json"))?;
            crate::files::invalidate_file_index(&directory);
            forget_unlisted(state, &previous).await?;
        }
        self.sync_installed(root)?;
        Ok(())
    }

    fn check_backup(&self, snapshot: &Path) -> Result<()> {
        for (name, expected) in [
            ("database.sqlite", self.has_database),
            ("identity.sqlite", self.replaces_data && self.has_identity),
            ("files.tar", self.has_file_archive),
            (crate::usage::USAGE_DATABASE, self.has_usage),
        ] {
            ensure!(
                snapshot.join(name).try_exists()? == expected,
                "The local import backup does not match the record for {name}."
            );
        }
        Ok(())
    }

    pub(crate) fn sync_installed(&self, root: &Path) -> Result<()> {
        let app = &self.previous.id;
        for path in [
            layout::sources(root, app),
            layout::dist(root, app),
            layout::server(root, app),
        ] {
            if path.try_exists()? {
                sync_tree(&path)?;
            }
        }
        for base in [
            layout::database(root, app),
            layout::identity(root, app),
            layout::usage(root, app),
        ] {
            for path in sqlite_paths(&base) {
                match fs::File::open(&path) {
                    Ok(file) => file.sync_all()?,
                    Err(error) => allow_missing(error)?,
                }
            }
        }
        if self.replaces_data && layout::files(root, app).try_exists()? {
            sync_tree(&layout::files(root, app))?;
        }
        for path in [
            layout::settings(root, app),
            layout::record(root, app),
            layout::data(root, app),
            layout::private(root, app),
            layout::folder(root, app),
        ] {
            if path.try_exists()? {
                fs::File::open(&path)?.sync_all()?;
            }
        }
        Ok(())
    }

    pub(super) fn retire(&self, root: &Path) -> Result<()> {
        copies::operation::retire_local_import(root, self.id())?;
        remove_record(&marker(root, &self.previous.id))
    }
}

fn marker(root: &Path, app: &str) -> PathBuf {
    layout::private(root, app).join(MARKER)
}

pub(crate) fn in_progress(root: &Path, app: &str) -> bool {
    crate::runtime::valid_app_id(app) && marker(root, app).try_exists().unwrap_or(true)
}

fn write_record(path: &Path, record: &Record) -> Result<()> {
    let temp = path.with_extension("tmp");
    fs::write(&temp, serde_json::to_vec(record)?)?;
    fs::File::open(&temp)?.sync_all()?;
    fs::rename(temp, path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn remove_record(path: &Path) -> Result<()> {
    remove_file(path)?;
    fs::File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn pending(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut imports = Vec::new();
    for entry in fs::read_dir(layout::apps(root))? {
        let entry = entry?;
        let Some(app) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !entry.file_type()?.is_dir() || !crate::runtime::valid_app_id(&app) {
            continue;
        }
        let path = marker(root, &app);
        if path.try_exists()? {
            imports.push((app, path));
        }
    }
    Ok(imports)
}

pub(crate) fn require_local_imports_resolved(root: &Path) -> Result<()> {
    if let Some((app, _)) = pending(root)?.first() {
        anyhow::bail!(
            "App {app} has an unfinished local import. Recover it with the original storage configuration before enabling installation storage."
        );
    }
    Ok(())
}

pub(crate) async fn recover_local_imports(state: &AppState) -> Result<()> {
    for (app, path) in pending(&state.data_root)? {
        let result = async {
            let Record::Ready(import) = serde_json::from_slice(&fs::read(&path)?)? else {
                return remove_record(&path);
            };
            let id = uuid::Uuid::parse_str(import.id())?;
            ensure!(
                import.version == 1 && import.previous.id == app && id.to_string() == import.id(),
                "The local import record does not match the app."
            );
            if !import.is_confirmed(&state.data_root)? {
                let path = layout::backups(&state.data_root, &app).join(format!("{id}.json"));
                let backup: DatabaseBackup = serde_json::from_slice(&fs::read(path)?)?;
                ensure!(
                    backup.id == import.backup
                        && backup.key == import.backup
                        && backup.holds.iter().any(|part| part == HOLDS_DATA)
                            == import.replaces_data,
                    "The local import record does not match the backup."
                );
                let identity = Identity::acquire(state, &app).await;
                copies::Pending::during_local_import(
                    import.id(),
                    import.rollback(state, &backup, &identity),
                )
                .await?;
            }
            import.retire(&state.data_root)?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        result.with_context(|| format!("Could not recover the local import for app {app}."))?;
    }
    Ok(())
}

pub(crate) fn delete_confirmation(db: &rusqlite::Connection, app: &str) -> Result<()> {
    if crate::table_exists(db, CONFIRMATIONS)? {
        db.execute("DELETE FROM installation_local_imports WHERE app=?1", [app])?;
    }
    Ok(())
}

fn sync_tree(path: &Path) -> Result<()> {
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        for entry in fs::read_dir(path)? {
            sync_tree(&entry?.path())?;
        }
    } else {
        ensure!(
            kind.is_file(),
            "Local import requires regular files at {}.",
            path.display()
        );
    }
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

fn sqlite_paths(base: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["", "-wal", "-shm", "-journal"]
        .into_iter()
        .map(move |suffix| {
            let mut path = base.as_os_str().to_owned();
            path.push(suffix);
            path.into()
        })
}

fn remove_database(base: &Path) -> io::Result<()> {
    crate::app_db::forget(base);
    for path in sqlite_paths(base) {
        remove_file(&path)?;
    }
    Ok(())
}

fn remove_file(path: &Path) -> io::Result<()> {
    fs::remove_file(path).or_else(allow_missing)
}

fn allow_missing(error: io::Error) -> io::Result<()> {
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}
