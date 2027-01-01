use super::LiveDeployments;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use super::settings::released_settings;
use crate::{AppState, Deployment, Installed, ReleasedSettings, Settings, layout, modules, write_atomic};

pub async fn persist_deployment(state: &AppState, deployment: &Deployment) -> Result<()> {
    let switch = crate::app_data::lock_release_switch(state, &deployment.id).await;
    persist_deployment_in_switch(state, deployment, &switch).await
}

pub(crate) async fn persist_deployment_in_switch(
    state: &AppState,
    deployment: &Deployment,
    _switch: &crate::app_data::ReleaseSwitch,
) -> Result<()> {
    let id = &deployment.id;
    state.app_recovery.ensure_available(id)?;
    let previous = Recorded::read(&state.data_root, id).await?;
    let result = async {
        persist_applied(state, deployment, None, SchemaTransforms::Preserve).await?;
        let references = crate::installation::source_objects::capture_configuration(&state.data_root, id).await?;
        let protected = state.app_recovery.protects(id);
        anyhow::ensure!(
            protected || references.is_none(),
            "Recover this app's storage before changing its published configuration."
        );
        let publication = references
            .map(|references| {
                super::publication::Publication::prepare(
                    &state.data_root,
                    id,
                    Some(references.draft),
                    references.released,
                    None,
                    Value::Null,
                )
            })
            .transpose()?;
        if protected {
            state.app_recovery.publish_app_cut(state, id).await?;
        }
        if let Some(publication) = publication {
            if let Err(failure) = publication.confirm(state) {
                state.app_recovery.reopen_from_history(id);
                return Err(failure);
            }
        }
        Ok(())
    }
    .await;
    if result.is_err() {
        previous.put_back().await;
    }
    result
}

pub async fn persist_folder_snapshot(state: &AppState, deployment: &Deployment, artifact_digest: &str) -> Result<()> {
    persist_applied(state, deployment, Some(artifact_digest), SchemaTransforms::Preserve).await
}

pub async fn persist_folder_snapshot_with_transforms(
    state: &AppState,
    deployment: &Deployment,
    artifact_digest: &str,
    schema_transforms: Option<&str>,
) -> Result<()> {
    persist_applied(state, deployment, Some(artifact_digest), SchemaTransforms::Replace(schema_transforms)).await
}

enum SchemaTransforms<'a> {
    Preserve,
    Replace(Option<&'a str>),
}

