use std::{path::PathBuf, sync::Arc};

#[cfg(any(test, feature = "testing"))]
use std::path::Path;

use aws_sdk_s3::Client as S3Client;
use tokio::sync::RwLock;

use crate::{
    accounts, app_data::LockMap, copies, deployments::LiveDeployments, execution, file_store, functions, installation,
    limits::Guards, runtime,
};

#[derive(Clone)]
pub struct AppState {
    pub execution_mode: execution::ExecutionMode,
    pub deployments: Arc<RwLock<LiveDeployments>>,
    pub db_locks: LockMap,
    pub app_recovery: crate::app_recovery::AppRecovery,
    pub(crate) pending_views: crate::usage::PendingViews,
    pub app_lifecycle: crate::app_lifecycle::AppLifecycle,
    pub copy_s3: Option<(S3Client, String)>,
    pub data_root: PathBuf,
    pub files: file_store::Files,
    pub copies: Arc<copies::CopyStatus>,
    pub public_origin: String,
    pub own_origins: Vec<String>,
    pub host_suffix: String,
    pub reserved_host_namespace: Option<String>,
    pub path_origin: Option<String>,
    pub guards: Arc<Guards>,
    pub accounts: accounts::AccountSettings,
    pub installation: Arc<installation::Installation>,
    pub audit: Option<runtime::AuditSink>,
    pub functions: Arc<functions::runtime::Runtime>,
    pub(crate) email_webhooks: Arc<crate::file_intake::EmailWebhooks>,
    pub(crate) ocr: crate::ocr::OcrAdapter,
    pub(crate) documents: crate::documents::Renderer,
    pub dispatcher: Arc<execution::Dispatcher>,
    pub otlp: Option<functions::otlp::Exporter>,
}

impl AppState {
    pub async fn shutdown_exporters(&self) {
        self.copies.shutdown().await;
        // A bootstrap or enrollment can install writers before the first
        // request creates a lifecycle slot. Seal admission, drain all handles,
        // then close the actual resident databases after a single Usage flush.
        let mut drained = true;
        if let Err(error) = self.app_lifecycle.drain_all(|_| async { Ok(()) }).await {
            drained = false;
            eprintln!("Could not drain durable apps during shutdown: {error:#}");
        }
        if let Err(error) = drain_usage().await {
            drained = false;
            eprintln!("Could not drain remaining Usage during shutdown: {error:#}");
        }
        if let Err(error) = self.pending_views.checkpoint(self).await {
            eprintln!("Could not checkpoint deferred page views: {error:#}");
        }
        use futures_util::{StreamExt, stream};
        let mut closing = stream::iter(self.app_recovery.resident_apps())
            .map(|app| async move {
                let closed = if self.app_recovery.ensure_available(&app).is_ok() {
                    self.release_resident_app(&app, false).await
                } else {
                    self.app_recovery.uninstall_app(&app).await
                };
                (app, closed)
            })
            .buffer_unordered(4);
        while let Some((app, closed)) = closing.next().await {
            if let Err(error) = closed {
                drained = false;
                eprintln!("Could not close durable app {app} during shutdown: {error:#}");
            }
        }
        if drained && let Err(error) = self.app_recovery.close_installation().await {
            eprintln!("Could not cache the installation at shutdown: {error:#}");
        }
        if let Some(exporter) = &self.otlp {
            exporter.shutdown().await;
        }
    }

    pub async fn open_app(&self, app: &str) -> anyhow::Result<Option<crate::app_lifecycle::AppHandle>> {
        if !self.app_recovery.protects(app) {
            return Ok(None);
        }
        anyhow::ensure!(crate::app_recovery::storage::valid_app_identity(app), "The requested store is not an app.");
        if !crate::installation::app_catalog::enabled(self) {
            self.app_recovery.ensure_available(app)?;
            return Ok(None);
        }
        let lifecycle = self.app_lifecycle.clone();
        let state = self.clone();
        let id = app.to_owned();
        let handle = lifecycle
            .acquire(
                app,
                || async { crate::installation::app_catalog::is_deleted(self, app).await },
                || async move {
                    let ordinary = state.app_recovery.ordinary_reopen(&id);
                    if let Err(failure) =
                        Box::pin(crate::server::startup::open_storage_app(&state, &id, ordinary)).await
                    {
                        if let Err(cleanup) = state.app_recovery.abort_open(&id, ordinary).await {
                            return Err(
                                failure.context(format!("Failed to close app {id} after opening failed: {cleanup:#}"))
                            );
                        }
                        return Err(failure);
                    }
                    Ok(())
                },
            )
            .await?;
        Ok(Some(handle))
    }

