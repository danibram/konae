use base64::Engine;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use anyhow::{Context, Result, ensure};

use super::{
    remove_staged_dist, remove_stale_dist, stage_local_artifact, staged_server,
};
use crate::{
    AppState, DeployInput, Deployment, Installed, Settings, artifact, functions, layout, sources,
};

pub async fn retain_recovered_build(previous: &Path, recovered: &Path, id: &str) -> Result<bool> {
    let pending = Path::new(".konae").join(crate::installation::source_objects::REBUILD_PENDING);
    if previous.join(&pending).exists() || recovered.join("dist").exists() {
        return Ok(false);
    }
    let record_path = Path::new(".konae/deployment.json");
    let mut installed: Installed =
        serde_json::from_slice(&std::fs::read(recovered.join(record_path))?)?;
    let mut settings: Settings =
        serde_json::from_slice(&std::fs::read(recovered.join(layout::SETTINGS_FILE))?)?;
    let Some((metadata, build)) = reusable_build(previous, id, &installed, &settings).ok() else {
        return Ok(false);
    };
    for (path, bytes) in build.files {
        let path = recovered.join("dist").join(path);
        tokio::fs::create_dir_all(path.parent().unwrap()).await?;
        crate::write_atomic(&path, &bytes).await?;
    }
    functions::stage(&recovered.join("server"), build.server.as_ref()).await?;
    metadata
        .write(recovered, &mut installed, &mut settings)
        .await?;
    if recovered.join(&pending).exists() {
        tokio::fs::remove_file(recovered.join(&pending)).await?;
    }
    std::fs::File::open(recovered.join(".konae"))?.sync_all()?;
    Ok(true)
}

struct BuildFiles {
    files: HashMap<String, Vec<u8>>,
    server: Option<functions::ServerArtifact>,
}

struct BuildMetadata {
    version: String,
    digest: String,
    function_hashes: Option<BTreeMap<String, String>>,
}

impl BuildMetadata {
    fn new(version: String, digest: String, server: Option<&functions::Published>) -> Self {
        Self {
            version,
            digest,
            function_hashes: server.map(|server| server.hashes.clone()),
        }
    }

    async fn write(
        &self,
        folder: &Path,
        installed: &mut Installed,
        settings: &mut Settings,
    ) -> Result<()> {
        installed.artifact_version.clone_from(&self.version);
        for released in [&mut installed.released, &mut settings.released]
            .into_iter()
            .flatten()
        {
            released.artifact_digest = Some(self.digest.clone());
            if let Some((server, hashes)) =
                released.server.as_mut().zip(self.function_hashes.as_ref())
            {
                server.hashes.clone_from(hashes);
            }
        }
        crate::write_atomic(
            &folder.join(layout::SETTINGS_FILE),
            &settings.folder_bytes()?,
        )
        .await?;
        crate::write_atomic(
            &folder.join(".konae/deployment.json"),
            &serde_json::to_vec_pretty(installed)?,
        )
        .await?;
        Ok(())
    }
}

