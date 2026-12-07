use std::{
    collections::{BTreeMap, HashMap},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tower::ServiceExt;
use url::Url;
use uuid::Uuid;

use crate::{Konae, Stack, mcp::Owner};
use futures_util::{FutureExt, future::BoxFuture};
use kernel::{AppLock, DeployInput, Deployment, now_ms};

const LIFETIME_MS: u64 = 15 * 60 * 1000;
const TEST_EMAIL: &str = "review@example.invalid";

#[derive(Clone)]
pub(crate) struct Reviews {
    by_host: Arc<Mutex<HashMap<String, Target>>>,
    slots: Arc<tokio::sync::Semaphore>,
    unavailable: Option<String>,
}

impl Default for Reviews {
    fn default() -> Self {
        Self {
            by_host: Default::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(8)),
            unavailable: None,
        }
    }
}

impl Reviews {
    pub(crate) async fn configure(state: &mut kernel::AppState) -> Self {
        let mut reviews = Self::default();
        if crate::builds::managed() {
            let result = match configured_domain(state) {
                Ok(suffix) => kernel::domain::reserve_host_namespace(state, suffix).await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                eprintln!("Build review unavailable. {error}");
                reviews.unavailable = Some(error.to_string());
            }
        }
        reviews
    }
}

#[derive(Clone)]
struct Target {
    owner: String,
    project: String,
    receipt: Value,
    published_access: String,
    expires: u64,
    client: reqwest::Client,
}

