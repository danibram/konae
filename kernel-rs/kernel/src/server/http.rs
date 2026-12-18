use std::sync::Arc;

use anyhow::Result;
use axum::{Json, Router, ServiceExt};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use tower::ServiceBuilder;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::{
    AppState, Startup, accounts, bind, enter, error, functions, google, hostname, http,
    invitations, login, login_page, mail, maintenance, own_page, path, runtime, security,
    serve_root, signup,
};

pub fn header_text(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

pub(super) fn host_origin(state: &AppState, headers: &HeaderMap) -> String {
    let scheme = if state.public_origin.starts_with("https://") { "https" } else { "http" };
    let host = header_text(headers, header::HOST).unwrap_or("localhost");
    format!("{scheme}://{host}")
}

pub(crate) fn declared_body_exceeds(headers: &HeaderMap, maximum: usize) -> bool {
    header_text(headers, header::CONTENT_LENGTH)
        .and_then(|value| value.parse::<usize>().ok())
        .is_some_and(|length| length > maximum)
}

pub async fn read_json_payload<T: serde::de::DeserializeOwned>(
    request: Request,
    limit: usize,
    unreadable: impl FnOnce() -> Response,
    malformed: impl FnOnce() -> Response,
) -> Result<(T, axum::body::Bytes), Response> {
    let bytes = axum::body::to_bytes(request.into_body(), limit).await.map_err(|_| unreadable())?;
    let value = serde_json::from_slice(&bytes).map_err(|_| malformed())?;
    Ok((value, bytes))
}

pub fn request_peer(request: &Request) -> Option<std::net::SocketAddr> {
    request.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|info| info.0)
}

pub async fn listen(startup: &Startup, state: AppState, extra: Router<AppState>, name: &str) -> Result<()> {
    let listener = bind(startup).await?;
    println!("{name} listening on {}", startup.port);
    serve(listener, state, extra).await?;
    Ok(())
}

pub async fn serve(listener: tokio::net::TcpListener, state: AppState, extra: Router<AppState>) -> std::io::Result<()> {
    let shutdown = state.clone();
    let (listener, stop) = draining_listener(listener);
    axum::serve(listener, ServiceExt::<Request>::into_make_service_with_connect_info::<std::net::SocketAddr>(stack(state, extra)))
        .with_graceful_shutdown(stop).await?;
    if !tokio::task::spawn_blocking(crate::usage::drain).await.unwrap_or(false) {
        eprintln!("The Kernel stopped before draining Usage.");
    }
    shutdown.shutdown_exporters().await;
    Ok(())
}

struct Admission {
    listener: tokio::net::TcpListener,
    closed: CancellationToken,
}

