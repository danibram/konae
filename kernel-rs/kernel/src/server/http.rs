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

/// Binds the port and serves the Kernel, with `extra` beside its routes.
pub async fn listen(startup: &Startup, state: AppState, extra: Router<AppState>, name: &str) -> Result<()> {
    let listener = bind(startup).await?;
    println!("{name} listening on {}", startup.port);
    serve(listener, state, extra).await?;
    Ok(())
}

/// Serves the Kernel, and `extra` beside its own routes, on a bound listener.
pub async fn serve(listener: tokio::net::TcpListener, state: AppState, extra: Router<AppState>) -> std::io::Result<()> {
    let exporter = state.otlp.clone();
    axum::serve(listener, ServiceExt::<Request>::into_make_service_with_connect_info::<std::net::SocketAddr>(stack(state, extra)))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    if let Some(exporter) = exporter { exporter.shutdown().await; }
    Ok(())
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

/// The Kernel's whole stack. The isolation headers and the path router wrap
/// the routes, so a path address is rewritten before routing and the headers
/// cover every response, the redirects included.
/// `extra` holds the routes of whoever starts the Kernel; they answer
/// before the Kernel's catch-all and inside the same layers.
pub fn stack(state: AppState, extra: Router<AppState>) -> tower::util::BoxCloneSyncService<Request, axum::response::Response, std::convert::Infallible> {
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
        .route("/_konae/{*path}", axum::routing::any(|| async { error(StatusCode::GONE, "Use authenticated MCP for platform operations.") }))
        .route("/{*path}", get(http::get_route).post(http::post_route))
        .route("/", get(serve_root))
        .layer(axum::middleware::from_fn_with_state(state.clone(), logical_route))
        .layer(axum::middleware::from_fn_with_state(state.clone(), maintenance::guard))
        .with_state(state.clone());
    let service = ServiceBuilder::new()
        .layer(axum::middleware::from_fn_with_state(state.clone(), logical_request))
        .layer(axum::middleware::from_fn_with_state(state.clone(), security::headers))
        .layer(axum::middleware::from_fn_with_state(state.clone(), hostname::redirect))
        .layer(axum::middleware::from_fn_with_state(state, path::route))
        .service(routes);
    tower::util::BoxCloneSyncService::new(service)
}

#[derive(Clone)]
pub(crate) struct Operation(pub(crate) Arc<tokio::sync::OwnedRwLockReadGuard<()>>);

#[derive(Clone)]
pub(crate) struct ActionRequest {
    pub(crate) _operation: Operation,
    pub(crate) cancellation: CancellationToken,
}

tokio::task_local! {
    pub(crate) static ACTION_REQUEST: ActionRequest;
}

#[derive(Clone)]
pub(crate) struct RuntimeAppCheck(pub(crate) String);

#[derive(Clone, Copy)]
pub(crate) struct DatabaseReadResponse;

async fn logical_request(State(state): State<AppState>, mut request: Request, next: axum::middleware::Next) -> Response {
    let installation = crate::app_recovery::storage::INSTALLATION_ID;
    if let Err(failure) = state.app_recovery.verify_available(installation).await {
        return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
    }
    let operation = Operation(Arc::new(state.copies.operations.clone().read_owned().await));
    request.extensions_mut().insert(operation);
    let response = next.run(request).await;
    if let Err(failure) = state.app_recovery.verify_available(installation).await {
        return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
    }
    response
}

async fn logical_route(State(state): State<AppState>, request: Request, next: axum::middleware::Next) -> Response {
    let deployment = crate::deployment_for(&state, request.headers()).await;
    let app_id = deployment.as_ref()
        .map(|app| app.id.as_str())
        .filter(|id| state.app_recovery.protects(id));
    if let Some(app_id) = app_id
        && let Err(failure) = state.app_recovery.ensure_available(app_id)
    {
        return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
    }
    let matched = request.extensions().get::<axum::extract::MatchedPath>().map(|path| path.as_str());
    let runtime = matched == Some("/_konae/mcp") && request.method() == Method::POST;
    let mut request = if matched == Some("/{*path}") && let Some(deployment) = deployment.as_ref() {
        match functions::http::dispatch(&state, deployment, request).await {
            Ok(response) => return verify_response(&state, app_id, response).await,
            Err(request) => request,
        }
    } else {
        request
    };
    if let Some(app_id) = app_id {
        if runtime {
            request.extensions_mut().insert(RuntimeAppCheck(app_id.to_owned()));
        } else if let Err(failure) = state.app_recovery.verify_available(app_id).await {
            return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
        }
    }
    serve_non_function(&state, request, next, app_id).await
}

async fn serve_non_function(
    state: &AppState,
    request: Request,
    next: axum::middleware::Next,
    app_id: Option<&str>,
) -> Response {
    // The legacy handlers join their SQLite work before releasing the copy gate.
    let operation = request.extensions().get::<Operation>().cloned();
    let cancellation = app_id.map(|_| CancellationToken::new());
    let _cancel_on_drop = cancellation.clone().map(CancellationToken::drop_guard);
    let task = tokio::spawn(async move {
        match (operation, cancellation) {
            (Some(operation), Some(cancellation)) => {
                ACTION_REQUEST.scope(ActionRequest { _operation: operation, cancellation }, next.run(request)).await
            }
            (operation, _) => {
                let _operation = operation;
                next.run(request).await
            }
        }
    });
    let response = task.await.unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    verify_response(state, app_id, response).await
}

async fn verify_response(state: &AppState, app_id: Option<&str>, response: Response) -> Response {
    if let Some(app_id) = app_id {
        let verified = if response.extensions().get::<DatabaseReadResponse>().is_some() {
            state.app_recovery.verify_read_response(app_id).await
        } else {
            state.app_recovery.verify_available(app_id).await
        };
        if let Err(failure) = verified {
            return error(StatusCode::SERVICE_UNAVAILABLE, &failure.to_string());
        }
    }
    response
}

pub async fn health(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({"ok": true, "kernel": "konae-rust", "version": 1,
        "copies": state.copies.health(),
        "files": {"store": state.files.store.kind(), "quotaBytes": state.files.limits.quota_bytes,
            "maxFileBytes": state.files.limits.max_file_bytes},
        "mail": state.accounts.queue.as_ref().map(|queue| queue.health())}))
}

pub fn same_origin(headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok());
    if let Some(site) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if site == "cross-site" {
            return false;
        }
    }
    match (
        headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()),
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