fn configured_domain(state: &kernel::AppState) -> Result<String> {
    let owner = Url::parse(&state.public_origin)?;
    let installed = owner.host_str().context("Missing owner host.")?;
    let domain = std::env::var("KONAE_REVIEW_DOMAIN")
        .ok()
        .or_else(|| kernel::is_local_host(installed).then(|| "review.localhost".into()))
        .context("Set KONAE_REVIEW_DOMAIN to a dedicated wildcard review domain.")?
        .to_ascii_lowercase();
    ensure!(
        domain.len() < 220
            && domain.contains('.')
            && domain
                .split('.')
                .all(|label| (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')),
        "Invalid review domain."
    );
    ensure!(
        !kernel::domain::in_namespace(&domain, state.host_suffix.trim_start_matches('.'))
            && !std::iter::once(&state.public_origin)
                .chain(state.own_origins.iter())
                .chain(state.path_origin.iter())
                .filter_map(|origin| Url::parse(origin).ok())
                .any(|url| url
                    .host_str()
                    .is_some_and(|host| kernel::domain::in_namespace(&domain, host))),
        "Use a review domain separate from the owner and published apps."
    );
    ensure!(
        owner.scheme() == "https"
            || (owner.scheme() == "http"
                && kernel::is_local_host(&domain)
                && kernel::is_local_host(installed)),
        "Remote build review requires HTTPS."
    );
    Ok(domain)
}

fn access_digest(app: Option<&Deployment>) -> String {
    let policy = app.map(|app| {
        json!([
            kernel::is_private(app),
            app.signup_policy,
            app.sign_in_methods,
            app.modules
        ])
    });
    kernel::digest(
        serde_json::to_string(&policy)
            .expect("access policy is JSON")
            .as_bytes(),
    )
}

fn payload(input: DeployInput, published: Option<&Deployment>) -> Value {
    let mut policy = published
        .map(|app| {
            app.signup_policy
                .for_republish(kernel::is_private(app), &input.visibility)
        })
        .or(input.initial_signup_policy);
    // Membership lists can contain real addresses. Keep their admission mode in the fixture.
    if let Some(policy) = &mut policy {
        policy.allowlist.retain(|entry| entry.ends_with(".invalid"));
    }
    let mut modules = published
        .map(|app| app.modules.clone())
        .or(input.initial_modules);
    if let Some(auth) = modules
        .as_mut()
        .and_then(|modules| modules.get_mut("auth"))
        .and_then(Value::as_object_mut)
    {
        auth.remove("signupPolicy");
        auth.remove("signInMethods");
    }
    let visibility = if published.is_some_and(kernel::is_private) {
        "private"
    } else {
        &input.visibility
    };
    let project = input.project;
    let artifact = input.artifact;
    json!({
        "project":{"id":project.id,"name":project.name,"slug":project.slug,"manifest":project.manifest,
                   "files":project.files,"encodings":project.encodings,"directories":project.directories},
        "visibility":visibility,
        "artifact":{"version":artifact.version,"entrypoint":artifact.entrypoint,"files":artifact.files,"encodings":artifact.encodings},
        "serverArtifact":input.server_artifact,
        "initialSignupPolicy":policy,
        "initialSignInMethods":published.map(|app| app.sign_in_methods.clone()).or(input.initial_sign_in_methods),
        "initialModules":modules
    })
}

struct Directory(PathBuf);

impl Directory {
    fn create() -> Result<Self> {
        let path = PathBuf::from("/tmp").join(format!("konae-review-{}", Uuid::new_v4().simple()));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn command(root: &Path) -> Result<tokio::process::Command> {
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .arg("build-review-serve")
        .env_clear()
        .current_dir(root)
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("KONAE_DATA_DIR", root)
        .env("KONAE_BIND", "127.0.0.1")
        .env("KONAE_EXECUTION_MODE", "test")
        .env("KONAE_FUNCTIONS_WASM_CACHE", root.join("cache"))
        .env("TOKIO_WORKER_THREADS", "2")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    for name in [
        "KONAE_FUNCTIONS_RUNNER",
        "KONAE_FUNCTIONS_RUNNER_KIND",
        "KONAE_FUNCTIONS_PREPARER",
        "KONAE_FUNCTIONS_CGROUP",
        "KONAE_FUNCTIONS_UID",
        "KONAE_FUNCTIONS_GID",
        "KONAE_FUNCTIONS_DEVELOPMENT",
        "KONAE_FUNCTIONS_TIMEOUT_MS",
        "KONAE_FUNCTIONS_IDLE_MS",
        "KONAE_FUNCTIONS_WASM_CACHE_BYTES",
        "KONAE_FUNCTIONS_INSTANCES",
        "KONAE_FUNCTIONS_APP_SLOTS",
        "KONAE_FUNCTIONS_ADMISSION",
        "KONAE_FUNCTIONS_DEPLOYMENT_ADMISSION",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    Ok(command)
}

pub(crate) fn open<'a>(
    state: &'a Konae,
    owner: &'a Owner,
    args: &'a Value,
) -> BoxFuture<'a, Result<Value>> {
    open_review(state, owner, args).boxed()
}

async fn open_review(state: &Konae, owner: &Owner, args: &Value) -> Result<Value> {
    let field = |key: &str| {
        args[key]
            .as_str()
            .with_context(|| format!("{key} is required."))
    };
    let project = field("projectId")?;
    let reference = field("buildRef")?;
    let candidate = field("candidateDigest")?;
    let digest = field("reviewedArtifactDigest")?;
    let scope = ["read", "write", "publish"]
        .into_iter()
        .find(|scope| owner.scopes.iter().any(|held| held == scope))
        .context("Permission denied for build review.")?;
    owner.require(scope, Some(project))?;
    let suffix = state.reserved_host_namespace.as_deref().with_context(|| {
        state
            .reviews
            .unavailable
            .as_deref()
            .unwrap_or("Build review is disabled.")
            .to_owned()
    })?;
    let _guard = AppLock::Project.acquire(state, project, true).await;
    let (input, valid_until) =
        super::release::reviewed_input(state, owner, project, reference, candidate, digest).await?;
    let published = kernel::find_project_deployment(&*state.deployments.read().await, project);
    let published_access = access_digest(published.as_ref());
    let reviews = &state.reviews;
    if let Some(target) = reviews.by_host.lock().unwrap().values().find(|target| {
        target.owner == owner.id
            && target.project == project
            && target.published_access == published_access
            && target.expires > now_ms()
            && target.receipt["buildRef"] == reference
            && target.receipt["candidateDigest"] == candidate
            && target.receipt["reviewedArtifactDigest"] == digest
    }) {
        return Ok(target.receipt.clone());
    }
    let slot = reviews
        .slots
        .clone()
        .try_acquire_owned()
        .context("All build review slots are occupied.")?;
    let host = format!("{}.{}", Uuid::new_v4().simple(), suffix);
    let mut url = Url::parse(&state.public_origin)?;
    url.set_host(Some(&host))?;
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    let expires = valid_until.min(now_ms() + LIFETIME_MS);
    let root = Directory::create()?;
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(root.0.join("cache"))?;
    let input = payload(input, published.as_ref());
    let path = root.0.join("input.json");
    tokio::fs::write(&path, serde_json::to_vec(&input)?).await?;
    let mut control_origin = url.clone();
    control_origin.set_host(Some(&format!("kernel.{suffix}")))?;
    let mut child = command(&root.0)?
        .env(
            "KONAE_PUBLIC_ORIGIN",
            control_origin.origin().ascii_serialization(),
        )
        .env(
            "KONAE_ACCOUNT_VERIFICATION",
            match state.accounts.verification {
                kernel::auth::Verification::Local => "local",
                kernel::auth::Verification::Required => "required",
            },
        )
        .env("KONAE_HOST_SUFFIX", &suffix)
        .arg(&host)
        .arg(expires.to_string())
        .spawn()?;
    let mut stdout = BufReader::new(
        child
            .stdout
            .take()
            .context("Missing build review stdout.")?,
    );
    let mut ready = String::new();
    tokio::time::timeout(
        Duration::from_millis(expires.saturating_sub(now_ms())).min(Duration::from_secs(90)),
        stdout.read_line(&mut ready),
    )
    .await
    .context("Build review preparation timed out.")??;
    let status: Value =
        serde_json::from_str(&ready).context("The review Kernel stopped during preparation.")?;
    if let Some(error) = status["error"].as_str() {
        if let Some((code, _)) = status["code"]
            .as_str()
            .and_then(|code| kernel::refusal::table().get_key_value(code))
        {
            return Err(kernel::refusal::refuse(code, error).into());
        }
        anyhow::bail!("{error}");
    }
    ensure!(
        status["ready"] == true && expires > now_ms(),
        "Build review expired during preparation."
    );
    if let Some(password) = status["password"].as_str() {
        url.set_fragment(Some(&format!("reviewPassword={password}")));
    }
    let receipt = json!({"url":url.as_str(),"buildRef":reference,"candidateDigest":candidate,
        "reviewedArtifactDigest":digest,"expiresAt":expires});
    let client = reqwest::Client::builder()
        .no_proxy()
        .unix_socket(root.0.join("http.sock"))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    reviews.by_host.lock().unwrap().insert(
        host.clone(),
        Target {
            owner: owner.id.clone(),
            project: project.into(),
            client,
            receipt: receipt.clone(),
            published_access,
            expires,
        },
    );
    let registry = reviews.by_host.clone();
    let pipe = child.stdin.take().context("Missing build review stdin.")?;
    tokio::spawn(async move {
        tokio::select! {
            _ = child.wait() => {},
            _ = tokio::time::sleep(Duration::from_millis(expires.saturating_sub(now_ms()))) => { let _ = child.kill().await; }
        }
        drop(pipe);
        registry.lock().unwrap().remove(&host);
        drop(root);
        drop(slot);
    });
    Ok(receipt)
}

pub(crate) async fn serve() -> Result<()> {
    let root = std::env::current_dir()?;
    ensure!(
        root.parent() == Some(std::fs::canonicalize("/tmp")?.as_path())
            && root
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_prefix("konae-review-"))
                .is_some_and(|id| Uuid::parse_str(id).is_ok()),
        "A private build review directory is required."
    );
    let root = Directory(root);
    let host = std::env::args()
        .nth(2)
        .context("Missing review hostname.")?;
    let expires: u64 = std::env::args()
        .nth(3)
        .context("Missing review expiry.")?
        .parse()?;
    let mut shutdown = Box::pin(async move {
        let mut byte = [0; 1];
        let mut stdin = tokio::io::stdin();
        tokio::select! {
            _ = stdin.read(&mut byte) => {},
            _ = tokio::time::sleep(Duration::from_millis(expires.saturating_sub(now_ms()).min(LIFETIME_MS))) => {}
        }
    });
    let installed = tokio::select! {
        result = install(&root.0, &host) => result,
        _ = &mut shutdown => return Ok(())
    };
    let (state, password) = match installed {
        Ok(ready) => ready,
        Err(error) => {
            let code = kernel::refusal::of(&error).map(|r| r.code);
            println!("{}", json!({"error":error.to_string(),"code":code}));
            return Ok(());
        }
    };
    let listener = tokio::net::UnixListener::bind(root.0.join("http.sock"))?;
    println!("{}", json!({"ready":true,"password":password}));
    let service =
        axum::ServiceExt::<Request>::into_make_service(kernel::stack(state, axum::Router::new()));
    // The parent owns the deadline. Drain active HTTP and Usage writes when the parent goes away.
    axum::serve(listener, service)
        .with_graceful_shutdown(shutdown)
        .await?;
    kernel::usage::flush_status();
    Ok(())
}

async fn install(root: &Path, host: &str) -> Result<(kernel::AppState, Option<String>)> {
    let path = root.join("input.json");
    let bytes = tokio::fs::read(&path).await?;
    tokio::fs::remove_file(path).await?;
    let input = kernel::functions::parse_deploy_input(serde_json::from_slice(&bytes)?)?;
    let startup = kernel::Startup::from_env()?;
    ensure!(
        startup.data_root.canonicalize()? == root && startup.execution_mode.is_test(),
        "Build review requires its own test Kernel directory."
    );
    let (state, _) = kernel::state_from_env(
        &startup,
        kernel::installation::Installation::kernel(),
        &Uuid::new_v4().to_string(),
        Vec::new(),
        None,
    )
    .await?;
    let password = install_candidate(&state, input, host).await?;
    Ok((state, password))
}

fn seed_review_secrets(state: &kernel::AppState, input: &DeployInput) -> Result<()> {
    ensure!(
        state.execution_mode.is_test(),
        "Build review credentials require a test Kernel."
    );
    let Some(program) = input
        .project
        .files
        .get("actions.json")
        .and_then(|source| kernel::action_shape::read(source).ok())
    else {
        return Ok(());
    };
    let mut secrets = BTreeMap::new();
    for (name, action) in &program.actions {
        if let Ok(Some(kernel::http::HttpBinding {
            signature: Some(signature),
            ..
        })) = kernel::http::binding(name, action)
        {
            let svix = signature.scheme == kernel::provider::Scheme::Svix;
            secrets
                .entry(signature.secret)
                .or_insert(("route", false))
                .1 |= svix;
        }
    }
    for (_, name) in kernel::calls::secrets(&program) {
        secrets.entry(name).or_insert(("call", false));
    }
    if secrets.is_empty() {
        return Ok(());
    }
    let project = &input.project.id;
    let store = kernel::http::secrets_store(&state.data_root, project)?;
    for (name, (usage, svix)) in secrets {
        let nonce = Uuid::new_v4();
        let value = if svix {
            format!("whsec_{}", STANDARD.encode(nonce.as_bytes()))
        } else {
            format!("review-{}", nonce.simple())
        };
        kernel::http::secrets_call(
            &store,
            project,
            None,
            "secret_set",
            &json!({"name":name,"value":value,"use":usage}),
        )?;
    }
    Ok(())
}

async fn install_candidate(
    state: &kernel::AppState,
    input: DeployInput,
    host: &str,
) -> Result<Option<String>> {
    seed_review_secrets(state, &input)?;
    let id = input.project.id.clone();
    let result = kernel::deploy_input(state, input).await;
    if let Some(refusal) = result.extensions().get::<kernel::refusal::Refusal>() {
        return Err(refusal.clone().into());
    }
    if !result.status().is_success() {
        let error: Value =
            serde_json::from_slice(&axum::body::to_bytes(result.into_body(), 65536).await?)?;
        anyhow::bail!(
            "{}",
            error["error"]
                .as_str()
                .unwrap_or("Build review deployment failed.")
        );
    }
    kernel::hostname::set(state, &id, host).await?;
    let app = kernel::deployment_by_id(state, &id)
        .await
        .context("Missing review deployment.")?;
    let password = if kernel::modules::is_on(&app.modules, "auth") {
        let password = Uuid::new_v4().to_string();
        let store = kernel::accounts::app_store(state, &app)?;
        let challenge = store
            .request_signup(TEST_EMAIL)?
            .context("Could not create a synthetic account.")?;
        let session = store.complete_challenge(
            kernel::auth::Purpose::Verification,
            &challenge.token,
            kernel::auth::NewPassword::prepare(&password)?,
            |email| email == TEST_EMAIL,
        )?;
        store.logout(Some(&session.token))?;
        Some(password)
    } else {
        None
    };
    Ok(password)
}

pub(crate) fn route(state: Konae, next: Stack) -> Stack {
    let Some(suffix) = state.reserved_host_namespace.clone() else {
        return next;
    };
    Stack::new(tower::service_fn(move |request: Request| {
        let host = request
            .headers()
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .and_then(|host| host.parse::<axum::http::uri::Authority>().ok())
            .map(|authority| authority.host().trim_end_matches('.').to_ascii_lowercase());
        let review = host.filter(|host| kernel::domain::in_namespace(&suffix, host));
        let Some(host) = review else {
            return next.clone().oneshot(request).boxed();
        };
        let registry = state.reviews.by_host.clone();
        let published = state.deployments.clone();
        async move {
            let target = registry
                .lock()
                .unwrap()
                .get(&host)
                .cloned()
                .filter(|target| target.expires > now_ms());
            let target = if let Some(target) = target {
                let apps = published.read().await;
                let app = apps.values().find(|app| app.project_id == target.project);
                (access_digest(app) == target.published_access).then_some(target)
            } else {
                None
            };
            let mut response = match target {
                Some(target) => proxy(target, request)
                    .await
                    .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response()),
                None => StatusCode::GONE.into_response(),
            };
            let headers = response.headers_mut();
            headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            headers.insert("x-robots-tag", HeaderValue::from_static("noindex"));
            headers.append(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("connect-src 'self'; form-action 'self'"),
            );
            Ok(response)
        }
        .boxed()
    }))
}

async fn proxy(target: Target, request: Request) -> Result<Response> {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("/", |path| path.as_str());
    let mut headers = parts.headers;
    for name in [
        "connection",
        "transfer-encoding",
        "upgrade",
        "proxy-authorization",
        "proxy-connection",
        "te",
        "trailer",
        "forwarded",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-forwarded-for",
    ] {
        headers.remove(name);
    }
    if headers.contains_key("service-worker") {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    let reply = target
        .client
        .request(parts.method, format!("http://review.invalid{path}"))
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await?;
    let mut response: axum::http::Response<reqwest::Body> = reply.into();
    for name in ["connection", "transfer-encoding", "upgrade"] {
        response.headers_mut().remove(name);
    }
    Ok(response.map(Body::new))
}

#[cfg(test)]
#[path = "build_review/tests.rs"]
mod tests;