fn reusable_build(
    previous: &Path,
    id: &str,
    installed: &Installed,
    settings: &Settings,
) -> Result<(BuildMetadata, BuildFiles)> {
    let record_path = Path::new(".konae/deployment.json");
    let old: Installed = serde_json::from_slice(&std::fs::read(previous.join(record_path))?)?;
    let old_settings: Settings =
        serde_json::from_slice(&std::fs::read(previous.join(layout::SETTINGS_FILE))?)?;
    ensure!(
        settings.id == id && old_settings.id == id,
        "Build cache belongs to another app."
    );
    ensure!(
        old.source_digest.is_some(),
        "Build cache has no published source digest."
    );
    let without_build = |record: &Installed| -> Result<serde_json::Value> {
        let mut value = serde_json::to_value(record)?;
        value.as_object_mut().unwrap().remove("artifactVersion");
        if let Some(released) = value
            .get_mut("released")
            .and_then(serde_json::Value::as_object_mut)
        {
            released.remove("artifactDigest");
            if let Some(server) = released
                .get_mut("server")
                .and_then(serde_json::Value::as_object_mut)
            {
                server.remove("hashes");
            }
        }
        Ok(value)
    };
    ensure!(
        without_build(&old)? == without_build(installed)?
            && crate::modules::same_recovered_state(&old_settings.modules, &settings.modules),
        "Build cache belongs to a different publication."
    );
    let released = old
        .released
        .as_ref()
        .context("Build cache has no released metadata.")?;
    let digest = released
        .artifact_digest
        .as_ref()
        .context("Build cache has no digest.")?;
    let (files, encodings) = read_build_tree(&previous.join("dist"), false)?;
    let files = artifact::decode(&crate::BuildArtifact {
        version: 1,
        entrypoint: "index.html".into(),
        files,
        encodings,
    })
    .map_err(anyhow::Error::msg)?;
    ensure!(
        files.contains_key("index.html") && crate::folder::version_of(&files) == *digest,
        "Build cache files differ from their digest."
    );
    let server =
        functions::read_artifact_with_metadata(&previous.join("server"), released.server.as_ref())?;
    ensure!(
        server.is_some() == released.server.is_some(),
        "Build cache functions are missing."
    );
    let metadata = BuildMetadata::new(
        old.artifact_version,
        digest.clone(),
        released.server.as_ref(),
    );
    Ok((
        metadata,
        BuildFiles {
            files,
            server: server.map(|(artifact, _)| artifact),
        },
    ))
}

pub async fn rebuild_deployment(state: &AppState, id: &str, input: DeployInput) -> Result<()> {
    ensure!(
        crate::runtime::valid_app_id(id) && input.project.id == id,
        "Rebuild requires the published app's ID."
    );
    let _generation = state.copies.generations.read().await;
    let _project = crate::database_lock(state, &format!("project:{id}")).await;
    let _publish = crate::named_lock(state, &format!("publish:{id}"), true).await;
    state.app_recovery.verify_available(id).await?;

    let marker = layout::private(&state.data_root, id)
        .join(crate::installation::source_objects::REBUILD_PENDING);
    ensure!(
        marker.is_file(),
        "The app is not waiting for its published build to be rebuilt."
    );
    let record_bytes = tokio::fs::read(layout::record(&state.data_root, id)).await?;
    let installed: Installed = serde_json::from_slice(&record_bytes)
        .context("The recovered publication record is invalid.")?;
    let settings = Settings::read(&state.data_root, id)?;
    ensure!(
        settings.id == id,
        "Recovered settings belong to another app."
    );
    ensure!(
        installed.released.is_some() || settings.released.is_some(),
        "The recovered publication has no released settings."
    );
    let mut deployment = settings
        .clone()
        .deployment(serde_json::from_slice(&record_bytes)?, &state.public_origin);
    let (files, server) = checked_build(&deployment, &input)?;
    let artifact_digest = crate::folder::version_of(&files);
    deployment.artifact_version = format!("v{}", uuid::Uuid::new_v4().simple());
    deployment.server = server;
    if let Some(released_source) =
        crate::installation::source_objects::read_released(&state.data_root, id).await?
    {
        let expected = sources::decode_document(&released_source)?;
        ensure!(
            expected == input.project.sources().map_err(anyhow::Error::msg)?,
            "Rebuild sources differ from the saved published sources. The draft was not changed."
        );
    }
    let metadata = BuildMetadata::new(
        deployment.artifact_version.clone(),
        artifact_digest,
        deployment.server.as_ref(),
    );
    let build = BuildFiles {
        files,
        server: input.server_artifact,
    };
    install_rebuilt_build(state, id, deployment, installed, settings, build, metadata).await
}

