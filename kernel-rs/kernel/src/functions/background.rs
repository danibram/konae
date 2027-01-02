use super::http::{Trigger, invoke};
use crate::{AppState, Deployment, Operation};
use anyhow::{Context, Result, ensure};
use axum::{body::Body, extract::Request, http::StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Queue {
    pub app: String,
    pub user: String,
    pub function: String,
    ready: String,
    pending: String,
    timeout_ms: u64,
}

#[derive(Default)]
pub(super) struct Processing {
    queues: BTreeMap<String, Vec<Queue>>,
    max: Option<Duration>,
}

impl Processing {
    pub(super) fn load(default: Duration) -> Result<Self> {
        let max = match crate::optional_env("KONAE_PROCESSING_TIMEOUT_MS")? {
            None => default,
            Some(s) => {
                let ms: u64 = s.parse().context("Invalid KONAE_PROCESSING_TIMEOUT_MS")?;
                ensure!((1..=300_000).contains(&ms), "KONAE_PROCESSING_TIMEOUT_MS must be between 1 and 300000");
                Duration::from_millis(ms)
            }
        };
        let Some(path) = crate::optional_env("KONAE_BACKGROUND_FILE")? else {
            return Ok(Self { max: Some(max), ..Self::default() });
        };
        let path = std::path::Path::new(&path);
        ensure!(
            path.is_absolute() && path.is_file() && path.metadata()?.len() <= 65536,
            "Expected an absolute background configuration path of at most 64 KiB"
        );
        Self::parse(&std::fs::read(path)?, max)
    }

    fn parse(bytes: &[u8], max: Duration) -> Result<Self> {
        let items: Vec<Queue> = serde_json::from_slice(bytes)?;
        ensure!(items.len() <= 64, "At most 64 background grants are allowed");
        let mut queues: BTreeMap<String, Vec<Queue>> = BTreeMap::new();
        for grant in items {
            ensure!(
                crate::valid_component_id(&grant.app)
                    && crate::valid_component_id(&grant.user)
                    && super::identifier(&grant.function)
                    && grant.ready != grant.pending
                    && [&grant.ready, &grant.pending].iter().all(|name| name.len() <= 128
                        && name.split('.').count() == 2
                        && name.split('.').all(crate::valid_component_id))
                    && grant.timeout_ms > 0
                    && Duration::from_millis(grant.timeout_ms) <= max,
                "Invalid background grant or timeout outside the installation budget"
            );
            let entries = queues.entry(grant.app.clone()).or_default();
            ensure!(
                entries.iter().all(|other| other.user != grant.user && other.timeout_ms == grant.timeout_ms),
                "Use one background grant per account and one timeout per app"
            );
            entries.push(grant);
        }
        Ok(Self { queues, max: Some(max) })
    }

    pub(super) fn deadline(&self, app: &str, fallback: Duration) -> Duration {
        self.queues
            .get(app)
            .and_then(|q| q.first())
            .map(|q| Duration::from_millis(q.timeout_ms))
            .unwrap_or(self.max.unwrap_or(fallback))
    }
}

fn selector<'a>(program: &'a crate::ActionProgram, name: &str) -> Result<&'a crate::ActionDefinition> {
    let action = program.actions.get(name).context("Missing background query")?;
    ensure!(
        action.kind == "query"
            && action.access == "authenticated"
            && action.page.is_none()
            && action.inputs().next().is_none()
            && action.bindings.iter().any(|b| b.source == "actor" && b.field.as_deref() == Some("id"))
            && super::check_function_action("", name, action, program).is_ok(),
        "Expected an authenticated background query with an actor ID and no input"
    );
    Ok(action)
}

