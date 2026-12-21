use super::*;

static READY: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(crate) fn queue_revocation(root: &Path, entry: &recovery::Entry) -> Result<()> {
    if !selected() {
        return Ok(());
    }
    let c = Config::read()?;
    let id = c.check(root)?;
    authority::append(root, &c, &id, entry)?;
    READY.notify_one();
    Ok(())
}

pub(super) fn spawn(root: PathBuf) {
    tokio::spawn(async move {
        loop {
            let path = root.clone();
            let result = tokio::spawn(async move {
                let c = Config::read()?;
                let id = c.check(&path)?;
                flush_revocations(&path, &c, &id).await
            })
            .await
            .context("Revocation worker stopped")
            .and_then(|r| r);
            let delay = match result {
                Ok(()) => 60,
                Err(error) => {
                    eprintln!("Disk revocation pending: {error:#}");
                    5
                }
            };
            tokio::select! {
                _=READY.notified()=>{},
                _=tokio::time::sleep(Duration::from_secs(delay))=>{}
            }
        }
    });
}

pub(super) async fn flush_revocations(root: &Path, c: &Config, id: &str) -> Result<()> {
    if c.scope == "assets" {
        return Ok(());
    }
    let source = c.source(id)?;
    let Source::S3 {
        client,
        bucket,
        prefix,
    } = &source
    else {
        bail!("Expected S3.");
    };
    loop {
        let h = authority::check(root, c, id)?;
        if h.sent == h.number {
            return Ok(());
        }
        let seq = h.sent + 1;
        let (sealed, _, _) = authority::record(&authority::database(root)?, c, &h, seq)?;
        let name = format!("{seq:020}");
        konae_backup::blocks::append_record(&source, "revocations", &name, &sealed).await?;
        ensure!(
            read_s3_bytes(client, bucket, &format!("{prefix}revocations/{name}")).await? == sealed,
            "Remote revocation differs."
        );
        let mut db = authority::database(root)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut current = authority::head(&tx, c)?;
        ensure!(
            current.owner == id && current.sent == h.sent,
            "Revocation writer changed."
        );
        current.sent = seq;
        authority::save(&tx, c, &current)?;
        tx.commit()?;
    }
}
