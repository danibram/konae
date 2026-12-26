use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum WorkResource {
    Calls,
    Notices,
    FileIntake,
    Documents,
}

#[derive(Default)]
struct ReadyQueue {
    apps: VecDeque<String>,
    queued: HashSet<String>,
    active: HashMap<String, usize>,
    active_total: usize,
}

pub struct Dispatcher {
    queues: HashMap<WorkResource, Arc<WorkQueue>>,
}

struct WorkQueue {
    limits: WorkLimits,
    ready: Mutex<ReadyQueue>,
    changed: tokio::sync::Notify,
}

#[derive(Clone, Copy)]
pub(crate) struct WorkLimits {
    total: NonZeroUsize,
    per_app: NonZeroUsize,
}

impl WorkLimits {
    pub(crate) const SERIAL: Self = Self::new(NonZeroUsize::MIN, NonZeroUsize::MIN);

    pub(crate) const fn new(total: NonZeroUsize, per_app: NonZeroUsize) -> Self {
        Self { total, per_app }
    }
}

#[must_use]
pub(crate) struct WorkTurn {
    work: Arc<WorkQueue>,
    app: String,
}

impl WorkTurn {
    pub(crate) fn app(&self) -> &str {
        &self.app
    }
}

impl Drop for WorkTurn {
    fn drop(&mut self) {
        let mut queue = self.work.ready.lock().unwrap_or_else(|error| error.into_inner());
        let active = queue.active.get_mut(&self.app).expect("the turn owns an active slot");
        *active -= 1;
        if *active == 0 {
            queue.active.remove(&self.app);
        }
        queue.active_total -= 1;
        drop(queue);
        self.work.changed.notify_waiters();
    }
}

impl Default for Dispatcher {
    fn default() -> Self {
        let queues = crate::modules::work_resources()
            .map(|(resource, limits)| {
                (resource, Arc::new(WorkQueue {
                    limits,
                    ready: Mutex::default(),
                    changed: tokio::sync::Notify::new(),
                })) }).collect();
        Self { queues }
    }
}

impl Dispatcher {
    pub(crate) fn wake(&self, resource: WorkResource, app: impl Into<String>) {
        let work = &self.queues[&resource];
        let app = app.into();
        let mut queue = work.ready.lock().unwrap_or_else(|error| error.into_inner());
        if !queue.queued.insert(app.clone()) {
            return;
        }
        queue.apps.push_back(app);
        drop(queue);
        work.changed.notify_waiters();
    }

    pub(crate) async fn next_turn(&self, resource: WorkResource) -> WorkTurn {
        let work = &self.queues[&resource];
        let limits = work.limits;
        loop {
            let notified = work.changed.notified();
            {
                let mut queue = work.ready.lock().unwrap_or_else(|error| error.into_inner());
                let eligible = (queue.active_total < limits.total.get())
                    .then(|| {
                        queue.apps.iter().position(|app| {
                            queue.active.get(app).copied().unwrap_or_default() < limits.per_app.get()
                        }) }).flatten();
                if let Some(app) = eligible.and_then(|index| queue.apps.remove(index)) {
                    queue.queued.remove(&app);
                    *queue.active.entry(app.clone()).or_default() += 1;
                    queue.active_total += 1;
                    return WorkTurn { work: work.clone(), app };
                }
            }
            notified.await;
        }
    }