async fn persist_applied(
    state: &AppState,
    deployment: &Deployment,
    artifact_digest: Option<&str>,
    schema_transforms: SchemaTransforms<'_>,
) -> Result<()> {
    let mut settings = match Settings::read(&state.data_root, &deployment.id) {
        Ok(settings) => settings,
        Err(_) if !layout::settings(&state.data_root, &deployment.id).exists() => Settings::of(deployment),
        Err(error) => return Err(error),
    };
    let record_path = layout::record(&state.data_root, &deployment.id);
    let installed = match tokio::fs::read(&record_path).await {
        Ok(bytes) => {
            serde_json::from_slice::<Installed>(&bytes).context("The installed Deployment record is malformed.")?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Installed {
            hostname: deployment.hostname.clone(),
            created_at: deployment.created_at,
            released_at: Some(deployment.released_at),
            source_digest: deployment.source_digest.clone(),
            actions: deployment.actions.clone(),
            artifact_version: deployment.artifact_version.clone(),
            released: None,
        },
        Err(error) => return Err(error.into()),
    };
    let recovered = crate::sources::capture_released_state(&state.data_root, &deployment.id, &settings, &installed)?;
    settings.signup_policy = deployment.signup_policy.clone();
    settings.sign_in_methods = deployment.sign_in_methods.clone();
    settings.contact_email = deployment.contact_email.clone();
    settings.modules = deployment.modules.clone();
    crate::functions::enable_cron_modules(
        &mut settings.modules,
        deployment.server.as_ref().map(|server| &server.manifest),
    );
    settings.manifest = crate::sources::manifest_without_runtime(&settings.manifest);
    let mut released = released_settings(deployment);
    if released.schema_sql.trim().is_empty() {
        released.schema_sql = recovered.schema_sql;
    }
    if released.visibility != recovered.visibility {
        settings.visibility.clone_from(&released.visibility);
    }
    released.schema_transforms = match schema_transforms {
        SchemaTransforms::Preserve => released.schema_transforms.or(recovered.schema_transforms),
        SchemaTransforms::Replace(replacement) => replacement.map(str::to_owned),
    };
    if released.source_digest.is_none() {
        released.source_digest = recovered.source_digest;
    }
    released.artifact_digest = artifact_digest.map(str::to_owned).or(recovered.artifact_digest);
    settings.released = Some(released.clone());
    persist_settings_and_record(&state.data_root, deployment, settings, released).await
}

pub async fn persist_release(
    state: &AppState,
    deployment: &Deployment,
    artifact_digest: &str,
    directories: &[String],
    encodings: &crate::sources::SourceEncodings,
    schema_transforms: Option<&str>,
    initial_modules: Option<&std::collections::BTreeMap<String, Value>>,
) -> Result<()> {
    persist_release_at(
        &state.data_root,
        deployment,
        artifact_digest,
        directories,
        encodings,
        schema_transforms,
        initial_modules,
    )
    .await
}

pub(super) async fn persist_release_at(
    root: &Path,
    deployment: &Deployment,
    artifact_digest: &str,
    directories: &[String],
    encodings: &crate::sources::SourceEncodings,
    schema_transforms: Option<&str>,
    initial_modules: Option<&std::collections::BTreeMap<String, Value>>,
) -> Result<()> {
    let mut settings = Settings::of(deployment);
    modules::preserve_release_state(&mut settings, Settings::read(root, &deployment.id).ok(), initial_modules);
    if let Some(validated) = initial_modules {
        settings.modules.clone_from(validated);
    }
    crate::functions::enable_cron_modules(
        &mut settings.modules,
        deployment.server.as_ref().map(|server| &server.manifest),
    );
    settings.directories = directories.to_vec();
    settings.source_encodings.clone_from(encodings);
    settings.saved_source_digest.clone_from(&deployment.source_digest);
    let mut released = settings.released.clone().expect("Settings::of records released settings");
    released.artifact_digest = Some(artifact_digest.to_owned());
    released.schema_transforms = schema_transforms.map(str::to_owned);
    settings.released = Some(released.clone());
    persist_settings_and_record(root, deployment, settings, released).await
}

pub(crate) async fn persist_settings_and_record(
    root: &Path,
    deployment: &Deployment,
    settings: Settings,
    released: ReleasedSettings,
) -> Result<()> {
    let settings_path = layout::settings(root, &deployment.id);
    let record_path = layout::record(root, &deployment.id);
    let settings_before = crate::optional_file(tokio::fs::read(&settings_path).await)?;
    let record_before = crate::optional_file(tokio::fs::read(&record_path).await)?;
    let settings_bytes = settings.folder_bytes()?;
    let installed = Installed {
        hostname: deployment.hostname.clone(),
        created_at: deployment.created_at,
        released_at: Some(deployment.released_at),
        source_digest: deployment.source_digest.clone(),
        actions: deployment.actions.clone(),
        artifact_version: deployment.artifact_version.clone(),
        released: Some(released),
    };
    let record_bytes = serde_json::to_vec_pretty(&installed)?;
    tokio::fs::create_dir_all(layout::private(root, &deployment.id)).await?;
    write_atomic(&settings_path, &settings_bytes).await?;
    if let Err(error) = write_atomic(&record_path, &record_bytes).await {
        let settings_restore = crate::write_optional(&settings_path, settings_before.as_deref()).await;
        let record_restore = crate::write_optional(&record_path, record_before.as_deref()).await;
        if let Err(restore) = settings_restore {
            anyhow::bail!("Writing the Deployment record failed: {error}. Restoring konae.json failed: {restore:#}");
        }
        if let Err(restore) = record_restore {
            anyhow::bail!(
                "Writing the Deployment record failed: {error}. Restoring the previous record failed: {restore:#}"
            );
        }
        return Err(error.into());
    }
    Ok(())
}

#[cfg(any(test, feature = "testing"))]
pub fn write_record_for_test(root: &Path, deployment: &Deployment) {
    let installed = Installed {
        hostname: deployment.hostname.clone(),
        created_at: deployment.created_at,
        released_at: Some(deployment.released_at),
        source_digest: deployment.source_digest.clone(),
        actions: deployment.actions.clone(),
        artifact_version: deployment.artifact_version.clone(),
        released: Some(released_settings(deployment)),
    };
    std::fs::create_dir_all(layout::private(root, &deployment.id)).unwrap();
    std::fs::write(layout::settings(root, &deployment.id), Settings::of(deployment).folder_bytes().unwrap()).unwrap();
    std::fs::write(layout::record(root, &deployment.id), serde_json::to_vec(&installed).unwrap()).unwrap();
}

pub async fn load_deployments(root: &Path, public_origin: &str) -> Result<LiveDeployments> {
    load_deployments_after_recovery(root, public_origin, None).await
}

pub(crate) async fn load_recovered_deployment(root: &Path, public_origin: &str, id: &str) -> Result<Deployment> {
    let installed = serde_json::from_slice(&tokio::fs::read(layout::record(root, id)).await?)
        .context("Recovered Installed record is invalid.")?;
    let settings = Settings::read(root, id)?;
    anyhow::ensure!(settings.id == id, "Recovered app settings name a different app.");
    Ok(settings.deployment(installed, public_origin))
}

pub(crate) async fn load_catalogued_deployments(root: &Path, public_origin: &str, apps: &[String]) -> LiveDeployments {
    let mut deployments = LiveDeployments::default();
    for app in apps {
        let pending = layout::private(root, app).join(crate::installation::source_objects::REBUILD_PENDING);
        let held = pending.exists()
            && (!crate::installation::app_catalog::has_recoverable_build(root, app).unwrap_or(false)
                || std::fs::read(&pending)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                    .is_none_or(|value| !value.is_object() || value["sourceVersionMismatch"] == true));
        if !layout::record(root, app).is_file() || held {
            continue;
        }
        // The local record is only a lookup hint. The lifecycle verifies the
        // app cut before service. Module inference can inspect SQLite files.
        match load_recovered_deployment(root, public_origin, app).await {
            Ok(app) => {
                deployments.insert(app.hostname.clone(), app);
            }
            Err(error) => eprintln!("Could not read the cached deployment for apps/{app}: {error:#}"),
        }
    }
    deployments
}

pub(crate) async fn load_deployments_after_recovery(
    root: &Path,
    public_origin: &str,
    recovered: Option<&str>,
) -> Result<LiveDeployments> {
    let mut result = LiveDeployments::default();
    let mut entries = tokio::fs::read_dir(layout::apps(root)).await?;
    let mut recovered_loaded = false;
    while let Some(entry) = entries.next_entry().await? {
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let record = layout::record(root, &id);
        let is_recovered = recovered == Some(id.as_str());
        let installed = if is_recovered {
            serde_json::from_slice(&tokio::fs::read(&record).await?)
                .context("Recovered Installed record is invalid.")?
        } else {
            if recovered.is_none() && layout::folder(root, &id).join(".konae/rebuild-pending.json").exists() {
                eprintln!("konae: apps/{id} is waiting for its published build to be regenerated.");
                continue;
            }
            let bytes = match crate::optional_file(tokio::fs::read(&record).await) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => continue,
                Err(error) => {
                    eprintln!("konae: skipping apps/{id}: cannot read {}: {error}", record.display());
                    continue;
                }
            };
            let installed = if recovered.is_none() {
                Some(
                    serde_json::from_slice(&bytes)
                        .with_context(|| format!("{} is not a Deployment record.", record.display()))?,
                )
            } else {
                None
            };
            drop(bytes);
            if let Err(error) =
                crate::folder::decide_app_modules(root, &id, crate::folder::ModuleSource::Installed).await
            {
                eprintln!("konae: skipping apps/{id}: {error:#}");
                continue;
            }
            if let Some(installed) = installed {
                installed
            } else {
                let read = tokio::fs::read(&record)
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|bytes| serde_json::from_slice(&bytes).map_err(anyhow::Error::from));
                match read {
                    Ok(installed) => installed,
                    Err(error) => {
                        eprintln!("konae: skipping apps/{id}: {error:#}");
                        continue;
                    }
                }
            }
        };
        let settings = match Settings::read(root, &id) {
            Ok(settings) => settings,
            Err(error) if is_recovered => return Err(error),
            Err(error) => {
                eprintln!(
                    "konae: skipping apps/{id}: {} is not readable: {error:#}",
                    layout::settings(root, &id).display()
                );
                continue;
            }
        };
        if is_recovered {
            anyhow::ensure!(settings.id == id, "Recovered app settings name a different app.");
            recovered_loaded = true;
        }
        let deployment = settings.deployment(installed, public_origin);
        result.insert(deployment.hostname.clone(), deployment);
    }
    if let Some(id) = recovered {
        anyhow::ensure!(recovered_loaded, "Recovered app {id} has no Installed deployment record.");
    }
    Ok(result)
}