impl axum::serve::Listener for Admission {
    type Io = tokio::net::TcpStream;
    type Addr = std::net::SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => std::future::pending().await,
            incoming = axum::serve::Listener::accept(&mut self.listener) => incoming,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

pub fn draining_listener(listener: tokio::net::TcpListener) -> (
    axum::serve::TapIo<
        impl axum::serve::Listener<Io = tokio::net::TcpStream, Addr = std::net::SocketAddr>,
        impl FnMut(&mut tokio::net::TcpStream) + Send + 'static,
    >,
    impl Future<Output = ()> + Send + 'static,
) {
    use axum::serve::ListenerExt;
    let closed = CancellationToken::new();
    let admission = Admission { listener, closed: closed.clone() };
    let stop = async move {
        shutdown_signal().await;
        closed.cancel();
        // Leave new connections in the supervisor's queue while Hyper reads
        // the first request on sockets accepted just before the signal.
        if std::env::var_os("KONAE_LISTEN_FD").is_some() {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    };
    (admission.tap_io(|socket| { let _ = socket.set_nodelay(true); }), stop)
}

pub async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("register termination signal");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    { let _ = tokio::signal::ctrl_c().await; }
}

pub fn stack(state: AppState, extra: Router<AppState>) -> tower::util::BoxCloneSyncService<Request, axum::response::Response, std::convert::Infallible> {
    let shared = Arc::new(state.clone());
    let routes = Router::new()
        .route("/_konae/health", get(health))
        .route("/_konae/auth/signup", post(signup))
        .route("/_konae/auth/login", post(login))
        .route("/_konae/login", get(login_page))
        .route("/_konae/fonts/{name}", get(own_page::font))
        .merge(runtime::routes())
        .merge(crate::documents::routes())
        .merge(extra)
        .merge(google::routes())
        .merge(accounts::routes())
        .merge(http::routes())
        .merge(invitations::routes())
        .merge(enter::routes())
        .merge(mail::routes())
        .merge(crate::file_intake::email_routes())
        .route("/_konae/{*path}", axum::routing::any(|| async { error(StatusCode::GONE, "Use authenticated MCP for platform operations.") }))
        .route("/{*path}", get(http::get_route).post(http::post_route))
        .route("/", get(serve_root))
        .layer(axum::middleware::from_fn_with_state(shared.clone(), logical_route))
        .layer(axum::middleware::from_fn_with_state(shared.clone(), maintenance::guard))
        .with_state(state);
    let service = ServiceBuilder::new()
        .layer(axum::middleware::from_fn_with_state(shared.clone(), logical_request))
        .layer(axum::middleware::from_fn_with_state(shared.clone(), security::headers))
        .layer(axum::middleware::from_fn_with_state(shared.clone(), hostname::redirect))
        .layer(axum::middleware::from_fn_with_state(shared, path::route))
        .service(routes);
    tower::util::BoxCloneSyncService::new(service)
}

#[derive(Clone)]
pub(crate) struct Operation(pub(crate) Arc<tokio::sync::OwnedRwLockReadGuard<()>>);

tokio::task_local! {
    pub(crate) static ACTION_REQUEST: crate::actions::group_commit::BatchAdmission;
}

#[derive(Clone)]
pub(crate) struct RuntimeAppCheck(pub(crate) String);

#[derive(Clone, Copy)]
pub(crate) struct DatabaseReadResponse;

#[derive(Clone, Copy)]
pub(super) struct DrillTiming {
    pub started: std::time::Instant,
    pub admitted: std::time::Instant,
}

#[derive(Clone, Copy)]
pub(super) struct DrillReply {
    pub request: DrillTiming,
    pub routed: std::time::Instant,
    pub authenticated: std::time::Instant,
    pub answered: std::time::Instant,
}

impl DrillReply {
    fn header(&self) -> String {
        let start = [self.request.started, self.request.admitted, self.routed,
                     self.authenticated, self.answered, std::time::Instant::now()];
        ["installation", "route", "caller", "action", "verify"].iter().zip(start.windows(2))
            .map(|(name, pair)| format!("{name};dur={:.3}", (pair[1]-pair[0]).as_secs_f64()*1000.0))
            .collect::<Vec<_>>().join(", ")
    }
}

async fn logical_request(State(state): State<Arc<AppState>>, mut request: Request, next: axum::middleware::Next) -> Response {
    static DRILL: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("KONAE_TEST_TIMING").as_deref() == Ok("1")
            && std::env::var("KONAE_BIND").as_deref() == Ok("127.0.0.1")
    });
    let started = (*DRILL).then(std::time::Instant::now);
    let installation = crate::app_recovery::storage::INSTALLATION_ID;
    let host = request.headers().get(header::HOST).cloned();
    let available = async {
        state.app_recovery.verify_available(installation).await?;
        let operation = Operation(Arc::new(state.copies.operations.clone().read_owned().await));
        request.extensions_mut().insert(operation);
        if let Some(started) = started {
            request.extensions_mut().insert(DrillTiming { started, admitted: std::time::Instant::now() });
        }
        let mut response = next.run(request).await;
        state.app_recovery.verify_available(installation).await?;
        if started.is_some() && let Some(measured) = response.extensions_mut().remove::<DrillReply>()
            && let Ok(value) = measured.header().parse()
        {
            response.headers_mut().insert("server-timing", value);
        }
        Ok::<_, anyhow::Error>(response) }.await;
    match available {
        Ok(response) => response,
        Err(failure) => {
            let mut request_host = HeaderMap::new();
            if let Some(host) = host { request_host.insert(header::HOST, host); }
            let mut response = security::platform_error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
            security::isolate_response(response.headers_mut(), security::hsts(&state, &request_host), true);
            response
        }
    }
}

