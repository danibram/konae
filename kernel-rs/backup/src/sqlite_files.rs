use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::SqliteSnapshot;

pub(crate) fn decode_page_size(encoded: [u8; 2]) -> u32 {
    match u16::from_be_bytes(encoded) {
        1 => 65536,
        size => u32::from(size),
    }
}

pub(crate) fn page_size_valid(size: u32) -> bool {
    (512..=65536).contains(&size) && size.is_power_of_two()
}

pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

const WAL_SUFFIXES: [&str; 2] = ["-wal", "-shm"];

fn sidecar_suffixes() -> impl Iterator<Item = &'static str> {
    WAL_SUFFIXES.into_iter().chain(["-journal"])
}

pub fn sidecar_base(path: &str) -> Option<&str> {
    sidecar_suffixes().find_map(|suffix| path.strip_suffix(suffix))
}

pub fn wal_sidecars(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    WAL_SUFFIXES.into_iter().map(|suffix| with_suffix(path, suffix))
}

pub fn sidecars(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    sidecar_suffixes().map(|suffix| with_suffix(path, suffix))
}

pub fn paths(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(path.to_owned()).chain(sidecars(path))
}

pub fn remove_database(path: &Path) -> io::Result<()> {
    paths(path).try_for_each(|file| remove_if_present(&file))
}

pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn integrity_check(connection: &rusqlite::Connection) -> rusqlite::Result<String> {
    connection.query_row("PRAGMA integrity_check", [], |row| row.get(0))
}

pub(crate) fn check_image(path: &Path) -> rusqlite::Result<bool> {
    let connection = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let result: String = connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    Ok(result == "ok")
}

pub fn close_image(path: &Path, image: &Path) -> anyhow::Result<()> {
    SqliteSnapshot::pin(path)?.materialize(image, || Ok(()))?;
    for sidecar in sidecars(path) {
        if sidecar.try_exists()? {
            fs::remove_file(sidecar)?;
        }
    }
    fs::rename(image, path)?;
    Ok(())
}
