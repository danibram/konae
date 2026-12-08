use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn private_dir_builder() -> fs::DirBuilder {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
}

pub fn private_file_options() -> fs::OpenOptions {
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

pub(crate) struct TemporaryDirectory(pub(crate) PathBuf);

impl TemporaryDirectory {
    pub(crate) fn create_with_parents(root: &Path, prefix: &str) -> io::Result<Self> {
        fs::create_dir_all(root)?;
        Self::create(root, prefix)
    }

    pub(crate) fn create(root: &Path, prefix: &str) -> io::Result<Self> {
        let path = root.join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn commit_synced_file(file: fs::File, staging: &Path, target: &Path) -> io::Result<()> {
    file.sync_all()?;
    drop(file);
    fs::rename(staging, target)?;
    fs::File::open(target.parent().expect("a staged write has a parent directory"))?.sync_all()
}

pub(crate) struct TemporaryFile(pub(crate) PathBuf);

impl TemporaryFile {
    pub(crate) fn create(path: PathBuf) -> io::Result<(Self, fs::File)> {
        let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
        Ok((Self(path), file))
    }

    pub(crate) async fn create_async(path: PathBuf) -> anyhow::Result<(Self, tokio::fs::File)> {
        let (staged, file) = tokio::task::spawn_blocking(move || Self::create(path)).await??;
        Ok((staged, tokio::fs::File::from_std(file)))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
