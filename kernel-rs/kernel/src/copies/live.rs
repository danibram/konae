use super::{
    AppState, Source, Staging, Target, cut, layout, run_copy_locked, stage_app_point,
    verify_staged_sessions,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::{path::PathBuf, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    from: String,
    app: String,
    point: String,
}

fn path() -> Result<Option<PathBuf>> {
    let Some(dir) = std::env::var_os("KONAE_LIVE_RESTORE_DIR") else {
        return Ok(None);
    };
    let dir = PathBuf::from(dir);
    let meta = dir.symlink_metadata()?;
    // SAFETY: geteuid takes no arguments and returns the effective user of this process.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        dir.is_absolute() && meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "KONAE_LIVE_RESTORE_DIR must be an absolute private directory owned by the service user."
    );
    Ok(Some(dir.join("restore.sock")))
}

pub(super) async fn request(from: String, app: String, point: String) -> Result<()> {
    let path = path()?.context("Set KONAE_LIVE_RESTORE_DIR on the Kernel and restore command.")?;
    let mut socket = UnixStream::connect(path)
        .await
        .context("Could not reach the running Kernel.")?;
    socket
        .write_all(&serde_json::to_vec(&Request { from, app, point })?)
        .await?;
    socket.shutdown().await?;
    let mut bytes = Vec::new();
    socket.take(65536).read_to_end(&mut bytes).await?;
    let result: Result<serde_json::Value, String> = serde_json::from_slice(&bytes)
        .context("Restore outcome unknown. Check the Kernel before repeating the command.")?;
    println!("{}", result.map_err(anyhow::Error::msg)?);
    Ok(())
}

pub(crate) fn listen(state: &AppState) -> Result<Option<tokio_util::sync::DropGuard>> {
    let Some(path) = path()? else { return Ok(None) };
    if path.try_exists()? {
        ensure!(
            path.symlink_metadata()?.file_type().is_socket(),
            "Unexpected file at restore socket path."
        );
        match std::os::unix::net::UnixStream::connect(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                std::fs::remove_file(&path)?
            }
            _ => bail!("Another Kernel may own the restore socket."),
        }
    }
    let listener = UnixListener::bind(&path)?;
    let shutdown = CancellationToken::new();
    let guard = shutdown.clone().drop_guard();
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                _ = shutdown.cancelled() => break,
                result = listener.accept() => result,
            };
            let mut stream = match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    eprintln!("Live app restore could not accept a connection: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let result = handle(&state, &mut stream).await;
            if let Err(error) = &result {
                eprintln!("Live app restore failed: {error:#}");
            }
            if let Ok(bytes) = serde_json::to_vec(&result.map_err(|error| format!("{error:#}"))) {
                let _ = timeout(Duration::from_secs(5), stream.write_all(&bytes)).await;
            }
        }
    });
    Ok(Some(guard))
}

async fn handle(state: &AppState, stream: &mut UnixStream) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    timeout(
        Duration::from_secs(5),
        stream.take(4097).read_to_end(&mut bytes),
    )
    .await??;
    ensure!(bytes.len() <= 4096, "Invalid restore request.");
    let request: Request = serde_json::from_slice(&bytes)?;
    let directory = if request.from.starts_with("s3://") {
        None
    } else {
        std::fs::canonicalize(&request.from).ok()
    };
    let (target, source) = state
        .copies
        .ledger_targets()
        .iter()
        .find_map(|target| match target {
            Target::BlocksDirectory(dir) if Some(dir) == directory.as_ref() => {
                Some((target, Source::Directory(dir.clone())))
            }
            Target::BlocksS3 { prefix } => {
                let (client, bucket) = state.copy_s3.as_ref()?;
                (format!("s3://{bucket}/{}", prefix.trim_end_matches('/'))
                    == request.from.trim_end_matches('/'))
                .then(|| {
                    (
                        target,
                        Source::S3 {
                            client: client.clone(),
                            bucket: bucket.clone(),
                            prefix: prefix.clone(),
                        },
                    )
                })
            }
            _ => None,
        })
        .context("Use the configured split v3 copy target.")?;
    Box::pin(activate(state, target, &source, &request.app, &request.point)).await
}

