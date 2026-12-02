use super::{hex_lower, store, Access, PathScope, Repository, Reservation, Source};
use anyhow::{ensure, Context, Result};
use std::collections::{HashMap, HashSet};

struct Plan {
    points: Vec<String>,
    objects: Vec<String>,
    abandoned: Vec<String>,
}

impl Repository<'_> {
    pub async fn prune(&self, scope: &dyn PathScope, now: u64, current: &str) -> Result<usize> {
        let guard = Reservation::acquire(self.source, Access::Collect).await?;
        match self.mark(scope, now, current, &guard).await {
            Ok(plan) => plan.sweep(self.source, guard).await,
            Err(error) => {
                guard.release().await?;
                Err(error)
            }
        }
    }

    async fn mark(&self, scope: &dyn PathScope, now: u64, current: &str, guard: &Reservation) -> Result<Plan> {
        let store::Roots { points, abandoned } = store::roots(self.source).await?;
        ensure!(
            points.iter().any(|id| id == current),
            "The destination omitted the published point."
        );
        let mut expired: HashSet<_> = crate::expired_copies(&points, now).into_iter().collect();
        expired.remove(current);
        let mut reachable = HashMap::new();
        for id in &points {
            let point = self
                .read_point(id, scope, guard)
                .await
                .with_context(|| format!("Cannot prune with unreadable point {id}"))?;
            if expired.contains(id) {
                continue;
            }
            for (address, size) in point.object_sizes() {
                ensure!(
                    reachable
                        .insert(address.to_owned(), size)
                        .is_none_or(|old| old == size),
                    "Retained points disagree on a block length."
                );
            }
        }

        let mut objects = Vec::new();
        for entry in store::list(self.source, "objects").await? {
            ensure!(
                hex_lower(&entry.name, 64) || store::temporary(self.source, &entry.name),
                "Unknown v3 object name."
            );
            if let Some(size) = reachable.remove(&entry.name) {
                ensure!(entry.size == size, "Retained block has the wrong length.");
            } else if now.saturating_sub(entry.modified_ms) >= crate::DAY_MS {
                objects.push(entry.name);
            }
        }
        ensure!(
            reachable.is_empty(),
            "The destination omitted {} retained blocks.",
            reachable.len()
        );
        Ok(Plan {
            points: expired.into_iter().collect(),
            objects,
            abandoned,
        })
    }
}

impl Plan {
    async fn sweep(self, source: &Source, guard: Reservation) -> Result<usize> {
        #[cfg(test)]
        super::tests::checkpoint("mark");
        for id in self.points.iter().chain(&self.abandoned) {
            store::remove(source, "points", id).await?;
        }
        if !self.points.is_empty() || !self.abandoned.is_empty() {
            store::sync_group(source, "points")?;
        }
        for id in &self.objects {
            store::remove(source, "objects", id).await?;
        }
        if !self.objects.is_empty() {
            store::sync_group(source, "objects")?;
        }
        guard.release().await?;
        Ok(self.points.len())
    }
}