    /// One installation timer examines resident writers only. Dormant catalog
    /// entries never cause an app open, an SQLite query or an S3 request.
    pub(crate) fn start_app_closer(&self, idle: Option<std::time::Duration>) -> tokio_util::sync::DropGuard {
        let stop = tokio_util::sync::CancellationToken::new();
        let state = self.clone();
        let guard = stop.clone().drop_guard();
        tokio::spawn(async move {
            let longest = std::time::Duration::from_secs(5);
            let period = idle.map_or(longest, |idle| idle.min(longest));
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tokio::time::sleep(period) => {
                        state.close_failed_apps().await;
                        if let Some(idle) = idle { state.close_idle_apps(idle).await; }
                    }
                }
            }
        });
        guard
    }

    pub(crate) async fn close_idle_apps(&self, idle: std::time::Duration) {
        crate::app_data::connection::close_idle(&crate::layout::apps(&self.data_root), idle);
        self.functions.close_idle_resources(idle).await;
        // The legacy single-app DURABILITY writer has a different lease policy.
        if !crate::installation::app_catalog::enabled(self) {
            return;
        }
        self.close_idle_writers(idle).await;
    }

    /// The next request reopens each app from its confirmed S3 history.
    async fn close_failed_apps(&self) {
        if !crate::installation::app_catalog::enabled(self) {
            return;
        }
        let failed = self.app_recovery.failed_apps().await;
        self.close_writers(failed, std::time::Duration::ZERO, true).await;
    }

    pub(crate) async fn close_idle_writers(&self, idle: std::time::Duration) {
        self.close_writers(self.app_recovery.resident_apps(), idle, false).await;
    }

    async fn close_writers(&self, apps: Vec<String>, idle: std::time::Duration, failed: bool) {
        use futures_util::{FutureExt, StreamExt, stream};
        stream::iter(apps)
            .for_each_concurrent(4, |app| async move {
                let result = self
                    .app_lifecycle
                    .close_if_idle(&app, idle, || {
                        let state = self.clone();
                        let id = app.clone();
                        async move {
                            // A first publication can still be finishing after enrollment.
                            let Some(_publication) =
                                crate::AppLock::Publication.acquire(&state, &id, true).now_or_never()
                            else {
                                return Ok(false);
                            };
                            let Some(_serving) = crate::AppLock::Serving.acquire(&state, &id, true).now_or_never()
                            else {
                                return Ok(false);
                            };
                            if let Err(error) = drain_usage().await {
                                eprintln!("Deferring idle close of app {id}: {error:#}");
                                return Ok(false);
                            }
                            state.release_resident_app(&id, failed).await?;
                            if failed {
                                eprintln!("Closed app {id} to reopen it from its confirmed S3 history.");
                            }
                            Ok(true)
                        }
                    })
                    .await;
                if let Err(error) = result {
                    eprintln!("Could not close app {app}: {error:#}");
                }
            })
            .await;
    }

    async fn release_resident_app(&self, app: &str, failed: bool) -> anyhow::Result<()> {
        for path in [
            crate::layout::database(&self.data_root, app),
            crate::layout::identity(&self.data_root, app),
            crate::layout::usage(&self.data_root, app),
            crate::layout::secrets(&self.data_root, app),
        ] {
            crate::app_data::forget(&path);
        }
        self.functions.release_app(app).await;
        if failed {
            return self.app_recovery.abort_open(app, true).await;
        }
        self.app_recovery.evict_app(app).await
    }

    /// Explicit close for operators. Idle closing skips busy apps instead of waiting.
    pub async fn evict_app(&self, app: &str) -> anyhow::Result<()> {
        if !self.app_recovery.protects(app) {
            return Ok(());
        }
        anyhow::ensure!(crate::app_recovery::storage::valid_app_identity(app), "The requested store is not an app.");
        let state = self.clone();
        let id = app.to_owned();
        self.app_lifecycle
            .evict(app, || async move {
                drain_usage().await?;
                state.release_resident_app(&id, false).await
            })
            .await
    }

    pub async fn mark_app_deleted(&self, app: &str) -> anyhow::Result<()> {
        if !self.app_recovery.protects(app) {
            return Ok(());
        }
        anyhow::ensure!(crate::app_recovery::storage::valid_app_identity(app), "The requested store is not an app.");
        let lifecycle = self.app_lifecycle.clone();
        let state = self.clone();
        let id = app.to_owned();
        lifecycle
            .mark_deleted(app, || async move { crate::installation::app_catalog::tombstone(&state, &id).await })
            .await
    }

    /// Call after releasing project and publication locks. An admitted worker
    /// can require either lock to finish before its handle drops.
    pub async fn drain_deleted_app(&self, app: &str) -> anyhow::Result<()> {
        if !self.app_recovery.protects(app) {
            return Ok(());
        }
        anyhow::ensure!(
            crate::installation::app_catalog::is_deleted(self, app).await?,
            "App {app} has no confirmed deletion tombstone."
        );
        let state = self.clone();
        let id = app.to_owned();
        self.app_lifecycle
            .drain(app, || async move {
                drain_usage().await?;
                crate::app_data::forget(&crate::layout::database(&state.data_root, &id));
                crate::app_data::forget(&crate::layout::identity(&state.data_root, &id));
                state.functions.release_app(&id).await;
                state.app_recovery.uninstall_app(&id).await
            })
            .await
    }
}