async fn activate(
    state: &AppState,
    target: &Target,
    source: &Source,
    app: &str,
    point: &str,
) -> Result<serde_json::Value> {
    use crate::{AppLock, app_recovery::StorageConfig, installation};
    ensure!(
        crate::app_recovery::storage::valid_app_identity(app)
            && super::parse_copy_id(point).is_some(),
        "Specify a valid app and installation copy ID."
    );
    let storage =
        StorageConfig::from_env()?.context("Live restore requires installation storage.")?;
    ensure!(
        !storage.bootstrap,
        "Unset KONAE_STORAGE_BOOTSTRAP before restoring."
    );
    let key = state
        .copies
        .key()
        .context("Restore requires a copy signing key.")?;
    let staged = Staging(std::env::temp_dir().join(format!("konae-live-{}", uuid::Uuid::new_v4())));
    // Keep scheduled copies out of the gap between the safety copy and the swap.
    let mut worker = state.copies.worker.lock().await;
    let reference = stage_app_point(
        source,
        key,
        point,
        app,
        &state.installation,
        &storage,
        &staged.0,
    )
    .await?;
    let handle = state
        .open_app(app)
        .await?
        .context("The app has no durable writer.")?;
    let current = crate::deployment_by_id(state, app)
        .await
        .context("App is not installed.")?;
    ensure!(
        current.project_id == app,
        "A separate project identity requires an offline restore."
    );
    let folder = layout::folder(&staged.0, app);
    if !folder.join("dist").is_dir() {
        let source = layout::folder(&state.data_root, app);
        let portable = crate::app_recovery::build::portable_build(state, &current).await?;
        if let Some(tmp) = &portable {
            tokio::fs::create_dir_all(tmp.0.join(".konae")).await?;
            for path in [layout::SETTINGS_FILE, ".konae/deployment.json"] {
                tokio::fs::copy(source.join(path), tmp.0.join(path)).await?;
            }
            let server = crate::functions::read_artifact(&source.join("server"))?;
            crate::functions::stage(&tmp.0.join("server"), server.as_ref()).await?;
        }
        ensure!(
            crate::deployments::retain_recovered_build(
                portable.as_ref().map(|tmp| tmp.0.as_path()).unwrap_or(&source),
                &folder,
                app
            )
            .await?,
            "This point needs a rebuild. Restore it offline."
        );
    }
    let candidate =
        crate::deployments::load_recovered_deployment(&staged.0, &state.public_origin, app).await?;
    ensure!(
        candidate.project_id == app
            && candidate.hostname == current.hostname
            && candidate.artifact_version == current.artifact_version
            && candidate.released_at == current.released_at,
        "Live restore requires the same publication and hostname. Use offline restore for a different release."
    );
    ensure!(
        !crate::is_private(&current) || crate::is_private(&candidate),
        "This point is from when the app was public, and the app is private now. Live restore does not open a private app."
    );
    drop(handle);
    ensure!(
        tokio::task::spawn_blocking(crate::usage::drain).await?,
        "Cannot drain pending Usage."
    );
    // A copy takes its own per-app barrier. Compare the four history identities
    // and source versions again after admission and publication are exclusive.
    ensure!(
        crate::app_recovery::storage::confirmed_apps_for_copy(&state.data_root)?
            .iter().any(|id| id == app),
        "App {app} is missing from the confirmed catalog."
    );
    let previous = cut::capture_heads(state, app, &storage, None).await?;
    let safety = run_copy_locked(state, state.copies.ledger_targets(), &mut worker)
        .await
        .context("The safety copy failed.")?;

    let (barrier, _locks, _generation, _switch, _identity, mut admission) =
        timeout(Duration::from_secs(5), async {
            let barrier = state.app_lifecycle.copy_barrier(app).await?;
            let locks = AppLock::lock_project_publication(state, app, app, true).await;
            let generation = state.copies.generations.read().await;
            let switch = crate::app_data::lock_release_switch(state, app).await;
            let identity = AppLock::Identity.acquire(state, app, true).await;
            let admission = state.app_lifecycle.install_guard(app).await?;
            Ok::<_, anyhow::Error>((barrier, locks, generation, switch, identity, admission))
        })
        .await
        .context("Could not drain the selected app. Its data is unchanged.")??;
    ensure!(
        crate::deployments::deployment_at_release(state, &current)
            .await
            .is_some(),
        "The release changed during restore."
    );
    ensure!(
        !installation::app_catalog::is_deleted(state, app).await?,
        "App has been deleted."
    );
    ensure!(
        tokio::task::spawn_blocking(crate::usage::drain).await?,
        "Cannot drain pending Usage."
    );
    let latest = cut::capture_heads(state, app, &storage, Some(&barrier)).await?;
    ensure!(
        latest.sources == previous.sources && latest.contents()? == previous.contents()?,
        "App changed during the safety copy. No restore was applied."
    );
    verify_staged_sessions(source, key, &staged.0, &state.installation, app).await?;
    state.functions.release_app(app).await;
    for path in [
        layout::database(&state.data_root, app),
        layout::identity(&state.data_root, app),
        layout::usage(&state.data_root, app),
        layout::secrets(&state.data_root, app),
    ] {
        crate::app_data::forget(&path);
    }
    let applied = installation::historical_restore::publish_live(
        state,
        &staged.0,
        app,
        installation::source_objects::ConfigurationReferences {
            draft: reference.source_draft,
            released: Some(reference.source_released),
        },
        &storage,
        &mut admission,
    )
    .await;
    if let Err(failure) = applied {
        if admission.restore_suspended() {
            return Err(failure.context(
                "The selected app is paused. Restart the Kernel to recover before retrying.",
            ));
        }
        return Err(failure);
    }
    state.app_recovery.restored_dormant(app)?;
    state
        .deployments
        .write()
        .await
        .insert(candidate.hostname.clone(), candidate);
    admission.resume_after_restore();
    drop((admission, _identity, _switch, _generation, _locks, barrier));
    let _active = state
        .open_app(app)
        .await
        .context("Restore committed. Could not reopen the app.")?;
    state.app_recovery.verify_available(app).await?;
    state.copies.record_live_restore(target, point).await?;
    drop(worker);
    Ok(
        serde_json::json!({"app":app,"installationPoint":point,"appPoint":reference.point,"safetyCopy":safety,"restored":true}),
    )
}
