use anyhow::Result;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use super::shared_deployment_for;
use crate::{
    AppState, Deployment, SignupMode, SignupPolicy, artifact, auth, authenticate_deployment, content_type, enter,
    error, google, http, is_private, layout, modules, own_page, safe_relative_path, seo, usage,
};

pub async fn serve_root(State(state): State<AppState>, headers: HeaderMap) -> Response {
    serve_key(state, headers, "index.html".into()).await
}

pub async fn login_page(
    State(state): State<AppState>,
    Query(back): Query<crate::app_accounts::session::ReturnQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(deployment) = shared_deployment_for(&state, &headers).await else {
        return artifact::no_app(&headers);
    };
    if !modules::is_on(&deployment.modules, "auth") {
        return error(StatusCode::NOT_FOUND, "Authentication is not enabled for this app.");
    }
    match require_page_session(&state, &deployment, &headers).await {
        Ok(()) => (StatusCode::SEE_OTHER, [(header::LOCATION, back.path(&state, &headers))]).into_response(),
        Err(response) => {
            use crate::app_accounts::screens;
            // Only the sign-in page is replaced. A limit or a storage failure keeps its answer, and a passkeys-only app
            // opened at another address first moves to the one that holds its passkeys.
            let elsewhere = crate::app_accounts::policy::passkeys_only(&deployment)
                && crate::passkeys::selected_origin(&state, &deployment, &headers).is_none();
            if response.status() != StatusCode::OK || elsewhere || back.asked_by_sign_in() {
                return response;
            }
            let page = back.path(&state, &headers);
            let query = url::form_urlencoded::Serializer::new(String::new()).append_pair("returnTo", &page).finish();
            screens::replaced(&state, &deployment, screens::SIGN_IN, &format!("?{query}")).await.unwrap_or(response)
        }
    }
}

pub async fn serve_artifact(
    State(state): State<AppState>,
    AxumPath(path): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    serve_key(state, headers, if path.is_empty() { "index.html".into() } else { path }).await
}

pub async fn serve_key(state: AppState, headers: HeaderMap, path: String) -> Response {
    serve_key_with_routes(state, headers, path, false).await
}

pub(crate) async fn serve_key_with_routes(
    state: AppState,
    headers: HeaderMap,
    path: String,
    check_pages: bool,
) -> Response {
    let selected_id = match shared_deployment_for(&state, &headers).await {
        Some(deployment) => deployment.id.clone(),
        None => return artifact::no_app(&headers),
    };
    let _serving = crate::AppLock::Serving.acquire(&state, &selected_id, false).await;
    let deployment = match shared_deployment_for(&state, &headers).await {
        Some(value) if value.id == selected_id => value,
        _ => return artifact::no_app(&headers),
    };
    let publication_headers = crate::security::PublicationHeaders::from_deployment(&state, &deployment);
    let discovery = if path == "index.html"
        && !is_private(&deployment)
        && modules::is_on(&deployment.modules, "seo")
        && crate::path::prefix(&headers).is_none()
    {
        seo::discovery::links(&state, &deployment).await
    } else {
        None
    };
    let mut response = serve_deployment(state, deployment, headers, path, check_pages).await;
    if let Some(links) = discovery
        && matches!(response.status(), StatusCode::OK | StatusCode::NOT_MODIFIED)
    {
        response.headers_mut().append(header::LINK, links);
    }
    response.extensions_mut().insert(publication_headers);
    response
}

