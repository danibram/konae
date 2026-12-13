use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::{Method, header},
    response::Response,
};
use konae_backup::database_log::{AppCutReuse, Repository};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AppState, Deployment, Installed, Settings, functions, installation, layout};

#[derive(Serialize, Deserialize)]
struct Manifest {
    app: String,
    files: BTreeMap<String, String>,
    server: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Reference {
    manifest: String,
    static_digest: String,
    server_digest: Option<String>,
    public: Option<String>,
}

fn public_identity(app: &Deployment) -> Result<Option<String>> {
    if crate::is_private(app) || app.server.is_some() || crate::modules::is_on(&app.modules, "http")
    {
        return Ok(None);
    }
    Ok(Some(crate::digest(&serde_json::to_vec(&(
        &app.id,
        &app.hostname,
        &app.artifact_version,
        &app.manifest,
        &app.modules,
        &app.actions,
    ))?)))
}

async fn manifest(repo: &Repository, app: &str, reference: &Reference) -> Result<Manifest> {
    let bytes = repo.read_source_object(&reference.manifest).await?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest.app == app,
        "Published assets belong to another app."
    );
    Ok(manifest)
}

pub(crate) async fn capture(
    repo: &Repository,
    folder: &Path,
    settings: &Settings,
    installed: &Installed,
    static_digest: String,
    server_digest: Option<String>,
    previous: Option<&AppCutReuse>,
) -> Result<Reference> {
    let app = settings
        .clone()
        .deployment(installed.clone(), "https://localhost");
    let public = public_identity(&app)?;
    let old = previous
        .and_then(|cut| cut.metadata().get("publishedBuild"))
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value::<Reference>(value.clone()))
        .transpose()?;
    if let Some(old) = &old
        && old.static_digest == static_digest
        && old.server_digest == server_digest
    {
        return Ok(Reference {
            manifest: old.manifest.clone(),
            static_digest,
            server_digest,
            public,
        });
    }
    let old = match old {
        Some(reference) => Some(manifest(repo, &app.id, &reference).await?),
        None => None,
    };
    let mut files = BTreeMap::new();
    let dist = crate::folder::read_dist(&folder.join("dist"))?;
    ensure!(
        crate::folder::version_of(&dist) == static_digest,
        "Published files changed during capture."
    );
    for (path, bytes) in dist {
        ensure!(
            crate::safe_relative_path(&path),
            "Invalid static artifact path."
        );
        let digest = crate::digest(&bytes);
        if old.as_ref().and_then(|m| m.files.get(&path)) != Some(&digest) {
            repo.put_source_object(&bytes).await?;
        }
        files.insert(path, digest);
    }
    let server = if let Some(server) = functions::read_artifact(&folder.join("server"))? {
        let bytes = serde_json::to_vec(&server)?;
        let digest = crate::digest(&bytes);
        if old.as_ref().and_then(|m| m.server.as_ref()) != Some(&digest) {
            repo.put_source_object(&bytes).await?;
        }
        Some(digest)
    } else {
        None
    };
    let bytes = serde_json::to_vec(&Manifest {
        app: app.id,
        files,
        server,
    })?;
    let manifest = repo.put_source_object(&bytes).await?;
    Ok(Reference {
        manifest,
        static_digest,
        server_digest,
        public,
    })
}

pub(crate) async fn restore(
    repo: &Repository,
    root: &Path,
    app: &str,
    value: &Value,
) -> Result<()> {
    let reference: Reference = serde_json::from_value(value.clone())?;
    let manifest = manifest(repo, app, &reference).await?;
    let folder = layout::folder(root, app);
    ensure!(
        !folder.join("dist").exists() && !folder.join("server").exists(),
        "Expected an empty build destination."
    );
    for (path, digest) in manifest.files {
        ensure!(
            crate::safe_relative_path(&path),
            "Invalid static artifact path."
        );
        let bytes = repo.read_source_object(&digest).await?;
        let path = folder.join("dist").join(path);
        tokio::fs::create_dir_all(path.parent().context("Missing artifact directory.")?).await?;
        crate::write_atomic(&path, &bytes).await?;
    }
    if let Some(digest) = manifest.server {
        let bytes = repo.read_source_object(&digest).await?;
        functions::stage(
            &folder.join("server"),
            Some(&serde_json::from_slice(&bytes)?),
        )
        .await?;
    }
    super::repository::verify_build(root, app)?;
    tokio::fs::remove_file(
        layout::private(root, app).join(installation::source_objects::REBUILD_PENDING),
    )
    .await?;
    Ok(())
}

pub(crate) async fn public_asset(
    state: &AppState,
    method: &Method,
    headers: &axum::http::HeaderMap,
    uri: &str,
    app: &Deployment,
) -> Result<Option<Response>> {
    if !matches!(*method, Method::GET | Method::HEAD)
        || !installation::app_catalog::enabled(state)
        || !state.app_recovery.dormant(&app.id)
        || headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(':').next())
            != Some(app.hostname.as_str())
    {
        return Ok(None);
    }
    let Some(path) = uri.strip_prefix('/') else {
        return Ok(None);
    };
    if !matches!(
        path.rsplit_once('.').map(|(_, ext)| ext),
        Some("css" | "js" | "png" | "jpg" | "webp" | "woff2")
    ) || !crate::safe_relative_path(path)
        || path.contains('%')
        || crate::artifact::kernel_path(path)
    {
        return Ok(None);
    }
    let Some(identity) = public_identity(app)? else {
        return Ok(None);
    };
    let _guard = crate::AppLock::Serving.acquire(state, &app.id, false).await;
    let Some(record) =
        installation::app_catalog::published_build(state, &app.id, &app.hostname).await?
    else {
        return Ok(None);
    };
    let reference: Reference = serde_json::from_str(&record)?;
    if reference.public.as_ref() != Some(&identity) {
        return Ok(None);
    }
    let Some(_permits) = state.guards.asset_permit(&app.id).await else {
        return Ok(Some(crate::error(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "Asset capacity reached.",
        )));
    };
    let repo = super::StorageConfig::from_env()?
        .context("Storage unavailable.")?
        .repository(&app.id)?;
    let manifest = manifest(&repo, &app.id, &reference).await?;
    let Some(digest) = manifest.files.get(path) else {
        return Ok(None);
    };
    let bytes = repo.read_source_object(digest).await?;
    if installation::app_catalog::published_build(state, &app.id, &app.hostname)
        .await?
        .as_ref()
        != Some(&record)
    {
        return Ok(None);
    }
    let mut response = crate::ArtifactCache::of(app).respond(headers, bytes, path);
    if method == Method::HEAD {
        *response.body_mut() = Body::empty();
    }
    response
        .extensions_mut()
        .insert(crate::security::PublicationHeaders::from_deployment(
            state, app,
        ));
    Ok(Some(response))
}
