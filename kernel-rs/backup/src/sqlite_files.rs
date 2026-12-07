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

pub fn sidecars(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    ["-wal", "-shm", "-journal"]
        .into_iter()
        .map(|suffix| with_suffix(path, suffix))
}

pub fn paths(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    std::iter::once(path.to_owned()).chain(sidecars(path))
}

pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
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