async fn logical_route(State(state): State<Arc<AppState>>, request: Request, next: axum::middleware::Next) -> Response {
    let deployment = crate::routing::shared_deployment_for(&state, request.headers(), None).await;
    let app_id = deployment.as_ref().map(|app| app.id.as_str()).filter(|id| state.app_recovery.protects(id));
    if let Some(app) = &deployment
        && request.extensions().get::<axum::extract::MatchedPath>().is_some_and(|p| matches!(p.as_str(), "/" | "/{*path}"))
        && let Ok(Some(response)) = crate::routing::public_asset(
            &state, request.method(), request.headers(), request.uri().path(), app,
        ).await
    {
        return response;
    }
    let app_handle = if let Some(app_id) = app_id {
        match state.open_app(app_id).await {
            Ok(handle) => handle,
            Err(failure) => return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string()),
        }
    } else { None };
    if let Some(app_id) = app_id
        && let Err(failure) = state.app_recovery.ensure_available(app_id)
    {
        return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
    }
    // A cold open can replace the cached deployment with the authenticated cut.
    // Never dispatch Functions with a route or permissions from the old copy.
    let refreshed = if let Some(id) = app_id {
        match crate::routing::shared_deployment_for(&state, request.headers(), None).await {
            Some(current) if current.id == id => Some(current),
            _ => return error(StatusCode::SERVICE_UNAVAILABLE, "The app route changed while opening. Retry the request."),
        }
    } else { None };
    let deployment = refreshed.as_ref().or(deployment.as_ref());
    let matched = request.extensions().get::<axum::extract::MatchedPath>().map(|path| path.as_str());
    let runtime = matched == Some("/_konae/mcp") && request.method() == Method::POST;
    let mut request = if matched == Some("/{*path}") && let Some(deployment) = deployment {
        match functions::http::dispatch(&state, deployment, request).await {
            Ok(response) => return verify_response(&state, app_id, response).await,
            Err(request) => request,
        }
    } else {
        request };
    if let Some(app_id) = app_id {
        if runtime {
            request.extensions_mut().insert(RuntimeAppCheck(app_id.to_owned()));
        } else if let Err(failure) = state.app_recovery.verify_available(app_id).await {
            return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
        }
    }
    serve_non_function(&state, request, next, app_id, app_handle.clone()).await
}

async fn serve_non_function(
    state: &AppState,
    request: Request,
    next: axum::middleware::Next,
    app_id: Option<&str>,
    app_handle: Option<crate::app_lifecycle::AppHandle>,
) -> Response {
    let operation = request.extensions().get::<Operation>().cloned();
    let cancellation = app_id.map(|_| CancellationToken::new());
    let _cancel_on_drop = cancellation.clone().map(CancellationToken::drop_guard);
    let task = tokio::spawn(async move {
        // The spawned handler can outlive a disconnected caller.
        let _app_handle = app_handle;
        match (operation, cancellation) {
            (Some(operation), Some(cancellation)) => {
                let admission = crate::actions::group_commit::BatchAdmission { _operation: operation.0, cancellation };
                ACTION_REQUEST.scope(admission, next.run(request)).await
            }
            (operation, _) => {
                let _operation = operation;
                next.run(request).await } } });
    let response = task.await.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    verify_response(state, app_id, response).await
}

async fn verify_response(state: &AppState, app_id: Option<&str>, response: Response) -> Response {
    if let Some(app_id) = app_id {
        let verified = if response.extensions().get::<DatabaseReadResponse>().is_some() {
            state.app_recovery.verify_read_response(app_id).await
        } else {
            state.app_recovery.verify_available(app_id).await };
        if let Err(failure) = verified { return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string()); }
    }
    response
}

pub async fn health(State(state): State<AppState>) -> impl IntoResponse {
    let reads = konae_backup::database_log::lease_read_counts();
    Json(json!({"ok": true, "kernel": "konae-rust", "version": 1,
        "copies": state.copies.health(),
        "files": {"store": state.files.store.kind(), "quotaBytes": state.files.limits.quota_bytes,
            "maxFileBytes": state.files.limits.max_file_bytes},
        "mail": state.accounts.queue.as_ref().map(|queue| queue.health()),
        "leaseReads": {"skipped": reads.skipped, "verified": reads.verified}}))
}