    pub(crate) async fn next_due_turn(&self, resource: WorkResource, timers: &mut AppTimers) -> WorkTurn {
        loop {
            let Some(deadline) = timers.next_deadline() else {
                return self.next_turn(resource).await;
            };
            tokio::select! {
                turn = self.next_turn(resource) => return turn,
                _ = tokio::time::sleep_until(deadline.into()) => {
                    for app in timers.take_due(Instant::now()) {
                        self.wake(resource, app);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn next(&self, resource: WorkResource) -> String {
        self.next_turn(resource).await.app.clone()
    }
}

pub(crate) enum TimerOnWake {
    Cancel,
    Keep,
}

pub(crate) enum NextTurn {
    Disabled,
    Idle,
    Rescan,
    Retry,
    RetryAt(Instant),
    CheckAt(Instant),
}

pub(crate) async fn serve_serial_work(
    state: &crate::AppState,
    resource: WorkResource,
    timer_on_wake: TimerOnWake,
    mut timers: AppTimers,
    process: impl AsyncFn(&crate::AppState, &str) -> NextTurn,
) {
    loop {
        let turn = state.dispatcher.next_due_turn(resource, &mut timers).await;
        let app = turn.app();
        if matches!(timer_on_wake, TimerOnWake::Cancel) {
            timers.cancel(app);
        }
        let next = process(state, app).await;
        if matches!(next, NextTurn::Idle | NextTurn::Rescan | NextTurn::CheckAt(_)) {
            timers.reset_retries(app);
        }
        match next {
            NextTurn::Disabled => timers.remove(app),
            NextTurn::Idle => {}
            NextTurn::Rescan => state.dispatcher.wake(resource, app),
            NextTurn::Retry => timers.schedule_retry(app.to_owned(), Instant::now()),
            NextTurn::RetryAt(deadline) | NextTurn::CheckAt(deadline) => timers.schedule(app.to_owned(), deadline),
        }
    }
}

#[derive(Default)]
pub struct AppTimers {
    deadlines: BTreeSet<(Instant, String)>,
    by_app: HashMap<String, Instant>,
    retries: std::collections::HashMap<String, u32>,
}

impl AppTimers {
    pub fn schedule(&mut self, app: String, deadline: Instant) {
        use std::collections::hash_map::Entry;
        match self.by_app.entry(app) {
            Entry::Occupied(mut entry) => {
                if *entry.get() <= deadline {
                    return;
                }
                let previous = entry.insert(deadline);
                self.deadlines.remove(&(previous, entry.key().clone()));
                self.deadlines.insert((deadline, entry.key().clone()));
            }
            Entry::Vacant(entry) => {
                self.deadlines.insert((deadline, entry.key().clone()));
                entry.insert(deadline);
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.first().map(|(at, _)| *at)
    }

    pub fn cancel(&mut self, app: &str) {
        if let Some((id, at)) = self.by_app.remove_entry(app) {
            self.deadlines.remove(&(at, id));
        }
    }

    pub fn schedule_retry(&mut self, app: String, now: Instant) {
        let attempt = self.retries.entry(app.clone()).or_default();
        let seconds = 5u64.saturating_mul(1u64 << (*attempt).min(6)).min(300);
        *attempt = attempt.saturating_add(1);
        self.schedule(app, now + std::time::Duration::from_secs(seconds));
    }

    pub fn reset_retries(&mut self, app: &str) {
        self.retries.remove(app);
    }

    pub fn remove(&mut self, app: &str) {
        self.cancel(app);
        self.reset_retries(app);
    }

    fn take_due(&mut self, now: Instant) -> Vec<String> {
        if self.deadlines.last().is_some_and(|(at, _)| *at <= now) {
            self.by_app.clear();
            let mut due = std::mem::take(&mut self.deadlines)
                .into_iter()
                .map(|(_, app)| app)
                .collect::<Vec<_>>();
            due.sort_unstable();
            return due;
        }
        let mut due = Vec::new();
        while self.next_deadline().is_some_and(|at| at <= now) {
            let (_, app) = self.deadlines.pop_first().unwrap();
            self.by_app.remove(&app);
            due.push(app);
        }
        // Dispatch in app order even when several different deadlines have passed.
        due.sort_unstable();
        due
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Context {
    pub app: String,
    pub release: String,
    pub actor: Actor,
    operations: BTreeSet<String>,
}

pub(crate) trait TransactionEffect {
    fn prepare(&self, transaction: &EffectTransaction<'_>) -> rusqlite::Result<()>;
}

pub(crate) struct EffectTransaction<'a>(&'a rusqlite::Connection);

impl std::ops::Deref for EffectTransaction<'_> {
    type Target = rusqlite::Connection;

    fn deref(&self) -> &Self::Target {
        self.0
    }
}

pub(crate) fn prepare_effect(
    connection: &rusqlite::Connection,
    effect: &impl TransactionEffect,
) -> rusqlite::Result<()> {
    if connection.is_autocommit() {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE),
            Some("A transaction effect requires an open SQLite transaction.".into()),
        ));
    }
    effect.prepare(&EffectTransaction(connection))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    Anonymous,
    ApiKey(String),
    SignedRequest,
    Human(String),
    Job { id: String, authority: JobAuthority },
}

impl Actor {
    pub fn binding_id(&self) -> Option<&str> {
        match self {
            Self::Human(id) | Self::ApiKey(id) => Some(id),
            Self::Anonymous | Self::SignedRequest | Self::Job { .. } => None,
        }
    }

    pub fn account_id(&self) -> Option<&str> {
        match self {
            Self::Human(id) => Some(id),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobAuthority {
    ScheduledAction,
    ScheduledFunction,
    CallContinuation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthorizationError {
    OperationNotAllowed,
    AuthenticationRequired,
    ActorNotAllowed,
    InvalidAccess,
}

#[derive(Debug, PartialEq, Eq)]
pub struct AuthorizedAction<'a> {
    actor: &'a Actor,
}

pub(crate) struct PermittedOperation<'a> {
    name: &'a str,
    actor: &'a Actor,
}

impl AuthorizedAction<'_> {
    pub fn binding_id(&self) -> Option<&str> {
        self.actor.binding_id()
    }

    pub fn account_id(&self) -> Option<&str> {
        self.actor.account_id()
    }
}

impl std::fmt::Display for AuthorizationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OperationNotAllowed => "operation-not-allowed",
            Self::AuthenticationRequired => "authentication-required",
            Self::ActorNotAllowed => "actor-not-allowed",
            Self::InvalidAccess => "invalid-access",
        })
    }
}

impl std::error::Error for AuthorizationError {}

impl Context {
    pub fn new(
        app: impl Into<String>,
        release: impl Into<String>,
        actor: Actor,
        operations: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            app: app.into(),
            release: release.into(),
            actor,
            operations: operations.into_iter().collect(),
        }
    }

    pub(crate) fn operation(&self, name: &str) -> Option<PermittedOperation<'_>> {
        Some(PermittedOperation {
            name: self.operations.get(name)?,
            actor: &self.actor,
        })
    }