async fn install_rebuilt_build(
    state: &AppState,
    id: &str,
    deployment: Deployment,
    mut installed: Installed,
    mut settings: Settings,
    build: BuildFiles,
    metadata: BuildMetadata,
) -> Result<()> {
    let prepared = functions::prepare_artifact(state, build.server.as_ref()).await?;
    let _serve = crate::AppLock::Serving.acquire(state, id, true).await;
    state.app_recovery.verify_available(id).await?;
    let version = &deployment.artifact_version;
    remove_staged_dist(state, id, version).await;
    let staged = async {
        stage_local_artifact(state, id, version, &build.files).await?;
        functions::stage(&staged_server(state, id, version), build.server.as_ref()).await?;
        super::release::switch_release_artifacts(state, id, version).await?;
        Ok::<(), anyhow::Error>(())
    }
    .await;
    if let Err(error) = staged {
        remove_staged_dist(state, id, version).await;
        return Err(error)
            .context("The published build could not be restored; the app remains unavailable.");
    }
    ensure!(
        crate::folder::version_of(&crate::folder::read_dist(&layout::dist(
            &state.data_root,
            id
        ))?) == metadata.digest,
        "The installed build differs from the submitted build."
    );
    let rebuilt_server = functions::read_artifact_with_metadata(
        &layout::server(&state.data_root, id),
        deployment.server.as_ref(),
    )?;
    ensure!(
        rebuilt_server.is_some() == deployment.server.is_some(),
        "The restored functions are missing."
    );
    state.app_recovery.verify_available(id).await?;
    metadata
        .write(
            &layout::folder(&state.data_root, id),
            &mut installed,
            &mut settings,
        )
        .await?;
    let marker = layout::private(&state.data_root, id)
        .join(crate::installation::source_objects::REBUILD_PENDING);
    tokio::fs::remove_file(&marker).await?;
    std::fs::File::open(layout::private(&state.data_root, id))?.sync_all()?;
    activate_recovered_build(state, deployment, prepared).await;
    remove_stale_dist(state, id).await;
    Ok(())
}

pub(crate) async fn activate_recovered_build(
    state: &AppState,
    deployment: Deployment,
    prepared: functions::PreparedPin,
) {
    state.functions.retain_prepared(&deployment.id, prepared);
    state
        .deployments
        .write()
        .await
        .insert(deployment.hostname.clone(), deployment.clone());
    crate::http::routes_published(&deployment);
    state.functions.release_changed(&deployment.id, &deployment.artifact_version).await;
}

