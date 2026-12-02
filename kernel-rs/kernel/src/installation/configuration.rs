use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::database;
use crate::app_recovery::StorageConfig;

const FILES: &[&str] = &["ftp.json", "mcp-app-clients.json", "mail-key"];
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    files: BTreeMap<String, Vec<u8>>,
}

fn install(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS installation_configuration (
        id INTEGER PRIMARY KEY CHECK(id=1), reference TEXT NOT NULL)",
    )?;
    Ok(())
}

fn validate(snapshot: &Snapshot) -> Result<()> {
    ensure!(
        snapshot.version == 1,
        "Unsupported installation configuration snapshot."
    );
    ensure!(
        !snapshot.files.contains_key("ftps.json"),
        "Saved configuration contains legacy ftps.json. Convert it explicitly to ftp.json and confirm a new snapshot; the saved bytes have not been changed."
    );
    let mut total = 0usize;
    for (name, bytes) in &snapshot.files {
        ensure!(
            FILES.contains(&name.as_str()),
            "Unknown installation configuration filename."
        );
        total = total
            .checked_add(bytes.len())
            .context("Installation configuration is too large.")?;
        ensure!(
            total <= MAX_BYTES,
            "Installation configuration exceeds 64 MiB."
        );
        if name != "mail-key" {
            serde_json::from_slice::<serde_json::Value>(bytes)
                .with_context(|| format!("Installation configuration {name} is not valid JSON."))?;
        }
    }
    Ok(())
}

fn capture(root: &Path) -> Result<Snapshot> {
    ensure!(
        !root.join("ftps.json").try_exists()?,
        "Legacy ftps.json must be explicitly renamed or converted to ftp.json before confirming configuration."
    );
    let mut files = BTreeMap::new();
    let mut remaining = MAX_BYTES;
    for name in FILES {
        let path = root.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_file(),
            "Installation configuration {name} must be a regular file."
        );
        let mut bytes = Vec::new();
        fs::File::open(&path)?
            .take((remaining + 1) as u64)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= remaining,
            "Installation configuration exceeds 64 MiB."
        );
        remaining -= bytes.len();
        files.insert((*name).to_owned(), bytes);
    }
    let snapshot = Snapshot { version: 1, files };
    validate(&snapshot)?;
    Ok(snapshot)
}

pub async fn preserve(root: &Path, config: &StorageConfig) -> Result<()> {
    let snapshot = capture(root)?;
    let reference = config
        .repository("installation")?
        .put_source_object(&serde_json::to_vec(&snapshot)?)
        .await?;
    let mut connection = database::open(root)?;
    let transaction = connection.transaction()?;
    install(&transaction)?;
    transaction.execute(
        "INSERT INTO installation_configuration(id,reference) VALUES(1,?1)
        ON CONFLICT(id) DO UPDATE SET reference=excluded.reference",
        [&reference],
    )?;
    transaction.commit()?;
    let observed: String = connection.query_row(
        "SELECT reference FROM installation_configuration WHERE id=1",
        [],
        |row| row.get(0),
    )?;
    ensure!(
        observed == reference,
        "Installation configuration reference was not retained."
    );
    connection.verify_read()
}

