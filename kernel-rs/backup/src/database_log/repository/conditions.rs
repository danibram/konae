use super::*;

pub(super) const PROBES: &str = "condition-probes/";
const RIVAL_WRITERS: usize = 8;

impl Repository {
    pub async fn require_enforced_conditions(&self) -> Result<()> {
        let key = format!("{PROBES}{}", id());
        let enforced = self.enforces_conditions(&key).await;
        let name = format!("{}/{key}", self.scope);
        if let Err(failure) = self.client.delete_object().bucket(&self.bucket).key(&name).send().await {
            eprintln!("Could not remove {name} from bucket {}: {:#}", self.bucket, anyhow::Error::from(failure));
        }
        ensure!(
            enforced.with_context(|| format!("Could not check whether bucket {} enforces conditional writes.", self.bucket))?,
            "The S3 store of bucket {} accepted a conditional write that it had to reject. Two Kernels could overwrite each other's confirmed saves there. Use a store that enforces If-Match and If-None-Match.",
            self.bucket
        );
        Ok(())
    }

    async fn enforces_conditions(&self, key: &str) -> Result<bool> {
        self.accepts(key, "created", None).await?;
        let created = self.client.head_object().bucket(&self.bucket).key(format!("{}/{key}", self.scope)).send().await?;
        let etag = created.e_tag().context("The S3 store returned no ETag.")?;
        let (recreated, replaced) = tokio::try_join!(
            self.accepts(key, "created again", None),
            try_join_all((0..RIVAL_WRITERS).map(|_| self.accepts(key, "replaced", Some(etag)))),
        )?;
        Ok(!recreated && replaced.into_iter().filter(|accepted| *accepted).count() <= 1)
    }

    async fn accepts(&self, key: &str, body: &str, etag: Option<&str>) -> Result<bool> {
        match self.prepare_conditional_put(key, body.into(), etag)?.send().await {
            Ok(_) => Ok(true),
            Err(failure) if matches!(crate::s3_status(&failure), Some(409 | 412)) => Ok(false),
            Err(failure) => Err(failure.into()),
        }
    }
}