async fn serve_deployment(
    state: AppState,
    deployment: impl Into<std::sync::Arc<Deployment>>,
    headers: HeaderMap,
    path: String,
    check_pages: bool,
) -> Response {
    let deployment = deployment.into();
    if is_private(&deployment) && path == "robots.txt" {
        return ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], "User-agent: *\nAllow: /\n").into_response();
    }
    if is_private(&deployment)
        && let Err(response) = require_page_session(&state, &deployment, &headers).await
    {
        return response;
    }
    if artifact::kernel_path(&path) {
        return artifact::not_found_page();
    }
    let address = modules::is_on(&deployment.modules, "seo")
        .then(|| std::sync::LazyLock::new(|| seo::address(&state, &deployment)));
    let cache = ArtifactCache::of(&deployment);
    if address.is_some()
        && !cache.private
        && path.starts_with(".well-known/")
        && let Some(response) = seo::discovery::catalog(&state, &deployment, &path, &headers, &cache).await
    {
        return response;
    }
    let navigation = is_document_navigation(&headers);
    let routing = artifact::routing(&deployment.manifest);
    let candidates = artifact::candidates(&path, routing);
    let seo_document = if address.is_some() {
        candidates.iter().any(|candidate| is_html_file(candidate))
            || matches!(path.as_str(), "robots.txt" | "sitemap.xml")
            || (routing == artifact::Routing::Spa
                && (!safe_relative_path(&path)
                    || tokio::fs::metadata(layout::dist(&state.data_root, &deployment.id).join(&path)).await.is_err()))
    } else {
        false
    };
    if !navigation
        && !seo_document
        && let Some(response) = cache.conditional(&headers)
        && safe_relative_path(&path)
        && tokio::fs::metadata(layout::dist(&state.data_root, &deployment.id).join(&path))
            .await
            .is_ok_and(|entry| entry.is_file())
    {
        return response;
    }
    if let Some(address) = &address {
        if matches!(path.as_str(), "robots.txt" | "sitemap.xml") {
            let resource = read_artifact(&state, &deployment, &path).await;
            if let Err(failure) = &resource
                && remote_failure(failure)
            {
                return error(StatusCode::SERVICE_UNAVAILABLE, "Published asset unavailable.");
            }
            if path == "robots.txt" {
                return seo::robots_response(&deployment, &path, resource.ok(), address, &headers, &cache, navigation)
                    .unwrap();
            }
            return seo::sitemap_response(&state, &deployment, &path, resource.ok(), address, &headers, &cache)
                .await
                .unwrap();
        }
    }
    for candidate in candidates {
        let result = read_artifact(&state, &deployment, &candidate).await;
        if let Err(failure) = &result
            && remote_failure(failure)
        {
            return error(StatusCode::SERVICE_UNAVAILABLE, "Published asset unavailable.");
        }
        if let Ok(bytes) = result {
            count_page_view(&state, &deployment, &headers, &candidate).await;
            if let Some(address) = &address
                && is_html_file(&candidate)
            {
                let html = || {
                    seo::html_response_in(
                        Some(&state.data_root),
                        &deployment,
                        &candidate,
                        &bytes,
                        address,
                        &headers,
                        &cache,
                    )
                    .unwrap()
                };
                if cache.private {
                    return html();
                }
                return seo::discovery::document(&state, &deployment, &candidate, &bytes, &headers, &cache, html).await;
            }
            return cache.respond(&headers, bytes, &candidate);
        }
    }

    if let Some(key) = path.strip_prefix("assets/") {
        return crate::app_folders::assets::serve(&layout::assets(&state.data_root, &deployment.id), key, &headers)
            .await;
    }

    if check_pages {
        let routes = http::route_table(&deployment);
        if routes.has_pages() {
            let page_path = format!("/{}", path.trim_start_matches('/'));
            if let Some(response) = http::serve_page_path(&state, &deployment, &routes, &page_path, &headers).await {
                return response;
            }
        }
    }

    if path == "favicon.ico" {
        return StatusCode::NO_CONTENT.into_response();
    }
    match routing {
        artifact::Routing::Spa => match read_artifact(&state, &deployment, "index.html").await {
            Ok(bytes) => {
                count_page_view(&state, &deployment, &headers, "index.html").await;
                let mut response = cache.respond(&headers, bytes, "index.html");
                if address.is_some() {
                    response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
                }
                response
            }
            Err(failure) if remote_failure(&failure) => {
                error(StatusCode::SERVICE_UNAVAILABLE, "Published asset unavailable.")
            }
            Err(_) => {
                let mut response = error(StatusCode::NOT_FOUND, "Artifact not found.");
                if is_private(&deployment) {
                    response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
                }
                response
            }
        },
        artifact::Routing::Pages => {
            let public_seo = address.is_some() && !cache.private;
            let mut response = if public_seo
                && seo::discovery::preferred_format(&headers) == seo::discovery::Format::Markdown
                && let Ok(body) = read_artifact(&state, &deployment, "404.md").await
            {
                let mut response = artifact_response(body, "404.md");
                *response.status_mut() = StatusCode::NOT_FOUND;
                response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
                crate::security::no_store(response)
            } else {
                let resource = read_artifact(&state, &deployment, "404.html").await;
                if let Err(failure) = &resource
                    && remote_failure(failure)
                {
                    return error(StatusCode::SERVICE_UNAVAILABLE, "Published asset unavailable.");
                }
                let bytes = resource.ok();
                not_found_response(bytes, cache.private, false)
            };
            if public_seo {
                response.headers_mut().append(header::VARY, HeaderValue::from_static("Accept"));
            }
            response
        }
    }
}

pub(super) fn is_html_file(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    path.ends_with(".html") || path.ends_with(".htm")
}