fn checked_build(
    deployment: &Deployment,
    input: &DeployInput,
) -> Result<(HashMap<String, Vec<u8>>, Option<functions::Published>)> {
    ensure!(
        input.initial_package.is_none()
            && input.initial_released.is_none()
            && input.initial_signup_policy.is_none()
            && input.initial_sign_in_methods.is_none()
            && input.initial_modules.is_none()
            && input.schema_confirmation.is_none(),
        "Rebuild accepts a build of the published sources, without imports or schema changes."
    );
    let source_files = input.project.sources().map_err(anyhow::Error::msg)?;
    sources::check_files(&source_files)?;
    let digest = sources::digest(
        source_files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice())),
    );
    ensure!(
        deployment.source_digest.as_deref() == Some(digest.as_str()),
        "Rebuild sources differ from the published source digest. The draft was not changed."
    );
    ensure!(
        input.visibility
            == deployment.manifest["visibility"]
                .as_str()
                .unwrap_or("private"),
        "Rebuild cannot change the published visibility."
    );
    ensure!(
        input.artifact.version == 1
            && input.artifact.entrypoint == "index.html"
            && input.artifact.files.contains_key("index.html"),
        "Invalid Build Artifact."
    );
    ensure!(
        input.artifact.files.len() <= 1000,
        "Artifact has too many files."
    );
    for path in input.artifact.files.keys() {
        ensure!(
            crate::safe_relative_path(path)
                && !artifact::kernel_path(path)
                && !path.starts_with("oauth/")
                && !path.starts_with(".well-known/")
                && path != "mcp"
                && (path != crate::app_data::search::FILE || !input.project.files.contains_key(path))
                && (path != "crons.json" || !input.project.files.contains_key("crons.json"))
                && (path != crate::files::DECLARATION_FILE || !input.project.files.contains_key(path)),
            "Invalid or reserved artifact path."
        );
    }
    artifact::check_routing(&deployment.manifest).map_err(anyhow::Error::msg)?;
    let files = artifact::decode(&input.artifact).map_err(anyhow::Error::msg)?;
    crate::size::check_decoded_artifact(&files).map_err(anyhow::Error::msg)?;
    let manifest = functions::read_sources(
        input
            .project
            .files
            .get("functions.json")
            .map(String::as_str),
        input.project.files.get("crons.json").map(String::as_str),
    )?;
    let server = functions::validate_artifact(manifest.as_ref(), input.server_artifact.as_ref())?;
    ensure!(
        server.as_ref().map(|value| &value.manifest)
            == deployment.server.as_ref().map(|value| &value.manifest),
        "Rebuild cannot change the published function declarations."
    );
    let actions: serde_json::Value = serde_json::from_str(&deployment.actions)?;
    if let Some(manifest) = manifest.as_ref() {
        functions::validate_published(
            manifest,
            &deployment.modules,
            &actions["actions"],
            &files.keys().cloned().collect::<Vec<_>>(),
        )?;
    }
    let program = crate::action_shape::read(&deployment.actions)?;
    for (name, action) in &program.actions {
        if let Some(file) = action
            .page
            .as_ref()
            .and_then(|page| page.get("file"))
            .and_then(serde_json::Value::as_str)
        {
            ensure!(
                files.contains_key(file),
                "Action {name} names {file} as its page file, but the Build Artifact does not contain it."
            );
        }
    }
    Ok((files, server))
}

pub async fn rebuild_from_folder(state: &AppState, id: &str, folder: &Path) -> Result<()> {
    let settings: Settings =
        serde_json::from_slice(&tokio::fs::read(folder.join("konae.json")).await?)?;
    ensure!(
        settings.id == id,
        "The build folder belongs to another app."
    );
    let (files, encodings) = read_build_tree(&folder.join("app"), true)?;
    let (artifacts, artifact_encodings) = read_build_tree(&folder.join("dist"), false)?;
    let input = DeployInput {
        project: crate::ProjectInput {
            id: id.into(),
            name: settings.name,
            slug: settings.slug,
            files,
            encodings,
            directories: settings.directories,
            manifest: settings.manifest,
        },
        visibility: settings.visibility,
        artifact: crate::BuildArtifact {
            version: 1,
            entrypoint: "index.html".into(),
            files: artifacts,
            encodings: artifact_encodings,
        },
        server_artifact: functions::read_artifact(&folder.join("server"))?,
        initial_released: None,
        initial_signup_policy: None,
        initial_sign_in_methods: None,
        initial_modules: None,
        initial_package: None,
        contact_email: None,
        schema_confirmation: None,
    };
    rebuild_deployment(state, id, input).await
}