fn saved_reference(root: &Path) -> Result<Option<String>> {
    let connection = database::open_with_flags(
        database::path(root),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let reference = if crate::table_exists(&connection, "installation_configuration")? {
        Some(connection.query_row(
            "SELECT reference FROM installation_configuration WHERE id=1",
            [],
            |row| row.get::<_, String>(0),
        ).optional()?.context("Installation configuration reference is missing.")?)
    } else {
        None
    };
    connection.verify_read()?;
    Ok(reference)
}

async fn load(config: &StorageConfig, reference: &str) -> Result<Snapshot> {
    let bytes = config
        .repository("installation")?
        .read_source_object(reference)
        .await?;
    serde_json::from_slice(&bytes).context("Invalid saved installation configuration.")
}

pub(super) async fn preserve_historical(root: &Path, config: &StorageConfig) -> Result<()> {
    match saved_reference(root)? {
        Some(reference) => {
            let snapshot = load(config, &reference).await
                .context("The historical installation configuration could not be read.")?;
            validate(&snapshot)
        }
        None => preserve(root, config).await,
    }
}

async fn load_saved(root: &Path, config: &StorageConfig) -> Result<Snapshot> {
    let reference = saved_reference(root)?
        .context("Installation has no saved configuration snapshot. Capture its configuration explicitly before recovery.")?;
    load(config, &reference).await
}

pub(super) async fn verify_saved(root: &Path, config: &StorageConfig) -> Result<()> {
    validate(&load_saved(root, config).await?)
}

pub async fn restore(root: &Path, config: &StorageConfig) -> Result<()> {
    materialize(root, &load_saved(root, config).await?)
}

fn materialize(root: &Path, snapshot: &Snapshot) -> Result<()> {
    validate(snapshot)?;
    ensure!(
        !root.join("ftps.json").try_exists()?,
        "Legacy ftps.json must be explicitly renamed or converted before restoring configuration. Its bytes have not been changed."
    );
    for name in FILES {
        if let Ok(metadata) = fs::symlink_metadata(root.join(name)) {
            ensure!(
                metadata.is_file(),
                "Installation configuration {name} must be a regular file."
            );
        }
    }
    let staging = root.join(format!(".installation-config-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&staging)?;
    let _cleanup = Staging(staging.clone());
    for (name, bytes) in &snapshot.files {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(staging.join(name))?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    for name in FILES {
        let destination = root.join(name);
        if !snapshot.files.contains_key(*name) {
            match fs::remove_file(&destination) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
    }
    for (name, bytes) in &snapshot.files {
        fs::rename(staging.join(name), root.join(name))?;
        ensure!(
            fs::read(root.join(name))? == *bytes,
            "Restored installation configuration differs."
        );
    }
    fs::File::open(root)?.sync_all()?;
    Ok(())
}

struct Staging(std::path::PathBuf);
impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> Staging {
        let root = std::env::temp_dir().join(format!("konae-config-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        Staging(root)
    }

    #[test]
    fn legacy_ftp_is_detected_without_discarding_local_or_saved_bytes() -> Result<()> {
        let root = root();
        fs::write(root.0.join("ftps.json"), b"legacy bytes")?;
        assert!(
            capture(&root.0)
                .err()
                .unwrap()
                .to_string()
                .contains("ftps.json")
        );
        let legacy = Snapshot {
            version: 1,
            files: BTreeMap::from([("ftps.json".into(), b"legacy saved bytes".to_vec())]),
        };
        assert!(
            materialize(&root.0, &legacy)
                .unwrap_err()
                .to_string()
                .contains("Convert it explicitly")
        );
        assert_eq!(fs::read(root.0.join("ftps.json"))?, b"legacy bytes");
        assert!(!root.0.join("ftp.json").exists());
        Ok(())
    }

    #[test]
    fn capture_preserves_exact_ftp_bytes() -> Result<()> {
        let root = root();
        let bytes = b"{\n  \"bind\": \"127.0.0.1:2121\"\n}\n";
        fs::write(root.0.join("ftp.json"), bytes)?;
        fs::write(root.0.join("provider-secret"), b"not captured")?;
        let snapshot = capture(&root.0)?;
        assert_eq!(snapshot.files.len(), 1);
        assert_eq!(snapshot.files["ftp.json"], bytes);
        Ok(())
    }

    #[test]
    fn restore_replaces_ftp_and_removes_absent_configuration() -> Result<()> {
        let root = root();
        fs::write(root.0.join("ftp.json"), b"{}")?;
        fs::write(root.0.join("mcp-app-clients.json"), b"{}")?;
        let snapshot = Snapshot {
            version: 1,
            files: BTreeMap::from([("ftp.json".into(), b"{\"bind\":\"saved\"}".to_vec())]),
        };
        materialize(&root.0, &snapshot)?;
        assert_eq!(
            fs::read(root.0.join("ftp.json"))?,
            snapshot.files["ftp.json"]
        );
        assert!(!root.0.join("mcp-app-clients.json").exists());
        materialize(&root.0, &snapshot)?;
        Ok(())
    }

    #[test]
    fn mail_key_is_optional_and_restores_exact_bytes_with_private_permissions() -> Result<()> {
        let original = root();
        let recovered = root();
        assert!(!capture(&original.0)?.files.contains_key("mail-key"));
        let key = b"fixture-internal-mail-key\n";
        fs::write(original.0.join("mail-key"), key)?;
        let snapshot = capture(&original.0)?;
        fs::write(recovered.0.join("mail-key"), b"newly-generated-key")?;
        materialize(&recovered.0, &snapshot)?;
        assert_eq!(fs::read(recovered.0.join("mail-key"))?, key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(recovered.0.join("mail-key"))?
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        Ok(())
    }

    #[test]
    fn invalid_snapshot_does_not_replace_local_files() -> Result<()> {
        let root = root();
        fs::write(root.0.join("ftp.json"), b"{}")?;
        let snapshot = Snapshot {
            version: 1,
            files: BTreeMap::from([("../escape".into(), b"{}".to_vec())]),
        };
        assert!(materialize(&root.0, &snapshot).is_err());
        assert_eq!(fs::read(root.0.join("ftp.json"))?, b"{}");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires isolated loopback S3"]
    async fn encrypted_configuration_recovers_and_failed_reference_commit_keeps_previous_bytes()
    -> Result<()> {
        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(
            endpoint.starts_with("http://127.0.0.1:"),
            "Test requires loopback S3."
        );
        let config = StorageConfig {
            bootstrap: true,
            s3: crate::file_store::S3Settings {
                endpoint,
                region: "us-east-1".into(),
                path_style: true,
                bucket: std::env::var("KONAE_TEST_S3_BUCKET")?,
                access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
            },
            key: std::sync::Arc::new(konae_backup::CopyKey::derive(
                "configuration fixture encryption secret",
            )),
        };
        let original = root();
        let recovered = root();
        let saved = b"{\"bind\":\"original\"}";
        fs::write(original.0.join("ftp.json"), saved)?;
        fs::write(
            original.0.join("mcp-app-clients.json"),
            b"{\"version\":1,\"clients\":[]}",
        )?;
        let mail_key = b"original-internal-mail-key-fixture";
        fs::write(original.0.join("mail-key"), mail_key)?;
        preserve(&original.0, &config).await?;
        let reference = saved_reference(&original.0)?;
        {
            let connection = database::open(&original.0)?;
            connection.execute_batch("CREATE TRIGGER refuse_configuration BEFORE UPDATE ON installation_configuration BEGIN SELECT RAISE(ABORT,'injected failure'); END;")?;
        }
        fs::write(original.0.join("ftp.json"), b"{\"bind\":\"unconfirmed\"}")?;
        assert!(preserve(&original.0, &config).await.is_err());
        assert_eq!(saved_reference(&original.0)?, reference);
        fs::copy(database::path(&original.0), database::path(&recovered.0))?;
        fs::write(
            recovered.0.join("mail-key"),
            b"replacement-key-generated-before-restore",
        )?;
        restore(&recovered.0, &config).await?;
        assert_eq!(fs::read(recovered.0.join("mail-key"))?, mail_key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(recovered.0.join("mail-key"))?
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert_eq!(fs::read(recovered.0.join("ftp.json"))?, saved);
        assert_eq!(
            fs::read(recovered.0.join("mcp-app-clients.json"))?,
            b"{\"version\":1,\"clients\":[]}"
        );
        Ok(())
    }
}