    pub fn authorize_action(&self, name: &str, access: &str) -> Result<AuthorizedAction<'_>, AuthorizationError> {
        self.operation(name)
            .ok_or(AuthorizationError::OperationNotAllowed)?
            .authorize_action(access)
    }
}

impl<'a> PermittedOperation<'a> {
    pub(crate) fn name(&self) -> &'a str {
        self.name
    }

    pub(crate) fn authorize_action(self, access: &str) -> Result<AuthorizedAction<'a>, AuthorizationError> {
        let Self { actor, .. } = self;
        match (actor, access) {
            (_, "anonymous") => Ok(()),
            (Actor::Job { .. }, "scheduled") => Ok(()),
            (
                Actor::Job {
                    authority: JobAuthority::ScheduledAction,
                    ..
                },
                "authenticated",
            ) => Ok(()),
            (Actor::Human(_), "authenticated") => Ok(()),
            (Actor::Anonymous, "authenticated") | (Actor::Anonymous, "scheduled") => {
                Err(AuthorizationError::AuthenticationRequired)
            }
            (Actor::Human(_), "scheduled") | (Actor::Job { .. }, "authenticated")
            | (Actor::ApiKey(_) | Actor::SignedRequest, "authenticated" | "scheduled") => {
                Err(AuthorizationError::ActorNotAllowed) } _ => Err(AuthorizationError::InvalidAccess), }?;
        Ok(AuthorizedAction { actor })
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionMode {
    #[default]
    Live,
    Test,
}

impl ExecutionMode {
    pub fn is_test(self) -> bool {
        self == Self::Test
    }

