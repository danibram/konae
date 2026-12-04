use std::{
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) async fn create(root: &Path) -> io::Result<Self> {
        let root = root.to_owned();
        tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&root)?;
            let path = root.canonicalize()?.join(uuid::Uuid::new_v4().to_string());
            DirBuilder::new().mode(0o700).create(&path)?;
            Ok(Self(path))
        })
        .await?
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
