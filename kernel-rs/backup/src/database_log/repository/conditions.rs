use super::*;
use futures_util::FutureExt;

pub(super) const PROBES: &str = "condition-probes/";
const RIVAL_WRITERS: usize = 8;

impl Repository {
    pub async fn require_enforced_conditions(&self) -> Result<()> {
        let key = format!("{PROBES}{}", id());
        let enforced = self.enforces_conditions(&key).await;
        let name = format!("{}/{key}", self.scope);
        if let Err(failure) = self.client.delete_object().bucket(&self.bucket).key(&name).send().boxed().await {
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
        let first = self.probe_etag(key).await?;
        let recreated = self.accepts(key, "created again", None).await?;
        self.accepts(key, "replaced", Some(&first)).await?;
        let seen_by_rivals = join_all((0..RIVAL_WRITERS).map(|_| self.probe_etag(key))).await;
        let current = seen_by_rivals.into_iter().flatten().next().context("The S3 store did not return the replaced object.")?;
        ensure!(current != first, "The S3 store did not replace an object whose ETag matched.");
        let replaced_late = self.accepts(key, "replaced late", Some(&first)).await?;
        if recreated || replaced_late {
            return Ok(false);
        }
        let rivals = join_all((0..RIVAL_WRITERS).map(|_| self.accepts(key, "raced", Some(&current)))).await;
        let accepted = rivals.iter().filter(|answer| matches!(answer, Ok(true))).count();
        if accepted <= 1 && !rivals.iter().any(|answer| matches!(answer, Ok(false))) {
            let failure = rivals.into_iter().find_map(Result::err).context("The S3 store answered no rival write.")?;
            return Err(failure).context("The S3 store refused no rival write.");
        }
        Ok(accepted <= 1)
    }

    async fn probe_etag(&self, key: &str) -> Result<String> {
        let stored = self.client.head_object().bucket(&self.bucket).key(format!("{}/{key}", self.scope)).send().boxed().await?;
        Ok(stored.e_tag().context("The S3 store returned no ETag.")?.to_owned())
    }

    async fn accepts(&self, key: &str, body: &str, etag: Option<&str>) -> Result<bool> {
        match self.prepare_conditional_put(key, body.into(), etag)?.send().boxed().await {
            Ok(_) => Ok(true),
            Err(failure) if matches!(crate::s3_status(&failure), Some(409 | 412)) => Ok(false),
            Err(failure) => Err(failure.into()),
        }
    }
}