fn row(state: &AppState, app: &Deployment, user: &str, name: &str) -> Result<Option<Value>> {
    let program = crate::actions::checked_program(&state.data_root, app)?;
    let action = selector(&program, name)?;
    let params = crate::resolve_bindings(action, &json!({}), Some(user)).map_err(anyhow::Error::msg)?;
    let db = crate::app_recovery::open_read_only(&crate::layout::database(&state.data_root, &app.id))?;
    let until = Instant::now() + Duration::from_secs(1);
    db.busy_timeout(Duration::from_millis(100))?;
    db.progress_handler(100, Some(move || Instant::now() >= until))?;
    let mut rows = crate::run_query_on_connection(&db, action, params)?;
    db.verify_read()?;
    ensure!(rows.len() <= 1, "Background query returned more than one row");
    Ok(rows.pop())
}

// Publication calls this under the publication and database switch locks.
pub(crate) async fn check_release(state: &AppState, live: &Deployment, next: &Deployment) -> Result<()> {
    if !state.functions.processing.queues.contains_key(&live.id) && !crate::modules::is_on(&live.modules, "file-intake")
    {
        return Ok(());
    }
    let (state, live, next) = (state.clone(), live.clone(), next.clone());
    tokio::task::spawn_blocking(move || check_locked(&state, &live, &next)).await?
}

fn check_locked(state: &AppState, live: &Deployment, next: &Deployment) -> Result<()> {
    crate::file_intake::retained::check_release(state, live, next)?;
    let Some(queues) = state.functions.processing.queues.get(&live.id) else { return Ok(()) };
    let program = crate::action_shape::read(&next.actions)?;
    let previous = crate::actions::checked_program(&state.data_root, live)?;
    for queue in queues {
        let upgrading = !previous.actions.contains_key(&queue.pending) && !previous.actions.contains_key(&queue.ready);
        ensure!(
            upgrading || row(state, live, &queue.user, &queue.pending)?.is_none(),
            "Drain or pause pending background work before publishing a new release."
        );
        selector(&program, &queue.ready)?;
        selector(&program, &queue.pending)?;
        queue.function(next)?;
    }
    Ok(())
}

impl Queue {
    fn function<'a>(&self, app: &'a Deployment) -> Result<&'a super::Function> {
        app.server
            .as_ref()
            .and_then(|s| s.manifest.functions.get(&self.function))
            .filter(|f| f.access == "authenticated" && f.methods.iter().any(|m| m == "POST"))
            .context("Background Function must accept authenticated POST requests")
    }

    pub(super) fn permitted(&self, state: &AppState, app: &Deployment) -> bool {
        app.id == self.app
            && ["auth", "actions", "functions"].iter().all(|m| crate::modules::is_on(&app.modules, m))
            && crate::accounts::app_store(state, app).and_then(|store| store.is_active(&self.user)).unwrap_or(false)
    }

    async fn phase(
        &self,
        state: &std::sync::Arc<AppState>,
        app: &Deployment,
        operation: &Operation,
        phase: &str,
        key: &str,
        input: &[u8],
    ) -> Result<StatusCode> {
        let mount = &self.function(app)?.mount;
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("{mount}?op=background&phase={phase}&key={key}"))
            .header("content-type", "application/json")
            .header("content-length", input.len())
            .header("idempotency-key", format!("background:{key}:{phase}"))
            .body(Body::from(input.to_vec()))?;
        request.extensions_mut().insert(operation.clone());
        let response = invoke(state, app, self.function.clone(), request, Trigger::Background(self))
            .await
            .map_err(|_| anyhow::anyhow!("Background route unavailable"))?;
        Ok(response.status())
    }

    async fn step(&self, state: &std::sync::Arc<AppState>) -> Result<bool> {
        let _handle = state.open_app(&self.app).await?;
        let operation = Operation(std::sync::Arc::new(state.copies.operations.clone().read_owned().await));
        if crate::maintenance::pause(&state.data_root, &self.app).is_some() {
            return Ok(false);
        }
        state.app_recovery.ensure_available(&self.app)?;
        let Some(app) = crate::deployment_by_id(state, &self.app).await else { return Ok(false) };
        if !self.permitted(state, &app) {
            return Ok(false);
        }
        self.function(&app)?;
        let query = self.clone();
        let db_state = state.clone();
        let observed = app.clone();
        let Some(item) = tokio::task::spawn_blocking(move || {
            let program = crate::actions::checked_program(&db_state.data_root, &observed)?;
            selector(&program, &query.pending)?;
            row(&db_state, &observed, &query.user, &query.ready)
        })
        .await??
        else {
            return Ok(false);
        };
        let input = serde_json::to_vec(&item)?;
        ensure!(input.len() <= 2 * 1024 * 1024, "Background input exceeds 2 MiB");
        let key = Uuid::new_v4().to_string();
        match self.phase(state, &app, &operation, "claim", &key, &input).await? {
            StatusCode::NO_CONTENT => return Ok(true),
            StatusCode::OK => {}
            status => anyhow::bail!("Background claim returned {status}"),
        }
        let status = self.phase(state, &app, &operation, "run", &key, &input).await?;
        if !status.is_success() {
            self.phase(state, &app, &operation, "fail", &key, &input).await?;
            anyhow::bail!("Background run returned {status}");
        }
        Ok(true)
    }
}

