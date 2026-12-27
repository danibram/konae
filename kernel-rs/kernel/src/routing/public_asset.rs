use anyhow::Result;
use axum::{
    body::Body,
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
};

use super::serving::{ArtifactCache, is_document_navigation, is_html_file};
use crate::{AppState, Deployment, app_recovery::build, artifact, installation, modules, seo};

pub(crate) async fn public_asset(
    state: &AppState,
    method: &Method,
    headers: &HeaderMap,
    uri: &str,
    app: &Deployment,
) -> Result<Option<Response>> {
    if !matches!(*method, Method::GET | Method::HEAD)
        || !installation::app_catalog::enabled(state)
        || !state.app_recovery.dormant(&app.id)
        || !build::public_static(app)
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
    if path.contains('%') || artifact::kernel_path(path) {
        return Ok(None);
    }
    let candidates = artifact::candidates(path, artifact::routing(&app.manifest));
    let navigation = is_document_navigation(headers);
    if candidates
        .iter()
        .any(|name| !crate::safe_relative_path(name))
        || !candidates.iter().any(|name| supported(name))
        || (navigation
            && headers.contains_key(header::COOKIE)
            && candidates.iter().any(|name| is_html_file(name)))
    {
        return Ok(None);
    }

    let _guard = crate::AppLock::Serving.acquire(state, &app.id, false).await;
    let Some(_permits) = state.guards.asset_permit(&app.id).await else {
        return Ok(Some(crate::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Asset capacity reached.",
        )));
    };
    let Some(file) = build::public_file(state, app, candidates).await? else {
        return Ok(None);
    };
    if !supported(&file.path) {
        return Ok(None);
    }
    let html = is_html_file(&file.path);
    let cache = ArtifactCache::of(app);
    let mut response = if html && modules::is_on(&app.modules, "seo") {
        let bytes = file.read().await?;
        let Some(response) = seo::html_response_in(
            Some(&state.data_root),
            app,
            &file.path,
            &bytes,
            &seo::address(state, app),
            headers,
            &cache,
        ) else {
            return Ok(None);
        };
        response
    } else if let Some(response) = cache.conditional(headers) {
        response
    } else if method == Method::HEAD
        && let Some(size) = file.size
    {
        let mut response = cache.respond(headers, Vec::new(), &file.path);
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, size.into());
        response
    } else {
        cache.respond(headers, file.read().await?, &file.path)
    };
    if !file.current(state, app).await? {
        return Ok(None);
    }
    if method == Method::HEAD {
        *response.body_mut() = Body::empty();
    } else if html && navigation && !super::serving::prefetch(headers) {
        state.pending_views.record(state, &app.id, file.path);
    }
    response
        .extensions_mut()
        .insert(crate::security::PublicationHeaders::from_deployment(
            state, app,
        ));
    Ok(Some(response))
}

fn supported(name: &str) -> bool {
    is_html_file(name)
        || matches!(
            name.rsplit_once('.').map(|(_, ext)| ext),
            Some("css" | "js" | "png" | "jpg" | "webp" | "woff2")
        )
}