pub(super) fn is_document_navigation(headers: &HeaderMap) -> bool {
    crate::server::header_text(headers, "sec-fetch-dest").is_some_and(|value| value.eq_ignore_ascii_case("document"))
}

pub(super) fn prefetch(headers: &HeaderMap) -> bool {
    let header = |name| crate::server::header_text(headers, name).unwrap_or("");
    header("sec-purpose").contains("prefetch") || header("purpose").contains("prefetch")
}

pub async fn count_page_view(state: &AppState, deployment: &Deployment, headers: &HeaderMap, served_file: &str) {
    if !is_html_file(served_file) || !is_document_navigation(headers) || prefetch(headers) {
        return;
    }
    if headers.contains_key(header::COOKIE) && enter::entered_request(state, deployment, headers).await {
        return;
    }
    usage::count(&state.data_root, &deployment.id, usage::Operation::PageView(served_file.to_owned()));
}

#[derive(Debug)]
struct RemoteUnavailable;

impl std::fmt::Display for RemoteUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Published asset unavailable.")
    }
}

pub(crate) fn remote_failure(failure: &anyhow::Error) -> bool {
    failure.is::<RemoteUnavailable>()
}

pub async fn read_artifact(state: &AppState, deployment: &Deployment, path: &str) -> Result<Vec<u8>> {
    if !safe_relative_path(path) {
        anyhow::bail!("invalid artifact path");
    }
    let dist = layout::dist(&state.data_root, &deployment.id);
    match tokio::fs::read(dist.join(path)).await {
        Ok(bytes) => Ok(bytes),
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && state.files.store.kind() == "s3"
                && !tokio::fs::try_exists(dist).await? =>
        {
            let pending = layout::private(&state.data_root, &deployment.id)
                .join(crate::installation::source_objects::REBUILD_PENDING);
            if tokio::fs::try_exists(pending).await? {
                return Err(error.into());
            }
            match crate::app_recovery::build::installed_asset(state, deployment, path).await {
                Ok(Some(bytes)) => Ok(bytes),
                Ok(None) => Err(error.into()),
                Err(failure) => Err(failure.context(RemoteUnavailable)),
            }
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) async fn require_page_session(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
) -> Result<(), Response> {
    if authenticate_deployment(state, deployment, headers).await?.is_some() {
        return Ok(());
    }
    if crate::app_accounts::policy::passkeys_only(deployment) {
        return Err(crate::passkeys::login_page(
            state,
            deployment,
            headers,
            crate::app_accounts::policy::passkey_signup(deployment),
        ));
    }
    Err(private_login_page(
        &deployment.project_name,
        &deployment.signup_policy,
        state.accounts.verification,
        google::offered_here(state, deployment, headers),
        crate::passkeys::selected_origin(state, deployment, headers).is_some(),
    ))
}

pub fn private_login_page(
    app: &str,
    policy: &SignupPolicy,
    verification: auth::Verification,
    google: bool,
    passkeys: bool,
) -> Response {
    let verified = verification == auth::Verification::Required;
    let (note, create) = match policy.mode {
        SignupMode::Open if verified => {
            ("New here? Enter your email and create an account. We send a link to choose your password.", true)
        }
        SignupMode::Open => ("New here? Enter an email and password, then create an account.", true),
        SignupMode::Allowlist => ("Only email addresses on this app's list can create an account.", true),
        SignupMode::Invitation => {
            ("Only invited people can create an account. Open the link in your invitation email.", false)
        }
    };
    let app = own_page::escape(app);
    let passkey_signup = if passkeys && policy.mode == SignupMode::Open && policy.passkeys {
        format!(
            "<details><summary>New here? Create an account without email</summary>{}</details>",
            crate::passkeys::SIGNUP_FORM
        )
    } else {
        String::new()
    };
    let body = [
        r#"<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Sign in · "#,
        &app,
        r#"</title><style>"#,
        own_page::CSS,
        r#"</style><link rel="icon" href="data:,"><main><p class="kicker">"#,
        &app,
        r#"</p><h1>Sign in</h1><p>"#,
        note,
        "</p>",
        if passkeys {
            concat!(r#"<button type="button" id="passkey">Sign in with a passkey</button><p id="passkey-error" role="alert"></p><script>"#,
                include_str!("../app_accounts/passkeys.js"), "</script>")
        } else { "" },
        if google { google::BUTTON } else { "" },
        &passkey_signup,
        r#"<form id="auth"><label>Email <input name="email" type="email" required autocomplete="email"></label><label>Password <input name="password" type="password" minlength="8" required autocomplete="current-password"></label><button formaction="/_konae/auth/login">Sign in</button>"#,
        if create && verified {
            r#"<button formaction="/_konae/auth/signup" formnovalidate>Create account</button>"#
        } else if create {
            r#"<button formaction="/_konae/auth/signup">Create account</button>"#
        } else {
            ""
        },
        r#"<p id="error" role="alert"></p><a id="forgot" href="/_konae/account">Forgot your password?</a></form></main><script>{const m=/^\/p\/([^\/]+)(\/|$)/.exec(location.pathname);const prefix=m?'/p/'+m[1]:'';document.querySelector('#forgot').href=prefix+'/_konae/account';document.querySelector('#auth').addEventListener('submit',async e=>{e.preventDefault();const path=prefix+new URL(e.submitter?.formAction||'/_konae/auth/login',location.href).pathname;const form=new FormData(e.currentTarget);const response=await fetch(path,{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({email:form.get('email'),password:form.get('password')})});const body=await response.json().catch(()=>({}));if(response.status===202){document.querySelector('#error').textContent=body.result.message;return}if(response.ok){location.reload();return}document.querySelector('#error').textContent=body.error||'Sign in failed.'})}</script></html>"#,
    ].concat();
    let mut response = Response::new(Body::from(body));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    response = crate::security::no_store(response);
    response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    response
}

pub struct ArtifactCache {
    pub version: String,
    pub private: bool,
}

impl ArtifactCache {
    pub fn of(deployment: &Deployment) -> Self {
        Self { version: deployment.artifact_version.clone(), private: is_private(deployment) }
    }

    pub(crate) fn for_document(&self, deployment: &Deployment, digest: impl AsRef<[u8]>) -> Self {
        Self { version: format!("{}-{}", deployment.artifact_version, hex::encode(digest)), private: self.private }
    }

    pub fn version_tag(&self) -> String {
        format!("\"{}\"", self.version)
    }

    pub fn control(&self) -> HeaderValue {
        HeaderValue::from_static(if self.private { "private, no-cache" } else { "public, no-cache" })
    }

    pub fn not_modified(&self, tag: String) -> Response {
        let mut response = StatusCode::NOT_MODIFIED.into_response();
        if let Ok(value) = HeaderValue::from_str(&tag) {
            response.headers_mut().insert(header::ETAG, value);
        }
        response.headers_mut().insert(header::CACHE_CONTROL, self.control());
        response
    }

    pub(super) fn conditional(&self, headers: &HeaderMap) -> Option<Response> {
        let tag = self.version_tag();
        etag_matches(headers, &tag).then(|| self.not_modified(tag))
    }

    pub fn respond(&self, headers: &HeaderMap, bytes: Vec<u8>, path: &str) -> Response {
        if let Some(response) = self.conditional(headers) {
            return response;
        }
        let tag = self.version_tag();
        let mut response = artifact_response(bytes, path);
        if let Ok(value) = HeaderValue::from_str(&tag) {
            response.headers_mut().insert(header::ETAG, value);
        }
        response.headers_mut().insert(header::CACHE_CONTROL, self.control());
        response
    }
}

pub fn etag_matches(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|candidate| candidate.trim())
        .any(|candidate| candidate.strip_prefix("W/").unwrap_or(candidate) == tag)
}

pub fn artifact_response(bytes: Vec<u8>, path: &str) -> Response {
    let mut response = Response::new(Body::from(bytes));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(path)));
    response.headers_mut().insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