pub(crate) fn spawn(state: &AppState) {
    if state.execution_mode.is_test() {
        return;
    }
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
    for grants in state.functions.processing.queues.values() {
        let queues = grants.clone();
        let slots = slots.clone();
        let state = std::sync::Arc::new(state.clone());
        tokio::spawn(async move {
            loop {
                let mut busy = false;
                for grant in &queues {
                    let Ok(_permit) = slots.acquire().await else { return };
                    match grant.step(&state).await {
                        Ok(worked) => busy |= worked,
                        Err(error) => eprintln!("Background worker for {}: {error}", grant.app),
                    }
                }
                tokio::time::sleep(Duration::from_millis(if busy { 100 } else { 3000 })).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> Value {
        json!({"app":"app_123","user":"ana","function":"archive","ready":"jobs.ready","pending":"jobs.outstanding","timeoutMs":20000})
    }

    fn parse(value: Value) -> Result<Processing> {
        Processing::parse(&serde_json::to_vec(&value)?, Duration::from_secs(30))
    }

    #[test]
    fn processing_budget_is_bounded_and_scoped() {
        let config = parse(json!([grant()])).unwrap();
        let http = Duration::from_secs(1);
        assert_eq!(config.deadline("app_123", http), Duration::from_secs(20));
        assert_eq!(config.deadline("other", http), Duration::from_secs(30));
        assert_eq!(Processing::default().deadline("other", http), http);
        for (field, invalid) in [
            ("timeoutMs", json!(30001)),
            ("timeoutMs", json!(0)),
            ("app", json!("")),
            ("user", json!("*")),
            ("ready", json!("jobs.outstanding")),
            ("unknown", json!(true)),
        ] {
            let mut item = grant();
            item[field] = invalid;
            assert!(parse(json!([item])).is_err());
        }
        let mut bea = grant();
        bea["user"] = json!("bea");
        assert!(parse(json!([grant(), grant()])).is_err());
        assert!(parse(json!([grant(), bea])).is_ok());
        bea["timeoutMs"] = json!(1000);
        assert!(parse(json!([grant(), bea])).is_err());
    }

    #[test]
    fn only_a_scoped_query_can_select_background_work() {
        let mut raw = json!({"version":1,"actions":{"jobs.ready":{
            "access":"authenticated","kind":"query","statement":"SELECT ?1 AS owner LIMIT 1",
            "bindings":[{"source":"actor","field":"id"}]
        }}});
        let program = crate::action_shape::read(&raw.to_string()).unwrap();
        assert!(selector(&program, "jobs.ready").is_ok());
        assert!(selector(&program, "jobs.absent").is_err());
        raw["actions"]["jobs.ready"]["bindings"] = json!([{"source":"input","key":"owner","type":"string"}]);
        let program = crate::action_shape::read(&raw.to_string()).unwrap();
        assert!(selector(&program, "jobs.ready").is_err());
    }
}
