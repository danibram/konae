use super::*;
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

const DATABASE: &str = "authority.sqlite";
pub(super) const POSITION: &str = ".disk-position";
const HOLD: &str = "diskReview";

#[derive(Serialize, Deserialize)]
pub(super) struct Head {
    pub lineage: String,
    pub owner: String,
    pub volume: String,
    pub number: u64,
    pub digest: String,
    pub sent: u64,
}

#[derive(Serialize, Deserialize)]
struct Review {
    parent: String,
    destination: String,
    position: Position,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Position {
    lineage: String,
    number: u64,
    digest: String,
}

pub(super) fn directory(root: &Path) -> Result<PathBuf> {
    let path = PathBuf::from(
        std::env::var_os("KONAE_STORAGE_AUTHORITY_DIR")
            .context("Set KONAE_STORAGE_AUTHORITY_DIR to a separate persistent directory.")?,
    );
    ensure!(path.is_absolute(), "Use an absolute authority directory.");
    let dir = path
        .canonicalize()
        .context("Mount the authority directory before starting Konae.")?;
    let data = root.canonicalize()?;
    ensure!(
        dir.is_dir() && !dir.starts_with(&data) && !data.starts_with(&dir),
        "Keep the authority directory separate from the data volume."
    );
    Ok(dir)
}

pub(super) fn lock(root: &Path) -> Result<fs::File> {
    let file = fs::File::open(directory(root)?)?;
    file.try_lock()
        .context("Another Kernel holds the disk writer authority. Fence it before handoff.")?;
    Ok(file)
}

#[cfg(unix)]
pub(super) fn identity(path: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let stat = fs::metadata(path)?;
    Ok(format!("{}:{}", stat.dev(), stat.ino()))
}

#[cfg(not(unix))]
pub(super) fn identity(_: &Path) -> Result<String> {
    bail!("Disk replication requires a persistent Unix volume identity.")
}

pub(super) fn database(root: &Path) -> Result<Connection> {
    let path = directory(root)?.join(DATABASE);
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected an existing writer authority."
    );
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    Ok(conn)
}

pub(super) fn initialize(root: &Path, c: &Config, id: &str) -> Result<()> {
    let dir = directory(root)?;
    let path = dir.join(DATABASE);
    crate::private_file_options()
        .write(true)
        .create_new(true)
        .open(&path)
        .context("Use a new authority directory. Never replace an enrolled writer.")?;
    let mut db = database(root)?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE state(singleton INTEGER PRIMARY KEY CHECK(singleton=1), body BLOB NOT NULL);
        CREATE TABLE revocations(seq INTEGER PRIMARY KEY, body BLOB NOT NULL);",
    )?;
    let h = Head {
        lineage: id.into(),
        owner: id.into(),
        volume: identity(root)?,
        number: 0,
        digest: String::new(),
        sent: 0,
    };
    save(&tx, c, &h)?;
    tx.commit()?;
    sync_path(&dir)
}

pub(super) fn save(db: &Connection, c: &Config, h: &Head) -> Result<()> {
    let bytes = c
        .remote
        .key
        .seal("disk-authority-v1", "head", serde_json::to_vec(h)?)?;
    db.execute("INSERT OR REPLACE INTO state VALUES(1,?1)", [bytes])?;
    Ok(())
}

pub(super) fn head(db: &Connection, c: &Config) -> Result<Head> {
    let bytes: Vec<u8> =
        db.query_row("SELECT body FROM state WHERE singleton=1", [], |r| r.get(0))?;
    let raw = c
        .remote
        .key
        .open("disk-authority-v1", "head", &bytes)
        .context("Invalid writer authority.")?;
    let h: Head = serde_json::from_slice(&raw)?;
    ensure!(
        h.sent <= h.number && valid_repository(&h.lineage),
        "Invalid authority position."
    );
    Ok(h)
}

pub(super) fn check(root: &Path, c: &Config, id: &str) -> Result<Head> {
    let h = head(&database(root)?, c)?;
    ensure!(
        h.owner == id && h.volume == identity(root)?,
        "This volume is not the active disk writer."
    );
    Ok(h)
}

pub(super) fn position(h: &Head) -> Position {
    Position {
        lineage: h.lineage.clone(),
        number: h.number,
        digest: h.digest.clone(),
    }
}

pub(super) fn capture(stage: &Path, p: &Position) -> Result<()> {
    fs::write(stage.join(POSITION), serde_json::to_vec(p)?)?;
    Ok(())
}