pub(crate) fn not_found_response(bytes: Option<Vec<u8>>, private: bool, noindex: bool) -> Response {
    let mut response = match bytes {
        Some(bytes) => artifact_response(bytes, "404.html"),
        None => artifact::not_found_page(),
    };
    *response.status_mut() = StatusCode::NOT_FOUND;
    if noindex {
        response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    }
    if private {
        response.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    }
    response
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifact_etags_match_explicit_tags_including_weak_tags() {
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(!etag_matches(&headers, "\"current\""));

        headers.append(header::IF_NONE_MATCH, HeaderValue::from_static("\"old\", W/\"current\""));
        assert!(etag_matches(&headers, "\"current\""));
    }

    #[test]
    fn private_not_found_responses_are_never_stored() {
        for bytes in [Some(b"private 404".to_vec()), None] {
            let response = not_found_response(bytes, true, true);
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.headers()[header::CACHE_CONTROL], "private, no-store");
            assert_eq!(response.headers()["x-robots-tag"], "noindex");
        }
    }

    #[test]
    fn public_not_found_response_keeps_its_existing_headers() {
        let response = not_found_response(Some(b"public 404".to_vec()), false, false);
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(!response.headers().contains_key(header::CACHE_CONTROL));
        assert!(!response.headers().contains_key("x-robots-tag"));
    }

    #[tokio::test]
    async fn a_waiting_publisher_does_not_block_page_database_reads() {
        let root = std::env::temp_dir().join(format!("konae-serving-lock-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::for_test(&root);
        let release = crate::named_lock(&state, "publish:fixture", false).await;
        let publisher_state = state.clone();
        let publisher = tokio::spawn(async move {
            let _release = crate::named_lock(&publisher_state, "publish:fixture", true).await;
            let _database = crate::named_lock(&publisher_state, "fixture", true).await;
        });
        tokio::task::yield_now().await;
        let database_read =
            tokio::time::timeout(std::time::Duration::from_secs(1), crate::named_lock(&state, "fixture", false))
                .await
                .expect("a queued publisher must not block a shared database read");
        drop(database_read);
        drop(release);
        tokio::time::timeout(std::time::Duration::from_secs(1), publisher)
            .await
            .expect("the publisher should continue after the release snapshot ends")
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod asset_domain {
    use super::*;
    use crate::accounts::tests::{APP_HOST, Fixture, fixture};
    use crate::domain::TEST_DOMAIN_READS;
    use serde_json::json;

    async fn published() -> (Fixture, Deployment) {
        let app = fixture(crate::auth::Verification::Local, false);
        let mut deployment = app.app(APP_HOST).await;
        deployment.modules.insert("seo".into(), json!({"on":true}));
        let dist = layout::dist(&app.root, &deployment.id);
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("app.css"), "body{}").unwrap();
        std::fs::write(dist.join("index.html"), "<head><title>Home</title></head>").unwrap();
        let private = layout::private(&app.root, &deployment.id);
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(
            private.join(crate::domain::RECORD_FILE),
            json!({
                "hostname":"site.example.test", "token":"test", "verified":true, "createdAt":1,
            })
            .to_string(),
        )
        .unwrap();
        (app, deployment)
    }

    #[tokio::test]
    async fn asset_validators_and_html_follow_the_current_publication() {
        let (app, deployment) = published().await;
        let serve =
            |headers, path: &str| serve_deployment(app.state.clone(), deployment.clone(), headers, path.into(), false);
        TEST_DOMAIN_READS.set(0);
        let css = serve(HeaderMap::new(), "app.css").await;
        assert_eq!(css.status(), StatusCode::OK);
        let mut headers = HeaderMap::new();
        headers.insert(header::IF_NONE_MATCH, css.headers()[header::ETAG].clone());
        let cached = serve(headers.clone(), "app.css").await;
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(TEST_DOMAIN_READS.get(), 0);
        assert_eq!(cached.headers()[header::CACHE_CONTROL], css.headers()[header::CACHE_CONTROL]);
        assert_eq!(crate::tests::body_text(cached).await, "");
        assert_eq!(crate::tests::body_text(css).await, "body{}");
        let page = serve(headers, "index.html").await;
        assert_eq!(page.status(), StatusCode::OK);
        let mut previous = HeaderMap::new();
        previous.insert(header::IF_NONE_MATCH, page.headers()[header::ETAG].clone());
        assert!(crate::tests::body_text(page).await.contains("site.example.test"));
        std::fs::remove_file(layout::private(&app.root, &deployment.id).join(crate::domain::RECORD_FILE)).unwrap();
        let page = serve(previous, "index.html").await;
        assert_eq!(page.status(), StatusCode::OK);
        assert!(crate::tests::body_text(page).await.contains(APP_HOST));
    }

    #[tokio::test]
    #[ignore = "manual benchmark of static asset responses on a verified domain"]
    async fn bench_round2_assets() {
        let (app, deployment) = published().await;
        for status in [StatusCode::OK, StatusCode::NOT_MODIFIED] {
            let mut headers = HeaderMap::new();
            if status == StatusCode::NOT_MODIFIED {
                let tag = ArtifactCache::of(&deployment).version_tag();
                headers.insert(header::IF_NONE_MATCH, tag.parse().unwrap());
            }
            let mut samples = Vec::new();
            for run in 0..550 {
                let response =
                    serve_deployment(app.state.clone(), deployment.clone(), headers.clone(), "app.css".into(), false);
                if run == 50 {
                    TEST_DOMAIN_READS.set(0);
                }
                let start = std::time::Instant::now();
                let result = response.await;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(result.status(), status);
                if run >= 50 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!(
                "assets status={} n=500 p50={} p95={} ns domain_reads={}",
                status.as_u16(),
                samples[249],
                samples[474],
                TEST_DOMAIN_READS.get()
            );
        }
    }
}