    pub fn parse(value: Option<&str>, bind: &str) -> anyhow::Result<Self> {
        let mode = match value.unwrap_or("live") {
            "live" => Self::Live,
            "test" => Self::Test,
            other => anyhow::bail!("KONAE_EXECUTION_MODE={other} is not valid. Use live or test."),
        };
        if mode.is_test() && !super::is_local_host(bind) {
            anyhow::bail!(
                "KONAE_EXECUTION_MODE=test requires a loopback KONAE_BIND. Set KONAE_BIND to 127.0.0.1 or ::1.");
        }
        Ok(mode)
    }
}

pub const TEST_CAPABILITY_VERSION: u8 = 1;

pub fn capabilities() -> serde_json::Value {
    serde_json::json!({"executionTest": TEST_CAPABILITY_VERSION, "schemaTransforms": 1})
}
#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn context_pins_app_release_actor_and_operation_allowlist() {
        let human = Context::new("app-a", "release-7", Actor::Human("user-1".into()), ["orders.read".into()]);
        assert_eq!(human.app, "app-a");
        assert_eq!(human.release, "release-7");
        assert!(human.authorize_action("orders.read", "authenticated").is_ok());
        assert_eq!(human.authorize_action("orders.write", "authenticated"), Err(AuthorizationError::OperationNotAllowed));
        assert_eq!(Context::new("app-b", "release-7", Actor::Human("user-1".into()), ["orders.read".into()]).app, "app-b");
        assert_eq!(human.authorize_action("orders.read", "scheduled"), Err(AuthorizationError::ActorNotAllowed));
    }

    #[test]
    fn anonymous_and_job_authority_remain_distinct() {
        let anonymous = Context::new("app", "r1", Actor::Anonymous, ["public.read".into()]);
        assert!(anonymous.authorize_action("public.read", "anonymous").is_ok());
        assert_eq!(anonymous.authorize_action("public.read", "authenticated"), Err(AuthorizationError::AuthenticationRequired));
        let job = Context::new(
            "app",
            "r1",
            Actor::Job { id: "cron:daily".into(), authority: JobAuthority::ScheduledFunction, },
            ["daily.run".into()],
        );
        assert!(job.authorize_action("daily.run", "scheduled").is_ok());
        assert_eq!(job.authorize_action("daily.run", "authenticated"), Err(AuthorizationError::ActorNotAllowed));
        let forged_name = Context::new(
            "app",
            "r1",
            Actor::Job { id: "schedule:daily.run".into(), authority: JobAuthority::CallContinuation, },
            ["daily.run".into()],
        );
        assert_eq!(forged_name.authorize_action("daily.run", "authenticated"), Err(AuthorizationError::ActorNotAllowed));
        let scheduled_action = Context::new(
            "app",
            "r1",
            Actor::Job { id: "daily.run".into(), authority: JobAuthority::ScheduledAction, },
            ["daily.run".into()],
        );
        assert!(scheduled_action.authorize_action("daily.run", "authenticated").is_ok());
    }

    #[test]
    fn http_proofs_do_not_supply_an_authenticated_account() {
        let operation = "route.receive";
        for (actor, expected_binding) in [
            (Actor::ApiKey("key-1".into()), Some("key-1")),
            (Actor::SignedRequest, None),
        ] {
            let context = Context::new("app", "r1", actor, [operation.into()]);
            let action = context.authorize_action(operation, "anonymous").unwrap();
            assert_eq!(action.binding_id(), expected_binding);
            assert_eq!(action.account_id(), None);
            assert_eq!(context.authorize_action(operation, "authenticated"), Err(AuthorizationError::ActorNotAllowed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dispatcher_gives_a_ready_app_a_turn_while_another_app_is_saturated() {
        let dispatcher = Dispatcher::default();
        let resource = WorkResource::Documents;
        dispatcher.wake(resource, "app-a");
        let a = dispatcher.next_turn(resource).await;
        assert_eq!(a.app(), "app-a");
        for _ in 0..100 {
            dispatcher.wake(resource, "app-a");
        }
        dispatcher.wake(resource, "app-b");
        dispatcher.wake(WorkResource::Notices, "mail-app");

        let b = dispatcher.next_turn(resource).await;
        assert_eq!(b.app(), "app-b");
        assert_eq!(dispatcher.next(WorkResource::Notices).await, "mail-app");

        dispatcher.wake(resource, "app-c");
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        let mut pending = std::pin::pin!(dispatcher.next_turn(resource));
        assert!(std::future::Future::poll(pending.as_mut(), &mut context).is_pending());
        drop(b);
        let c = pending.await;
        assert_eq!(c.app(), "app-c");

        let mut retried = std::pin::pin!(dispatcher.next_turn(resource));
        assert!(std::future::Future::poll(retried.as_mut(), &mut context).is_pending());
        drop(a);
        assert_eq!(retried.await.app(), "app-a");
    }

    #[tokio::test]
    async fn inventory_with_more_than_2048_apps_keeps_every_app_ready() {
        let dispatcher = Dispatcher::default();
        let path = std::env::temp_dir().join(format!("konae-dispatcher-{}.sqlite", uuid::Uuid::new_v4()));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE work (app TEXT PRIMARY KEY, pending INTEGER NOT NULL);").unwrap();
        for index in 0..2048 + 37 {
            db.execute("INSERT INTO work VALUES (?1, 1)", [format!("app-{index}")]).unwrap();
        }
        let scan = || -> Vec<String> {
            db.prepare("SELECT app FROM work WHERE pending=1 ORDER BY app")
.unwrap().query_map([], |row| row.get(0)).unwrap().collect::<rusqlite::Result<_>>().unwrap() };
        for app in scan() {
            dispatcher.wake(WorkResource::Calls, app);
        }

        let mut handled = BTreeSet::new();
        while handled.len() < 2048 + 37 {
            let app = dispatcher.next(WorkResource::Calls).await;
            handled.insert(app.clone());
            db.execute("UPDATE work SET pending=0 WHERE app=?1", [&app]).unwrap();
        }
        assert_eq!(handled.len(), 2048 + 37);
        assert!(handled.contains("app-2084"));
        drop(db);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn timers_keep_app_order_across_reschedules_cancellation_and_drain() {
        let start = Instant::now();
        let later = start + std::time::Duration::from_secs(2);
        let mut timers = AppTimers::default();
        for app in ["c", "a", "b", "d"] {
            timers.schedule(app.into(), later);
        }
        timers.schedule("c".into(), start);
        timers.schedule("c".into(), later);
        timers.schedule("b".into(), start);
        timers.cancel("b");
        timers.cancel("b");
        timers.schedule("z".into(), later + std::time::Duration::from_secs(1));
        assert_eq!(timers.next_deadline(), Some(start));
        assert_eq!(timers.take_due(later), ["a", "c", "d"]);
        assert!(timers.take_due(later).is_empty());
        timers.cancel("z");
        assert_eq!(timers.next_deadline(), None);
        timers.schedule("b".into(), start);
        assert_eq!(timers.take_due(start), ["b"]);
        assert_eq!(timers.next_deadline(), None);
    }

    #[test]
    #[ignore = "measures scheduling and dispatch for local worker deadlines"]
    fn bench_round4_timers() {
        use std::{hint::black_box, time::Duration};

        for (case, count, due) in [
            ("small", 8, 1),
            ("idle_128", 10_000, 0),
            ("single", 10_000, 1),
            ("all", 10_000, 10_000),
            ("mixed", 10_000, 10_000),
        ] {
            let now = Instant::now();
            let apps = (0..count).map(|i| format!("app-{i:05}")).collect::<Vec<_>>();
            let cutoff = if case == "mixed" { now + Duration::from_secs(89) } else { now };
            let mut setup = Vec::new();
            let mut samples = Vec::new();
            for run in 0..36 {
                let mut timers = AppTimers::default();
                let start = Instant::now();
                for (i, app) in apps.iter().enumerate() {
                    let delay = if case == "mixed" {
                        (i % 90) as u64
                    } else if i < due {
                        0
                    } else {
                        (i % 90 + 1) as u64
                    };
                    timers.schedule(app.clone(), now + Duration::from_secs(delay));
                }
                let scheduled = start.elapsed().as_nanos();
                let start = Instant::now();
                if due == 0 {
                    for _ in 1..128 {
                        black_box(black_box(&timers).next_deadline());
                    }
                }
                let deadline = black_box(black_box(&timers).next_deadline());
                let ready = if deadline.is_some_and(|at| at <= cutoff) {
                    timers.take_due(cutoff)
                } else {
                    Vec::new()
                };
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(ready, apps[..due]);
                assert_eq!(deadline, Some(if due == 0 { now + Duration::from_secs(1) } else { now }));
                assert_eq!(timers.next_deadline().is_none(), due == count);
                if run >= 5 {
                    setup.push(scheduled);
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("timers case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
            if case == "single" {
                setup.sort_unstable();
                eprintln!("timers case=schedule n=31 p50={} p95={} ns", setup[15], setup[29]);
            }
        }
    }

    #[test]
    fn app_timers_coalesce_to_one_earliest_deadline_per_app() {
        let now = Instant::now();
        let mut timers = AppTimers::default();
        timers.schedule("app-a".into(), now + std::time::Duration::from_secs(30));
        timers.schedule("app-a".into(), now + std::time::Duration::from_secs(20));
        timers.schedule("app-a".into(), now + std::time::Duration::from_secs(40));
        timers.schedule("app-b".into(), now + std::time::Duration::from_secs(25));
        assert_eq!(timers.next_deadline(), Some(now + std::time::Duration::from_secs(20)));
        assert_eq!(timers.take_due(now + std::time::Duration::from_secs(21)), vec!["app-a"]);
        assert_eq!(timers.next_deadline(), Some(now + std::time::Duration::from_secs(25)));
        timers.schedule_retry("app-a".into(), now);
        assert_eq!(timers.next_deadline(), Some(now + std::time::Duration::from_secs(5)));
        timers.take_due(now + std::time::Duration::from_secs(5));
        timers.schedule_retry("app-a".into(), now);
        assert_eq!(timers.next_deadline(), Some(now + std::time::Duration::from_secs(10)));
        timers.remove("app-a");
        assert_eq!(timers.next_deadline(), Some(now + std::time::Duration::from_secs(25)));
    }

    #[tokio::test]
    async fn a_due_retry_receives_one_turn_through_the_dispatcher() {
        let dispatcher = Dispatcher::default();
        let resource = WorkResource::Calls;
        let mut timers = AppTimers::default();
        let now = Instant::now();
        timers.schedule("app-a".into(), now);
        timers.schedule("app-a".into(), now + std::time::Duration::from_secs(30));
        let retry = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            dispatcher.next_due_turn(resource, &mut timers),
        ).await.unwrap();
        assert_eq!(retry.app(), "app-a");
        assert_eq!(timers.next_deadline(), None);
        drop(retry);
        dispatcher.wake(resource, "app-b");
        assert_eq!(dispatcher.next_due_turn(resource, &mut timers).await.app(), "app-b");
    }

    #[test]
    fn execution_mode_defaults_to_live_and_rejects_unknown_or_reachable_test_mode() {
        assert_eq!(ExecutionMode::parse(None, "0.0.0.0").unwrap(), ExecutionMode::Live);
        assert_eq!(ExecutionMode::parse(Some("live"), "0.0.0.0").unwrap(), ExecutionMode::Live);
        assert_eq!(ExecutionMode::parse(Some("test"), "127.0.0.1").unwrap(), ExecutionMode::Test);
        assert_eq!(ExecutionMode::parse(Some("test"), "::1").unwrap(), ExecutionMode::Test);
        assert!(ExecutionMode::parse(Some("other"), "127.0.0.1").unwrap_err().to_string().contains("Use live or test"));
        assert!(ExecutionMode::parse(Some("test"), "0.0.0.0").unwrap_err().to_string().contains("requires a loopback"));
    }

    #[test]
    fn capabilities_publish_the_supported_test_policy_version() {
        assert_eq!(capabilities(), serde_json::json!({"executionTest": 1, "schemaTransforms": 1}));
    }
}