pub fn same_origin(headers: &HeaderMap) -> bool {
    let host = header_text(headers, header::HOST);
    if let Some(site) = header_text(headers, "sec-fetch-site") {
        if site == "cross-site" {
            return false;
        }
    }
    match (
        header_text(headers, header::ORIGIN),
        host,
    ) {
        (Some(origin), Some(host)) => url::Url::parse(origin).ok().is_some_and(|origin| {
            let expected = url::Url::parse(&format!("{}://{host}", origin.scheme())).ok();
            expected.is_some_and(|expected| origin.origin() == expected.origin())
        }),
        (Some(_), None) => false,
        (None, _) => true,
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use tower::ServiceExt;

    #[tokio::test]
    async fn installation_rejections_carry_isolation_headers_before_and_after_a_handler() {
        let root = std::env::temp_dir().join(format!("konae-availability-{}", uuid::Uuid::new_v4()));
        let installation = crate::app_recovery::storage::INSTALLATION_ID;
        for unavailable_at_entry in [true, false] {
            let state = AppState { public_origin: "https://editor.example".into(), ..AppState::for_test(&root) };
            if unavailable_at_entry { state.app_recovery.mark_unavailable(installation); }
            let extra = Router::new().route("/_konae/probe", get(move |State(state): State<AppState>| async move {
                state.app_recovery.mark_unavailable(installation);
                StatusCode::OK }));
            let request = Request::builder().uri("/_konae/probe").header(header::HOST, "editor.example")
                .body(axum::body::Body::empty()).unwrap();
            let response = tower::ServiceExt::oneshot(stack(state, extra), request).await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(response.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(response.headers()[header::STRICT_TRANSPORT_SECURITY], security::HSTS);
            assert_eq!(response.headers()[header::CONTENT_SECURITY_POLICY], security::PLATFORM_POLICY);
            assert_eq!(response.headers()["x-robots-tag"], "noindex");
        }
    }

    #[tokio::test]
    async fn shared_middleware_reads_the_current_deployment_for_each_request() {
        let root = std::env::temp_dir().join(format!("konae-live-route-{}", uuid::Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let service = stack(state.clone(), Router::new());
        let host = "notes.localhost";
        for id in ["first-app", "second-app"] {
            maintenance::pause_for_test(&root, id, true);
            state.deployments.write().await.insert(host.into(), deployment(id, host));
            let request = Request::builder()
                .uri("/probe")
                .header(header::HOST, host)
                .header(path::RESOLVED_HEADER, "first-app")
                .body(axum::body::Body::empty()).unwrap();
            let response = service.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let html = std::str::from_utf8(&body).unwrap();
            assert!(html.contains(&format!("<title>{id} is in maintenance</title>")));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn updating_one_app_preserves_outstanding_readers_and_other_apps() {
        let mut live = crate::deployments::LiveDeployments::default();
        for host in ["alpha", "other"] {
            live.insert(host.into(), deployment(host, host));
        }
        let alpha = live.shared_by_host("alpha").unwrap();
        let other = live.shared_by_host("other").unwrap();
        live.by_id_mut("alpha").unwrap().manifest["visibility"] = serde_json::json!("private");
        let updated = live.shared_by_id("alpha").unwrap();
        assert_eq!(alpha.manifest["visibility"], "public");
        assert_eq!(updated.manifest["visibility"], "private");
        assert!(Arc::ptr_eq(&other, &live.shared_by_id("other").unwrap()));
        live.remove("alpha");
        assert!(live.shared_by_id("alpha").is_none());
        assert_eq!(updated.manifest["visibility"], "private");
    }

    #[tokio::test]
    async fn a_dormant_app_open_failure_returns_503_without_blocking_another_app() {
        let root = std::env::temp_dir().join(format!("konae-app-open-503-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let state = AppState::for_test(&root);
        let broken = deployment("fixture-broken", "broken.localhost");
        let healthy = deployment("fixture-healthy", "healthy.localhost");
        *state.deployments.write().await = crate::deployments::LiveDeployments::from([
            (broken.hostname.clone(), broken),
            (healthy.hostname.clone(), healthy),
        ]);
        state.app_recovery.mark_unavailable("fixture-broken");
        crate::installation::app_catalog::tombstone(&state, "fixture-broken").await.unwrap();

        let app = Router::new().route("/probe", get(|| async { StatusCode::NO_CONTENT }));
        let service = stack(state, app);
        let request = |host: &'static str| Request::builder()
            .uri("/probe").header(header::HOST, host)
            .body(axum::body::Body::empty()).unwrap();
        let broken_response = service.clone().oneshot(request("broken.localhost")).await.unwrap();
        assert_eq!(broken_response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let healthy_response = service.oneshot(request("healthy.localhost")).await.unwrap();
        assert_eq!(healthy_response.status(), StatusCode::NO_CONTENT);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn deployment(id: &str, hostname: &str) -> crate::Deployment {
        crate::Deployment {
            id: id.into(), project_id: id.into(), project_name: id.into(), slug: id.into(),
            url: format!("http://{hostname}"), created_at: crate::now_ms(), released_at: 0,
            source_digest: None, manifest: serde_json::json!({"visibility":"public"}),
            hostname: hostname.into(), actions: "{}".into(), artifact_version: "v1".into(),
            signup_policy: crate::SignupPolicy::default(),
            sign_in_methods: crate::default_sign_in_methods(), modules: crate::modules::defaults(),
            contact_email: None, released_schema: String::new(), server: None,
        }
    }
}