fn read_build_tree(
    root: &Path,
    source: bool,
) -> Result<(HashMap<String, String>, HashMap<String, String>)> {
    ensure!(
        std::fs::symlink_metadata(root)?.is_dir(),
        "The build tree must be a directory."
    );
    let mut pending = vec![root.to_path_buf()];
    let mut files = HashMap::new();
    let mut encodings = HashMap::new();
    let mut total = 0u64;
    let limit = if source {
        sources::MAX_BYTES
    } else {
        crate::size::MAX_DECODED_ARTIFACT_BYTES
    } as u64;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if source
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with('.') || name == "node_modules")
            {
                continue;
            }
            let kind = entry.file_type()?;
            ensure!(!kind.is_symlink(), "Build trees must not contain symlinks.");
            if kind.is_dir() {
                pending.push(entry.path());
                continue;
            }
            ensure!(kind.is_file(), "Build trees must contain regular files.");
            let path = entry
                .path()
                .strip_prefix(root)?
                .to_str()
                .context("Build paths must be UTF-8.")?
                .to_owned();
            total = total
                .checked_add(entry.metadata()?.len())
                .context("Build size overflow.")?;
            ensure!(
                total <= limit && files.len() < 1000,
                "The build tree exceeds its file or byte limit."
            );
            let bytes = std::fs::read(entry.path())?;
            let text = match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => {
                    encodings.insert(path.clone(), "base64".into());
                    base64::engine::general_purpose::STANDARD.encode(error.into_bytes())
                }
            };
            files.insert(path, text);
        }
    }
    Ok((files, encodings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn rebuild_restores_only_the_published_build_and_preserves_rows_and_draft() -> Result<()>
    {
        let root = std::env::temp_dir().join(format!("konae-rebuild-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root)?;
        let state = AppState::for_test(&root);
        let id = "app_rebuild";
        let input: DeployInput = serde_json::from_value(json!({
            "project": {"id":id,"name":"Published","slug":"rebuild","manifest":{"routing":"pages"},
                "files":{"index.html":"<p>published</p>","schema.sql":"CREATE TABLE IF NOT EXISTS notes(body TEXT);"}},
            "visibility":"public",
            "artifact":{"version":1,"entrypoint":"index.html","files":{"index.html":"<p>published</p>"}}
        }))?;
        let response = crate::deploy_input(&state, input.clone()).await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        assert!(status.is_success(), "{status}: {}", String::from_utf8_lossy(&body));
        let version = state
            .deployments
            .read()
            .await
            .values()
            .next()
            .unwrap()
            .artifact_version
            .clone();
        let database = layout::database(&root, id);
        std::fs::create_dir_all(database.parent().unwrap())?;
        let db = rusqlite::Connection::open(&database)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS notes(body TEXT); INSERT INTO notes VALUES('keep me');",
        )?;
        drop(db);
        std::fs::write(
            layout::sources(&root, id).join("index.html"),
            "<p>draft</p>",
        )?;
        std::fs::write(
            layout::sources(&root, id).join("schema.sql"),
            "DROP TABLE notes;",
        )?;
        let settings_before = std::fs::read(layout::settings(&root, id))?;
        let record_before = std::fs::read(layout::record(&root, id))?;
        state.deployments.write().await.clear();
        std::fs::remove_dir_all(layout::dist(&root, id))?;
        let marker =
            layout::private(&root, id).join(crate::installation::source_objects::REBUILD_PENDING);
        std::fs::write(&marker, "{}")?;

        let mut wrong = input.clone();
        wrong
            .project
            .files
            .insert("index.html".into(), "<p>draft</p>".into());
        assert!(rebuild_deployment(&state, id, wrong).await.is_err());
        assert!(marker.is_file());
        let mut wrong = input.clone();
        wrong.artifact.files.remove("index.html");
        assert!(rebuild_deployment(&state, id, wrong).await.is_err());
        assert!(marker.is_file());
        assert!(!layout::dist(&root, id).exists());

        crate::FAILING_RELEASE_STEPS
            .lock()
            .unwrap()
            .push((id.into(), "switch_server"));
        let interrupted = rebuild_deployment(&state, id, input.clone()).await;
        crate::FAILING_RELEASE_STEPS
            .lock()
            .unwrap()
            .retain(|(app, _)| app != id);
        assert!(interrupted.is_err());
        assert!(marker.is_file());
        assert!(!layout::dist(&root, id).exists());
        assert!(state.deployments.read().await.is_empty());

        let build_folder = root.join("rebuild-input");
        std::fs::create_dir_all(build_folder.join("app"))?;
        std::fs::create_dir_all(build_folder.join("dist"))?;
        std::fs::write(build_folder.join("konae.json"), &settings_before)?;
        for (path, text) in &input.project.files {
            std::fs::write(build_folder.join("app").join(path), text)?;
        }
        std::fs::write(
            build_folder.join("dist/index.html"),
            "<p>published</p><!-- rebuilt -->",
        )?;
        rebuild_from_folder(&state, id, &build_folder).await?;
        assert!(!marker.exists());
        assert_eq!(
            std::fs::read_to_string(layout::dist(&root, id).join("index.html"))?,
            "<p>published</p><!-- rebuilt -->"
        );
        assert_eq!(
            std::fs::read_to_string(layout::sources(&root, id).join("index.html"))?,
            "<p>draft</p>"
        );
        assert_eq!(
            std::fs::read_to_string(layout::sources(&root, id).join("schema.sql"))?,
            "DROP TABLE notes;"
        );
        let without_build = |bytes: &[u8]| -> Result<serde_json::Value> {
            let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
            value.as_object_mut().unwrap().remove("artifactVersion");
            if let Some(released) = value
                .get_mut("released")
                .and_then(serde_json::Value::as_object_mut)
            {
                released.remove("artifactDigest");
            }
            Ok(value)
        };
        assert_eq!(
            without_build(&std::fs::read(layout::settings(&root, id))?)?,
            without_build(&settings_before)?
        );
        assert_eq!(
            without_build(&std::fs::read(layout::record(&root, id))?)?,
            without_build(&record_before)?
        );
        let row: String = rusqlite::Connection::open(database)?.query_row(
            "SELECT body FROM notes",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(row, "keep me");
        assert_ne!(
            state
                .deployments
                .read()
                .await
                .values()
                .next()
                .unwrap()
                .artifact_version,
            version
        );
        let recovered = root.join("recovered-cut");
        std::fs::create_dir_all(recovered.join(".konae"))?;
        std::fs::create_dir_all(recovered.join("app"))?;
        std::fs::create_dir_all(recovered.join("data"))?;
        std::fs::write(recovered.join("konae.json"), &settings_before)?;
        std::fs::write(recovered.join(".konae/deployment.json"), &record_before)?;
        std::fs::write(recovered.join(".konae/rebuild-pending.json"), "{}")?;
        std::fs::write(recovered.join("app/index.html"), "recovered source")?;
        std::fs::write(recovered.join("data/keep"), "recovered rows")?;
        let previous = layout::folder(&root, id);
        let built_index = layout::dist(&root, id).join("index.html");
        let built_bytes = std::fs::read(&built_index)?;
        std::fs::write(&built_index, "damaged cache")?;
        assert!(!retain_recovered_build(&previous, &recovered, id).await?);
        assert!(!recovered.join("dist").exists());
        assert!(recovered.join(".konae/rebuild-pending.json").exists());
        std::fs::write(&built_index, &built_bytes)?;
        let mut other: serde_json::Value = serde_json::from_slice(&record_before)?;
        other["sourceDigest"] = "different-publication".into();
        std::fs::write(recovered.join(".konae/deployment.json"), serde_json::to_vec(&other)?)?;
        assert!(!retain_recovered_build(&previous, &recovered, id).await?);
        std::fs::write(recovered.join(".konae/deployment.json"), &record_before)?;
        assert!(retain_recovered_build(&previous, &recovered, id).await?);
        assert_eq!(std::fs::read(recovered.join("dist/index.html"))?, built_bytes);
        assert_eq!(std::fs::read(&built_index)?, built_bytes);
        assert_eq!(std::fs::read_to_string(recovered.join("app/index.html"))?, "recovered source");
        assert_eq!(std::fs::read_to_string(recovered.join("data/keep"))?, "recovered rows");
        assert!(!recovered.join(".konae/rebuild-pending.json").exists());
        let retained: Installed = serde_json::from_slice(&std::fs::read(recovered.join(".konae/deployment.json"))?)?;
        let rebuilt: Installed = serde_json::from_slice(&std::fs::read(layout::record(&root, id))?)?;
        assert_eq!(retained.artifact_version, rebuilt.artifact_version);
        assert_eq!(retained.released.unwrap().artifact_digest, rebuilt.released.unwrap().artifact_digest);
        drop(state);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
