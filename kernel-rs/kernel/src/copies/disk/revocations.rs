use super::*;

const OUTBOX: &str = ".disk-revocations";
const LEDGER: &str = "revocations";

pub(crate) fn queue_revocation(root: &Path, entry: &recovery::Entry) -> Result<()> {
    if !selected() {
        return Ok(());
    }
    let c = Config::read()?;
    if c.scope == "assets" {
        return Ok(());
    }
    let id = c.check(root)?;
    let queue = root.join(OUTBOX);
    crate::private_dir_builder()
        .recursive(true)
        .create(&queue)?;
    sync_path(root)?;
    let name = uuid::Uuid::parse_str(&entry.id)?.to_string();
    let sealed = c
        .remote
        .key
        .seal(&id, &format!("{LEDGER}/{name}"), serde_json::to_vec(entry)?)?;
    let temp = queue.join(format!(".{name}.tmp"));
    let mut file = crate::private_file_options()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    std::io::Write::write_all(&mut file, &sealed)?;
    crate::temporary::commit_synced_file(file, &temp, &queue.join(name))?;
    Ok(())
}

pub(super) async fn flush_revocations(
    root: &Path,
    c: &Config,
    id: &str,
    source: &Source,
) -> Result<()> {
    let queue = root.join(OUTBOX);
    if !queue.try_exists()? {
        return Ok(());
    }
    ensure!(
        c.scope != "assets",
        "Unexpected pending revocations for an assets repository."
    );
    let Source::S3 {
        client,
        bucket,
        prefix,
    } = source
    else {
        bail!("Expected S3.");
    };
    for entry in fs::read_dir(&queue)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("Invalid record name.")?;
        if name.starts_with('.') && name.ends_with(".tmp") {
            continue;
        }
        uuid::Uuid::parse_str(name)?;
        let sealed = fs::read(&path)?;
        ensure!(
            c.remote
                .key
                .open(id, &format!("{LEDGER}/{name}"), &sealed)
                .is_some(),
            "Invalid queued revocation."
        );
        konae_backup::blocks::append_record(source, LEDGER, name, &sealed).await?;
        ensure!(
            read_s3_bytes(client, bucket, &format!("{prefix}{LEDGER}/{name}")).await? == sealed,
            "Remote revocation differs."
        );
        fs::remove_file(path)?;
    }
    sync_path(&queue)
}

pub(super) async fn replay_revocations(
    stage: &Path,
    installation: &Installation,
    c: &Config,
    id: &str,
    source: &Source,
    cut: u64,
) -> Result<()> {
    let Source::S3 {
        client,
        bucket,
        prefix,
    } = source
    else {
        bail!("Expected S3.");
    };
    let prefix = format!("{prefix}{LEDGER}/");
    let mut entries = Vec::new();
    for key in list_s3_keys(client, bucket, &prefix).await? {
        let name = key
            .strip_prefix(&prefix)
            .context("Unexpected revocation path.")?;
        uuid::Uuid::parse_str(name)?;
        let sealed = read_s3_bytes(client, bucket, &key).await?;
        let plain = c
            .remote
            .key
            .open(id, &format!("{LEDGER}/{name}"), &sealed)
            .context("Invalid remote revocation.")?;
        let entry: recovery::Entry = serde_json::from_slice(&plain)?;
        ensure!(name == entry.id, "Revocation identity mismatch.");
        if entry.at >= cut {
            entries.push(entry);
        }
    }
    recovery::reconcile(stage, installation, &entries)?;
    Ok(())
}
