#[cfg(feature = "s3")]
use super::store;
use super::Source;
use anyhow::{Context, Result};
use std::fs::File;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Read,
    Publish,
    Collect,
}

pub(super) struct Reservation {
    lock: Option<Lock>,
    #[cfg(feature = "s3")]
    access: Access,
}

enum Lock {
    Directory(File),
    #[cfg(feature = "s3")]
    Remote {
        client: aws_sdk_s3::Client,
        bucket: String,
        key: String,
    },
}

impl Reservation {
    pub(super) async fn acquire(source: &Source, access: Access) -> Result<Self> {
        let exclusive = access == Access::Collect;
        match source {
            Source::Directory(root) => {
                let file = File::open(root)?;
                if exclusive {
                    file.try_lock()
                } else {
                    file.try_lock_shared()
                }
                .context("The repository is busy or cannot lock its directory.")?;
                Ok(Self::new(Lock::Directory(file), access))
            }
            #[cfg(feature = "s3")]
            Source::S3 {
                client,
                bucket,
                prefix,
            } => {
                let group = if exclusive { "collectors" } else { "users" };
                let name = uuid::Uuid::new_v4().to_string();
                anyhow::ensure!(
                    store::put(source, group, &name, b"1").await?,
                    "S3 reservation name already exists."
                );
                let key = format!("{prefix}{group}/{name}");
                let reservation = Self::new(Lock::Remote {
                    client: client.clone(),
                    bucket: bucket.clone(),
                    key: key.clone(),
                }, access);
                let check = async {
                    let collectors =
                        crate::list_s3_keys(client, bucket, &format!("{prefix}collectors/"))
                            .await?;
                    anyhow::ensure!(
                        collectors.iter().all(|k| exclusive && k == &key),
                        "The repository has a collector reservation."
                    );
                    if exclusive {
                        anyhow::ensure!(
                            collectors.contains(&key),
                            "S3 omitted the collector's reservation."
                        );
                        let users =
                            crate::list_s3_keys(client, bucket, &format!("{prefix}users/")).await?;
                        anyhow::ensure!(
                            users.is_empty(),
                            "The repository has active reader or writer reservations."
                        );
                    }
                    Ok(())
                }
                .await;
                if let Err(e) = check {
                    reservation.release().await?;
                    return Err(e);
                }
                Ok(reservation)
            }
        }
    }

    fn new(lock: Lock, _access: Access) -> Self {
        Self { lock: Some(lock), #[cfg(feature = "s3")] access: _access }
    }

    pub(super) async fn release(mut self) -> Result<()> {
        if let Some(lock) = self.lock.take() {
            lock.release().await?;
        }
        Ok(())
    }
}

impl Lock {
    async fn release(self) -> Result<()> {
        match self {
            Self::Directory(file) => drop(file),
            #[cfg(feature = "s3")]
            Self::Remote {
                client,
                bucket,
                key,
            } => {
                client
                    .delete_object()
                    .bucket(bucket)
                    .key(&key)
                    .send()
                    .await
                    .with_context(|| format!("Could not release reservation {key}"))?;
            }
        }
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        #[cfg(feature = "s3")]
        if self.access == Access::Read
            && let Some(remote @ Lock::Remote { .. }) = self.lock.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move {
                if let Err(error) = remote.release().await {
                    eprintln!("Could not close v3 reader: {error:#}");
                }
            });
        }
    }
}