pub(super) fn append(root: &Path, c: &Config, id: &str, entry: &recovery::Entry) -> Result<()> {
    let mut db = database(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut h = head(&tx, c)?;
    ensure!(
        h.owner == id && h.volume == identity(root)?,
        "Disk writer changed."
    );
    h.number = h
        .number
        .checked_add(1)
        .context("Revocation sequence exhausted.")?;
    let bytes = c.remote.key.seal(
        &h.lineage,
        &format!("revocations/{}", h.number),
        serde_json::to_vec(&(&h.digest, entry))?,
    )?;
    h.digest = crate::digest(&bytes);
    tx.execute(
        "INSERT INTO revocations VALUES (?1,?2)",
        params![h.number, bytes],
    )?;
    save(&tx, c, &h)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    c: &Config,
    h: &Head,
    n: u64,
) -> Result<(Vec<u8>, String, recovery::Entry)> {
    let bytes: Vec<u8> = db
        .query_row("SELECT body FROM revocations WHERE seq=?1", [n], |r| {
            r.get(0)
        })
        .context("Missing revocation. Keep the installation in maintenance.")?;
    let value = c
        .remote
        .key
        .open(&h.lineage, &format!("revocations/{n}"), &bytes)
        .context("Invalid revocation.")?;
    let (parent, entry) = serde_json::from_slice(&value)?;
    Ok((bytes, parent, entry))
}

fn replay(
    db: &Connection,
    c: &Config,
    h: &Head,
    p: &Position,
    root: &Path,
    installation: &Installation,
) -> Result<()> {
    ensure!(
        p.lineage == h.lineage && p.number <= h.number,
        "Wrong or stale revocation authority."
    );
    let mut digest = String::new();
    let mut entries = Vec::new();
    for n in 1..=h.number {
        let (bytes, parent, entry) = record(db, c, h, n)?;
        ensure!(parent == digest, "Incomplete revocation history.");
        digest = crate::digest(&bytes);
        if n == p.number {
            ensure!(
                digest == p.digest,
                "Revocation history differs from the restored point."
            );
        }
        if n > p.number {
            entries.push(entry);
        }
    }
    ensure!(
        digest == h.digest,
        "Revocation history differs from its signed head."
    );
    recovery::reconcile(root, installation, &entries)?;
    Ok(())
}

pub(super) fn hold(
    root: &Path,
    stage: &Path,
    c: &Config,
    destination: &str,
    installation: &Installation,
) -> Result<()> {
    let db = database(root)?;
    let h = head(&db, c)?;
    let position: Position = serde_json::from_slice(&fs::read(stage.join(POSITION))?)?;
    replay(&db, c, &h, &position, stage, installation)?;
    fs::remove_file(stage.join(POSITION))?;
    let review = Review {
        parent: h.owner,
        destination: destination.into(),
        position,
    };
    let sealed = c
        .remote
        .key
        .seal(destination, HOLD, serde_json::to_vec(&review)?)?;
    fs::write(
        stage.join(recovery::HOLD_FILE),
        serde_json::to_vec(&json!({
        "reason":"Review application permissions and reconcile with the enrolled authority before reopening.",
        "at":now_ms(), HOLD:sealed}))?,
    )?;
    Ok(())
}

pub(crate) fn promote(root: &Path, installation: &Installation, source: &Path) -> Result<()> {
    let c = Config::read()?;
    let id = c.check(root)?;
    ensure!(
        source.canonicalize()? == directory(root)?,
        "Use the enrolled authority directory."
    );
    let hold: Value = serde_json::from_slice(&fs::read(root.join(recovery::HOLD_FILE))?)?;
    let sealed: Vec<u8> = serde_json::from_value(hold[HOLD].clone())?;
    let review: Review = serde_json::from_slice(
        &c.remote
            .key
            .open(&id, HOLD, &sealed)
            .context("Invalid disk restore hold.")?,
    )?;
    let mut db = database(root)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut h = head(&tx, &c)?;
    ensure!(
        review.destination == id && (h.owner == review.parent || h.owner == id),
        "Another volume has already taken over. Restore again from the active history."
    );
    replay(&tx, &c, &h, &review.position, root, installation)?;
    h.owner = id;
    h.volume = identity(root)?;
    h.sent = 0;
    save(&tx, &c, &h)?;
    tx.commit()?;
    Ok(())
}
