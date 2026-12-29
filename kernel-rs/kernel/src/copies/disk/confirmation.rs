use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{Notify, watch};

pub(super) const SELECTOR: &str = "KONAE_STORAGE_DURABLE_ACTIONS";
const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
pub(crate) struct RequireReplica;

#[derive(Default)]
pub(crate) struct Replica {
    pub(super) stop: OnceLock<watch::Sender<bool>>,
    actions: HashMap<String, HashSet<String>>,
    pending: Mutex<Option<watch::Sender<()>>>,
    wake: Notify,
}

impl Replica {
    pub(crate) fn from_env() -> Result<Self> {
        let Some(value) = crate::optional_env(SELECTOR).context(SELECTOR)? else {
            return Ok(Self::default());
        };
        let scope = crate::optional_env("KONAE_STORAGE_S3_SCOPE")?;
        Self::parse(&value, super::selected(), scope.as_deref().unwrap_or("all"))
    }

    fn parse(value: &str, disk: bool, scope: &str) -> Result<Self> {
        ensure!(
            disk && scope == "all",
            "{SELECTOR} requires KONAE_STORAGE_MODE=disk-async and KONAE_STORAGE_S3_SCOPE=all."
        );
        let mut replica = Self::default();
        for entry in value.split(',') {
            let (app, action) = entry.split_once('/')
                .filter(|(app, action)| {
                    crate::runtime::valid_app_id(app) && crate::actions::shape::valid_name(action)
                })
                .with_context(|| format!("Expected app/action pairs in {SELECTOR}."))?;
            let actions = replica.actions.entry(app.into()).or_default();
            ensure!(actions.insert(action.into()), "Duplicate entry in {SELECTOR}: {entry}.");
        }
        Ok(replica)
    }

    pub(crate) fn requires(&self, app: &str, action: &str) -> bool {
        self.actions.get(app).is_some_and(|names| names.contains(action))
    }

    pub(crate) async fn shutdown(&self) {
        if let Some(stop) = self.stop.get() {
            let _ = stop.send(true);
            stop.closed().await;
        }
    }

    pub(crate) async fn confirm(&self) -> Result<()> {
        self.confirm_within(WAIT).await
    }

    async fn confirm_within(&self, limit: Duration) -> Result<()> {
        let mut receipt = {
            let mut pending = self.pending.lock().unwrap();
            pending.get_or_insert_with(|| {
                self.wake.notify_one();
                watch::Sender::new(())
            }).subscribe()
        };
        tokio::time::timeout(limit, receipt.changed()).await
            .context("Timed out waiting for the disk replica.")?
            .context("The disk replica could not confirm the write.")
    }

    // Only requests already waiting when the worker starts this attempt may use its cut.
    pub(super) async fn attempt<T>(&self, publish: impl Future<Output = Result<T>>) -> Result<T> {
        let waiting = self.pending.lock().unwrap().take();
        let result = publish.await?;
        if let Some(waiting) = waiting {
            let _ = waiting.send(());
        }
        Ok(result)
    }

    pub(super) async fn wait(&self, delay: Duration) {
        let _ = tokio::time::timeout(delay, async {
            loop {
                self.wake.notified().await;
                if self.pending.lock().unwrap().is_some() {
                    return;
                }
            }
        }).await;
    }
}

#[cfg(test)]
mod tests;