pub(crate) struct Recorded(Vec<(PathBuf, Option<Vec<u8>>)>);

impl Recorded {
    pub(crate) async fn read(root: &Path, id: &str) -> Result<Self> {
        let mut files = Vec::new();
        for path in [layout::settings(root, id), layout::record(root, id)] {
            let bytes = crate::optional_file(tokio::fs::read(&path).await)
                .with_context(|| format!("Could not read {}", path.display()))?;
            files.push((path, bytes));
        }
        Ok(Self(files))
    }

    pub(crate) async fn put_back(&self) -> bool {
        let mut complete = true;
        for (path, bytes) in &self.0 {
            if let Err(error_value) = crate::write_optional(path, bytes.as_deref()).await {
                eprintln!("Could not put back {} after a failed release: {error_value}", path.display());
                complete = false;
            }
        }
        complete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_record_that_cannot_be_read_is_not_taken_for_a_missing_one() {
        let root = crate::tests::TempRoot::new("konae-recorded");
        let record = layout::record(&root, "app");
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let missing = Recorded::read(&root, "app").await.unwrap();
        std::fs::write(&record, "written by the failed release").unwrap();

        assert!(missing.put_back().await);
        assert!(!record.exists());
        assert!(missing.put_back().await);

        std::fs::create_dir(&record).unwrap();
        let error = Recorded::read(&root, "app").await.err().unwrap();
        assert!(error.to_string().contains("Could not read"), "{error:#}");
    }
}