async fn drain_usage() -> anyhow::Result<()> {
    let drained = tokio::task::spawn_blocking(crate::usage::drain).await?;
    anyhow::ensure!(drained, "Could not drain Usage before closing durable app handles.");
    Ok(())
}

#[cfg(any(test, feature = "testing"))]
impl AppState {
    pub fn for_test(root: &Path) -> Self {
        Self {
            execution_mode: execution::ExecutionMode::Live,
            deployments: Arc::new(RwLock::new(LiveDeployments::default())),
            db_locks: LockMap::default(),
            pending_views: Default::default(),
            app_recovery: crate::app_recovery::AppRecovery::default(),
            app_lifecycle: crate::app_lifecycle::AppLifecycle::default(),
            copy_s3: None,
            files: file_store::Files::local(root),
            data_root: root.into(),
            copies: Default::default(),
            accounts: accounts::AccountSettings::local(),
            public_origin: "http://localhost".into(),
            own_origins: Vec::new(),
            path_origin: None,
            host_suffix: "localhost".into(),
            reserved_host_namespace: None,
            guards: Arc::new(Guards::new(Vec::new())),
            installation: Arc::new(installation::Installation::for_test()),
            audit: None,
            functions: Arc::new(functions::runtime::Runtime::disabled()),
            email_webhooks: Arc::default(),
            ocr: crate::ocr::local(root),
            documents: crate::documents::local_renderer(root),
            dispatcher: Arc::new(execution::Dispatcher::default()),
            otlp: None,
        }
    }
}

impl AppState {
    pub(crate) fn copy_client(&self) -> Option<&S3Client> {
        self.copy_s3.as_ref().map(|(client, _)| client)
    }

    pub(crate) fn copy_bucket(&self) -> &str {
        self.copy_s3.as_ref().map_or("", |(_, bucket)| bucket.as_str())
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn installation_and_auxiliary_stores_cannot_be_opened_as_apps() {
        let state = super::AppState::for_test(std::path::Path::new("."));
        let auxiliary =
            crate::app_recovery::auxiliary::identity("example", crate::app_recovery::auxiliary::Kind::Identity)
                .unwrap();
        for id in [crate::app_recovery::storage::INSTALLATION_ID, &auxiliary] {
            state.app_recovery.mark_dormant(id);
            assert!(state.open_app(id).await.unwrap_err().to_string().contains("not an app"));
            assert!(state.evict_app(id).await.is_err());
            assert!(state.mark_app_deleted(id).await.is_err());
        }
    }
}
