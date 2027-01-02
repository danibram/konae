use super::refusal::{Refusal, refuse};
use super::{ActionDefinition, ActionProgram, AppState, usage};
use crate::actions::SqlExecution;
use crate::functions::cron;
use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) mod grammar;
use grammar::ScheduleError;
pub use grammar::{MAX_MINUTES, MIN_MINUTES, Schedule};
const DAY_MS: u64 = 86_400_000;
const TICK: Duration = Duration::from_secs(60);
const TEST_CLOCK: &str = "KONAE_SCHEDULE_MIN_SECONDS";
const MAX_TEST_SECONDS: u64 = 300;

impl Schedule {
    pub fn key(&self) -> String {
        match self {
            Schedule::Every { minutes } => format!("every {minutes}m"),
            Schedule::Daily { minute_of_day } => format!("daily {:02}:{:02}", minute_of_day / 60, minute_of_day % 60),
        }
    }

    fn cadence(&self) -> (u64, u64) {
        match self {
            Schedule::Every { minutes } => (minutes * 60_000, 0),
            Schedule::Daily { minute_of_day } => (DAY_MS, minute_of_day * 60_000),
        }
    }

    fn slot(&self, now: u64) -> i64 {
        let (period, offset) = self.cadence();
        (now as i64 - offset as i64).div_euclid(period as i64)
    }

    fn next_boundary(&self, now: u64) -> u64 {
        let (period, offset) = self.cadence();
        ((self.slot(now) + 1) * period as i64 + offset as i64) as u64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    test_seconds: Option<u64>,
}

impl Clock {
    pub fn from_env(bind: &str) -> anyhow::Result<Self> {
        Self::parse(bind, std::env::var(TEST_CLOCK).ok().as_deref())
    }

    fn parse(bind: &str, value: Option<&str>) -> anyhow::Result<Self> {
        let Some(value) = value.filter(|value| !value.is_empty()) else { return Ok(Self { test_seconds: None }) };
        if !super::is_local_host(bind) {
            anyhow::bail!(
                "KONAE_SCHEDULE_MIN_SECONDS is for tests, and KONAE_BIND={bind} is reachable from other machines. Remove it, or bind the Kernel to 127.0.0.1."
            );
        }
        let seconds = value.parse::<u64>().ok().filter(|seconds| (1..=MAX_TEST_SECONDS).contains(seconds));
        let Some(seconds) = seconds else {
            anyhow::bail!("KONAE_SCHEDULE_MIN_SECONDS must be a whole number of seconds from 1 to 300.");
        };
        Ok(Self { test_seconds: Some(seconds) })
    }

    fn tick(&self) -> Duration {
        match self.test_seconds {
            Some(seconds) => Duration::from_millis((seconds * 250).clamp(250, 60_000)),
            None => TICK,
        }
    }

    fn place(&self, schedule: &Schedule, now: u64) -> (i64, String) {
        match self.test_seconds {
            Some(seconds) => ((now / (seconds * 1000)) as i64, format!("{} (test clock {seconds}s)", schedule.key())),
            None => (schedule.slot(now), schedule.key()),
        }
    }
}

pub fn declaration(name: &str, action: &ActionDefinition) -> Result<Option<Schedule>, Refusal> {
    let Some(value) = action.schedule.as_ref() else { return Ok(None) };
    if action.kind == "query" {
        return Err(refuse(
            "schedule.not-mutation",
            format!("Action {name} is a query, so it cannot declare a schedule. Declare it on a mutation."),
        ));
    }
    if action.kind != "mutation" {
        return Err(refuse(
            "schedule.not-mutation",
            format!("Action {name} is a signal action, so it cannot declare a schedule. Declare it on a mutation."),
        ));
    }
    if action.inputs().next().is_some() {
        return Err(refuse(
            "schedule.input",
            format!(
                "Action {name} declares a schedule, so it cannot take input. A scheduled run has no caller to supply it; bind only actor, kernel and literal values."
            ),
        ));
    }
    let refused = |error: ScheduleError, text| {
        let (code, message) = error.diagnostic(name, text);
        refuse(code, message)
    };
    let invalid = || refused(ScheduleError::Invalid, "");
    let record = value.as_object().filter(|record| record.len() == 1).ok_or_else(invalid)?;
    let (key, text) = record.iter().next().map(|(key, text)| (key.as_str(), text.as_str())).ok_or_else(invalid)?;
    let text = text.ok_or_else(invalid)?;
    grammar::schedule(key, text).map(Some).map_err(|error| refused(error, text))
}

pub fn spawn(state: AppState, clock: Clock) {
    if state.execution_mode.is_test() {
        return;
    }
    if let Some(seconds) = clock.test_seconds {
        println!("Scheduled work runs every {seconds} seconds ({TEST_CLOCK}).");
    }
    let running: Arc<Mutex<HashSet<String>>> = Arc::default();
    let running_crons: Arc<Mutex<HashSet<String>>> = Arc::default();
    tokio::spawn(async move {
        let mut test_ticker = clock.test_seconds.map(|_| {
            let mut ticker = tokio::time::interval(clock.tick());
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker
        });
        let mut last_cron_slot = None;
        loop {
            if let Some(ticker) = &mut test_ticker {
                ticker.tick().await;
            }
            let at = super::now_ms();
            let slot = cron::slot(at);
            let check_crons = last_cron_slot.is_none_or(|last| last < slot);
            if check_crons {
                last_cron_slot = Some(slot);
            }
            tick(&state, clock, &running, &running_crons, check_crons.then_some(at)).await;
            if test_ticker.is_none() {
                let delay = cron::MINUTE_MS - super::now_ms() % cron::MINUTE_MS;
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
    });
}

pub fn paused_schedules(deployment: &super::Deployment) -> Vec<Value> {
    let Some(work) = declared_schedules(&deployment.actions) else { return Vec::new() };
    let mut schedules = work
        .into_iter()
        .map(|(name, _, schedule)| json!({"action": name, "schedule": schedule.key(), "paused": true}))
        .collect::<Vec<_>>();
    if let Some(crons) = cron::declarations(deployment) {
        schedules.extend(crons.iter().map(|(id, cron)| {
            json!({"action": crate::functions::cron::run_name(id), "cron": id, "function": cron.function, "schedule": cron.cron.text(), "paused": true})
        }));
    }
    schedules.sort_by(|left, right| left["action"].as_str().cmp(&right["action"].as_str()));
    schedules
}

pub async fn run_manually(state: &AppState, deployment: &super::Deployment, name: &str) -> anyhow::Result<Value> {
    anyhow::ensure!(state.execution_mode.is_test(), "Manual schedule runs are available only in local test mode.");
    if let Some(id) = name.strip_prefix("cron:") {
        return cron::run(state, deployment, id, super::now_ms(), true).await;
    }
    let _app_handle = state.open_app(&deployment.id).await?;
    state.app_recovery.allow_store_change(&deployment.id, "run scheduled work")?;
    let operation = state.copies.operations.read().await;
    let publication = crate::AppLock::Publication.acquire(state, &deployment.id, false).await;
    let deployment =
        crate::deployment_by_id(state, &deployment.id).await.ok_or_else(|| anyhow::anyhow!("Deployment not found."))?;
    let program: ActionProgram = serde_json::from_str(&deployment.actions)?;
    let action = program.actions.get(name).ok_or_else(|| anyhow::anyhow!("Action {name} does not exist."))?;
    let schedule =
        declaration(name, action)?.ok_or_else(|| anyhow::anyhow!("Action {name} does not declare a schedule."))?;
    let execution = scheduled_context(&deployment, name);
    execution
        .authorize_action(name, &action.access)
        .map_err(|code| anyhow::anyhow!("Scheduled action {name} is not authorized: {code}."))?;
    let folder = crate::layout::data(&state.data_root, &deployment.id);
    anyhow::ensure!(folder.is_dir(), "App data for {} does not exist.", deployment.id);
    let lock = super::action_lock(state, &deployment.id, &action.kind).await;
    anyhow::ensure!(
        super::maintenance::pause(&state.data_root, &deployment.id).is_none(),
        "App {} is in maintenance.",
        deployment.id
    );
    state.app_recovery.allow_store_change(&deployment.id, "run scheduled work")?;
    let at = super::now_ms();
    let permit = state
        .guards
        .statement_permit(&deployment.id)
        .await
        .map_err(|_| anyhow::anyhow!("Scheduled operation could not acquire an app and installation SQL slot."))?;
    let outcome = lock
        .run_sql(state, action, parameters(action, at), permit, scheduled_execution(&deployment, name, action, at))
        .await;
    drop(lock);
    let changes = outcome.as_ref().ok().map(|ran| ran.answer["changes"].as_u64().unwrap_or(0));
    let error = outcome.as_ref().err().map(ToString::to_string);
    let action_name = name.to_owned();
    let recorded = blocking(&folder, move |folder| {
        usage::record_manual_schedule_run(folder, &usage::Run { action: &action_name, at, changes, error })
    })
    .await;
    let ran = outcome.map_err(|error| anyhow::anyhow!("Scheduled action {name} failed: {error}"))?;
    let changes = changes.unwrap_or(0);
    if changes > 0 {
        usage::signal(&state.data_root, &deployment.id, name, action, &json!({}), None);
    }
    let mut result = json!({"ran": true, "action": name, "schedule": schedule.key(), "changes": changes, "at": at});
    if let Some(intent) = ran.notify_intent {
        drop(publication);
        drop(operation);
        if let Err(error) = super::notify::handle_intent(state, &deployment.id, &intent).await {
            super::notify::wake_for_commit(state, &deployment.id);
            result["notice"] = json!(format!(
                "The changes were saved. Konae could not confirm the notice handoff. Check konae events before running the action again. {error:#}"
            ));
        }
    }
    if let Err(error) = recorded {
        result["usage"] = json!(format!("The action ran. Konae could not record the run in Usage. {error:#}"));
    }
    Ok(result)
}

async fn tick(
    state: &AppState,
    clock: Clock,
    running: &Arc<Mutex<HashSet<String>>>,
    running_crons: &Arc<Mutex<HashSet<String>>>,
    cron_at: Option<u64>,
) {
    let cron_time = cron_at
        .and_then(|at| time::OffsetDateTime::from_unix_timestamp((at / 1_000) as i64).ok().map(|time| (at, time)));
    use crate::installation::app_catalog;
    let catalogued = app_catalog::enabled(state) && clock.test_seconds.is_none();
    let due = if catalogued {
        match app_catalog::timed_apps(state, super::now_ms()).await {
            Ok(apps) => Some(apps),
            Err(error) => {
                eprintln!("Could not read scheduled app deadlines: {error:#}");
                None
            }
        }
    } else {
        None
    };
    let deployments = {
        let live = state.deployments.read().await;
        match due {
            Some(apps) => apps
                .into_iter()
                .filter_map(|app| {
                    let deployment = live.get(&app.hostname)?.clone();
                    Some((deployment, app.schedule_due, app.cron_due, app.cut))
                })
                .collect::<Vec<_>>(),
            None => live.values().cloned().map(|deployment| (deployment, true, true, None)).collect(),
        }
    };
    for (deployment, schedule_due, cron_due, cut) in deployments {
        if !schedule_due && !cron_due {
            continue;
        }
        if cron_due && let Some((at, time)) = cron_time {
            let running = cron::tick(state, &deployment, running_crons, at, time);
            if catalogued
                && !running
                && let Err(error) = app_catalog::set_cron_deadline(
                    state,
                    &deployment.id,
                    cut.as_deref(),
                    cron::next_after(&deployment, time),
                )
                .await
            {
                eprintln!("Could not confirm the next cron deadline for {}: {error:#}", deployment.id);
            }
        }
        if !schedule_due {
            continue;
        }
        let batch = ScheduleBatch::of(deployment);
        let id = batch.deployment.id.clone();
        if batch.work.is_empty() || super::maintenance::pause(&state.data_root, &id).is_some() {
            continue;
        }
        let Some(turn) = AppTurn::claim(running, &id) else { continue };
        let state = state.clone();
        tokio::spawn(async move {
            let _turn = turn;
            match run_due(&state, clock, &batch, &super::now_ms).await {
                Ok(Some(at)) => {
                    if catalogued
                        && let Err(error) = app_catalog::set_schedule_deadline(&state, id.clone(), cut, at).await
                    {
                        eprintln!("Could not confirm the next schedule deadline for {id}: {error:#}");
                    }
                }
                Ok(None) => {}
                Err(error) => eprintln!("Scheduled work for deployment {id} could not be read or recorded: {error:#}"),
            }
        });
    }
}

pub(crate) struct AppTurn {
    running: Arc<Mutex<HashSet<String>>>,
    app: String,
}

impl AppTurn {
    pub(crate) fn claim(running: &Arc<Mutex<HashSet<String>>>, app: &str) -> Option<Self> {
        running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(app.to_owned())
            .then(|| Self { running: running.clone(), app: app.to_owned() })
    }
}

impl Drop for AppTurn {
    fn drop(&mut self) {
        self.running.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&self.app);
    }
}

struct ScheduleBatch {
    deployment: super::Deployment,
    work: Vec<(String, ActionDefinition, Schedule)>,
}

impl ScheduleBatch {
    fn of(deployment: super::Deployment) -> Self {
        // A JSON key can spell any letter of "schedule" with a Unicode escape.
        if !deployment.actions.contains(r#""schedule""#) && !deployment.actions.contains(r"\u") {
            return Self { deployment, work: Vec::new() };
        }
        let mut work = declared_schedules(&deployment.actions).unwrap_or_default();
        work.sort_by(|a, b| a.0.cmp(&b.0));
        Self { deployment, work }
    }
}

fn declared_schedules(actions: &str) -> Option<Vec<(String, ActionDefinition, Schedule)>> {
    let program: ActionProgram = serde_json::from_str(actions).ok()?;
    Some(
        program
            .actions
            .into_iter()
            .filter_map(|(name, action)| {
                declaration(&name, &action).ok().flatten().map(|schedule| (name, action, schedule))
            })
            .collect(),
    )
}

pub(crate) struct Slot {
    pub action: String,
    pub schedule: String,
    pub after: i64,
    pub number: i64,
    pub at: u64,
}

pub(crate) struct SlotReceipt {
    pub number: i64,
    pub at: u64,
    pub changes: u64,
    pub notify_intent: Option<String>,
}

impl Slot {
    pub(crate) fn previous_receipt(&self, db: &Connection) -> anyhow::Result<Option<SlotReceipt>> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS __konae_schedule_slots (
                action TEXT PRIMARY KEY NOT NULL, schedule TEXT NOT NULL, slot INTEGER NOT NULL,
                at INTEGER NOT NULL, changes INTEGER NOT NULL, notify_intent TEXT
            )",
        )?;
        Ok(db
            .query_row(
                "SELECT slot, at, changes, notify_intent FROM __konae_schedule_slots
             WHERE action=?1 AND schedule=?2 AND slot>?3",
                params![self.action, self.schedule, self.after],
                |row| {
                    Ok(SlotReceipt {
                        number: row.get(0)?,
                        at: row.get(1)?,
                        changes: row.get(2)?,
                        notify_intent: row.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    pub(crate) fn record(&self, db: &Connection, ran: &crate::Ran) -> anyhow::Result<()> {
        db.execute(
            "INSERT INTO __konae_schedule_slots(action, schedule, slot, at, changes, notify_intent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(action) DO UPDATE SET
               schedule=excluded.schedule, slot=excluded.slot, at=excluded.at, changes=excluded.changes, notify_intent=excluded.notify_intent",
            params![
                self.action,
                self.schedule,
                self.number,
                self.at,
                ran.answer["changes"].as_u64().unwrap_or(0),
                ran.notify_intent,
            ],
        )?;
        Ok(())
    }
}

async fn run_due(
    state: &AppState,
    clock: Clock,
    batch: &ScheduleBatch,
    now: &(dyn Fn() -> u64 + Sync),
) -> anyhow::Result<Option<u64>> {
    let observed = &batch.deployment;
    let id = &observed.id;
    let _app_handle = state.open_app(id).await?;
    let _operation = state.copies.operations.read().await;
    let _publication = crate::AppLock::Publication.acquire(state, id, false).await;
    let Some(deployment) = crate::deployment_by_id(state, id).await else { return Ok(None) };
    if deployment.artifact_version != observed.artifact_version || deployment.actions != observed.actions {
        return Ok(None);
    }
    state.app_recovery.allow_store_change(id, "run scheduled work")?;
    let folder = crate::layout::data(&state.data_root, id);
    if !folder.is_dir() {
        return Ok(None);
    }
    let mut next = u64::MAX;
    let mut retry = false;
    for (name, action, schedule) in &batch.work {
        let execution = scheduled_context(&deployment, name);
        if execution.authorize_action(name, &action.access).is_err() {
            eprintln!("Scheduled action {name} on deployment {id} failed its execution authorization.");
            retry = true;
            continue;
        }
        let lock = super::action_lock(state, id, &action.kind).await;
        if super::maintenance::pause(&state.data_root, id).is_some() || !folder.is_dir() {
            return Ok(None);
        }
        let at = now();
        next = next.min(schedule.next_boundary(at));
        let (slot, key) = clock.place(schedule, at);
        let after = blocking(&folder, {
            let (name, key) = (name.clone(), key.clone());
            move |folder| usage::prepare_schedule_slot(folder, &name, &key, slot)
        })
        .await?;
        let Some(after) = after else { continue };
        let permit = match state.guards.statement_permit(id).await {
            Ok(permit) => permit,
            Err(_) => {
                eprintln!(
                    "Scheduled run of {name} on deployment {id} could not acquire an app and installation SQL slot."
                );
                retry = true;
                continue;
            }
        };
        let pending = crate::copies::Pending::begin(
            &state.data_root,
            &format!("{id}/{name} slot {slot}"),
            crate::copies::operation::SCHEDULE_RUN,
        )?;
        let outcome = lock
            .run_sql(
                state,
                action,
                parameters(action, at),
                permit,
                SqlExecution::ScheduledMutation {
                    slot: Slot { action: name.clone(), schedule: key.clone(), after, number: slot, at },
                    effects: scheduled_effects(&deployment, name, action, at),
                },
            )
            .await;
        wake_committed_notice(state, id, &outcome);
        let recovered_slot = outcome.as_ref().ok().and_then(|ran| ran.recovered_slot);
        retry |= outcome.is_err() || recovered_slot.is_some_and(|(_, recovered)| recovered < slot);
        let (at, slot) = recovered_slot.unwrap_or((at, slot));
        let changes = outcome.as_ref().ok().map(|ran| ran.answer["changes"].as_u64().unwrap_or(0));
        let error = outcome.err().map(|error| {
            eprintln!("Scheduled run of {name} on deployment {id} failed; the next tick tries again: {error}");
            error.to_string()
        });
        let action_name = name.clone();
        blocking(&folder, move |folder| {
            usage::record_run(folder, &usage::Run { action: &action_name, at, changes, error }, &key, slot)
        })
        .await?;
        if changes.is_some_and(|changes| changes > 0) {
            usage::confirmed_signals(async {
                usage::signal(&state.data_root, id, name, action, &json!({}), None);
            })
            .await?;
        }
        pending.finish()?;
        if recovered_slot.is_some() {
            crate::copies::operation::retire_schedule_run(&state.data_root, id, name, slot)?;
        }
    }
    Ok((!retry && next != u64::MAX).then_some(next))
}

fn scheduled_context(deployment: &super::Deployment, name: &str) -> crate::execution::Context {
    use crate::execution::{Actor, Context, JobAuthority};
    let actor = Actor::Job { id: format!("schedule:{name}"), authority: JobAuthority::ScheduledAction };
    Context::new(deployment.id.clone(), deployment.artifact_version.clone(), actor, [name.to_owned()])
}

fn wake_committed_notice(state: &AppState, id: &str, outcome: &anyhow::Result<crate::Ran>) {
    if outcome.as_ref().is_ok_and(|ran| ran.notify_intent.is_some()) {
        super::notify::wake_for_commit(state, id);
    }
}

fn scheduled_execution(deployment: &super::Deployment, name: &str, action: &ActionDefinition, at: u64) -> SqlExecution {
    scheduled_effects(deployment, name, action, at).map_or(SqlExecution::Standard, SqlExecution::MutationWithEffects)
}

fn scheduled_effects(
    deployment: &super::Deployment,
    name: &str,
    action: &ActionDefinition,
    at: u64,
) -> Option<super::notify::MutationContext> {
    action.notify.as_ref()?;
    Some(super::notify::MutationContext {
        app: deployment.id.clone(),
        release: deployment.artifact_version.clone(),
        action: name.to_owned(),
        input: json!({}),
        account: None,
        actor_id: None,
        at,
        documents_rule: None,
    })
}

fn parameters(action: &ActionDefinition, now: u64) -> Vec<SqlValue> {
    action
        .bindings
        .iter()
        .map(|binding| match binding.source.as_str() {
            "kernel" => SqlValue::Integer(now as i64),
            "literal" => super::json_sql(binding.value.as_ref().unwrap_or(&Value::Null)).unwrap_or(SqlValue::Null),
            _ => SqlValue::Null,
        })
        .collect()
}

async fn blocking<T: Send + 'static>(
    folder: &Path,
    work: impl FnOnce(&Path) -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    let folder = folder.to_path_buf();
    tokio::task::spawn_blocking(move || work(&folder)).await?
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_app_can_run_again_after_its_scheduled_work_panics() {
        let running = Arc::default();
        let turn = AppTurn::claim(&running, "app").unwrap();
        assert!(AppTurn::claim(&running, "app").is_none());
        let work = tokio::spawn(async move {
            let _turn = turn;
            panic!("scheduled work failed");
        });
        assert!(work.await.is_err());
        assert!(AppTurn::claim(&running, "app").is_some());
    }

    fn program(actions: &Value) -> ActionProgram {
        serde_json::from_value(json!({"version": 1, "actions": actions})).unwrap()
    }

    #[test]
    fn schedules_refuse_what_the_editor_refuses_with_the_same_message() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("schedule-cases.json")).unwrap();
        assert!(cases.len() >= 20);
        for case in cases {
            let program = program(&case["actions"]);
            let mut names = program.actions.keys().collect::<Vec<_>>();
            names.sort();
            let outcome = names.into_iter().try_for_each(|name| crate::validate_action(name, &program.actions[name]));
            crate::refusal::assert_case(&case, outcome);
        }
    }

    #[test]
    fn slots_follow_the_declaration_in_utc() {
        let at = utc;
        let quarter = Schedule::Every { minutes: 15 };
        assert_eq!(quarter.slot(at("2026-11-07T10:14:59")), quarter.slot(at("2026-11-07T10:00:00")));
        assert_eq!(quarter.slot(at("2026-11-07T10:15:00")), quarter.slot(at("2026-11-07T10:00:00")) + 1);
        let two = Schedule::Daily { minute_of_day: 120 };
        assert_eq!(two.key(), "daily 02:00");
        assert_eq!(two.slot(at("2026-11-07T01:59:59")), two.slot(at("2026-11-06T02:00:00")));
        assert_eq!(two.slot(at("2026-11-07T02:00:00")), two.slot(at("2026-11-06T02:00:00")) + 1);
        assert_eq!(two.slot(at("2026-11-07T23:00:00")), two.slot(at("2026-11-07T02:00:00")));
        assert_eq!(
            Schedule::Every { minutes: 1440 }.slot(at("2026-11-07T23:59:59")),
            Schedule::Every { minutes: 1440 }.slot(at("2026-11-07T00:00:00"))
        );
    }

    fn utc(text: &str) -> u64 {
        let number = |range: std::ops::Range<usize>| text[range].parse::<i64>().unwrap();
        let (y, m, d) = (number(0..4), number(5..7), number(8..10));
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let mp = if m > 2 { m - 3 } else { m + 9 };
        let doy = (153 * mp + 2) / 5 + d - 1;
        let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
        ((days * 86_400 + number(11..13) * 3600 + number(14..16) * 60 + number(17..19)) * 1000) as u64
    }

    #[test]
    fn the_test_clock_needs_a_loopback_bind_and_a_sane_value() {
        assert_eq!(Clock::parse("0.0.0.0", None).unwrap(), Clock { test_seconds: None });
        assert_eq!(Clock::parse("127.0.0.1", Some("2")).unwrap(), Clock { test_seconds: Some(2) });
        assert_eq!(Clock::parse("::1", Some("300")).unwrap(), Clock { test_seconds: Some(300) });
        assert_eq!(
            Clock::parse("0.0.0.0", Some("2")).unwrap_err().to_string(),
            "KONAE_SCHEDULE_MIN_SECONDS is for tests, and KONAE_BIND=0.0.0.0 is reachable from other machines. Remove it, or bind the Kernel to 127.0.0.1."
        );
        for bad in ["0", "301", "1.5", "-1", "two"] {
            assert_eq!(
                Clock::parse("127.0.0.1", Some(bad)).unwrap_err().to_string(),
                "KONAE_SCHEDULE_MIN_SECONDS must be a whole number of seconds from 1 to 300.",
                "{bad}"
            );
        }
        let clock = Clock { test_seconds: Some(2) };
        assert_eq!(clock.tick(), Duration::from_millis(500));
        let (slot, key) = clock.place(&Schedule::Daily { minute_of_day: 0 }, 10_000);
        assert_eq!((slot, key.as_str()), (5, "daily 00:00 (test clock 2s)"));
    }

    struct Rig {
        root: std::path::PathBuf,
        state: AppState,
        id: String,
        now: std::sync::atomic::AtomicU64,
    }

    impl Rig {
        async fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!("konae-schedule-{label}-{}", uuid::Uuid::new_v4()));
            let (state, _) = crate::tests::login_test_state(&root, "public").await;
            let id = state.deployments.read().await.values().next().unwrap().id.clone();
            let db = rusqlite::Connection::open(crate::layout::database(&root, &id)).unwrap();
            db.execute_batch(
                "CREATE TABLE holds (id INTEGER PRIMARY KEY, until INTEGER NOT NULL, released_at INTEGER);",
            )
            .unwrap();
            Self { root, state, id, now: Default::default() }
        }

        fn at(&self, text: &str) {
            self.now.store(utc(text), std::sync::atomic::Ordering::SeqCst);
        }

        async fn publish(&self, actions: &Value) -> ScheduleBatch {
            let mut deployments = self.state.deployments.write().await;
            let deployment = deployments.values_mut().find(|deployment| deployment.id == self.id).unwrap();
            deployment.actions = json!({"version": 1, "actions": actions}).to_string();
            ScheduleBatch::of(deployment.clone())
        }

        async fn run(&self, actions: &Value, clock: Clock) {
            let batch = self.publish(actions).await;
            let now = || self.now.load(std::sync::atomic::Ordering::SeqCst);
            run_due(&self.state, clock, &batch, &now).await.unwrap();
        }

        fn sql(&self, statement: &str) {
            let db = rusqlite::Connection::open(crate::layout::database(&self.root, &self.id)).unwrap();
            db.execute_batch(statement).unwrap();
        }

        fn released(&self) -> i64 {
            let db = rusqlite::Connection::open(crate::layout::database(&self.root, &self.id)).unwrap();
            db.query_row("SELECT COUNT(*) FROM holds WHERE released_at IS NOT NULL", [], |row| row.get(0)).unwrap()
        }

        fn runs(&self) -> Vec<(String, String, i64)> {
            usage::flush();
            let path = crate::layout::usage(&self.root, &self.id);
            let usage = usage::read_usage(&path, "2026-11-01", "2026-11-30").unwrap();
            let mut runs = usage["scheduled"]
                .as_array()
                .unwrap()
                .iter()
                .map(|run| {
                    (
                        run["action"].as_str().unwrap().to_owned(),
                        run["outcome"].as_str().unwrap().to_owned(),
                        run["changes"].as_i64().unwrap(),
                    )
                })
                .collect::<Vec<_>>();
            runs.reverse();
            runs
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn release(schedule: Value) -> Value {
        json!({"holds.release": {"kind": "mutation", "access": "authenticated", "schedule": schedule,
            "guard": "Nothing to release.", "signal": {"name": "holds.released", "properties": ["actor"]},
            "notify": {"to": "owner", "subject": "Holds released", "body": "The scheduled mutation committed."},
            "statement": "UPDATE holds SET released_at = ?1 WHERE released_at IS NULL AND until < ?1 AND ?2 IS NULL",
            "bindings": [{"source": "kernel", "field": "now"}, {"source": "actor", "field": "id"}]}})
    }

    #[tokio::test]
    async fn the_timer_recognizes_an_escaped_schedule_key() {
        let rig = Rig::new("escaped").await;
        let mut deployment = rig.publish(&release(json!({"every": "15m"}))).await.deployment;
        deployment.actions = deployment.actions.replace(r#""schedule""#, r#""sche\u0064ule""#);
        assert!(!deployment.actions.contains(r#""schedule""#));
        let batch = ScheduleBatch::of(deployment);
        assert_eq!(batch.work.len(), 1);
        assert_eq!(batch.work[0].0, "holds.release");
        assert_eq!(batch.work[0].2, Schedule::Every { minutes: 15 });
    }

    #[tokio::test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    async fn bench_round4_schedules() {
        let rig = Rig::new("benchmark").await;
        for (case, count, scheduled) in
            [("one_unscheduled", 1, false), ("hundred_unscheduled", 100, false), ("hundred_one_schedule", 100, true)]
        {
            let mut actions = if scheduled { release(json!({"every": "15m"})) } else { json!({}) };
            for i in actions.as_object().unwrap().len()..count {
                actions[format!("holds.list{i}")] = json!({
                    "kind": "query", "access": "authenticated",
                    "statement": "SELECT id FROM holds WHERE released_at IS NULL LIMIT 20",
                    "bindings": []
                });
            }
            let deployment = rig.publish(&actions).await.deployment;
            assert_eq!(crate::action_shape::read(&deployment.actions).unwrap().actions.len(), count);
            let mut samples = Vec::new();
            for iteration in 0..56 {
                let input = deployment.clone();
                let start = std::time::Instant::now();
                let batch = ScheduleBatch::of(std::hint::black_box(input));
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(batch.work.len(), usize::from(scheduled));
                if scheduled {
                    assert_eq!(batch.work[0].0, "holds.release");
                    assert_eq!(batch.work[0].2, Schedule::Every { minutes: 15 });
                }
                if iteration >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("schedules case={case} n={} p50={} p95={} ns", samples.len(), samples[25], samples[48]);
        }
    }

    #[tokio::test]
    async fn the_timer_runs_once_a_slot_resumes_from_the_store_and_retries_a_failure() {
        let rig = Rig::new("every").await;
        let real = Clock { test_seconds: None };
        let actions = release(json!({"every": "15m"}));
        rig.sql(&format!(
            "INSERT INTO holds(until) VALUES ({}), ({}), ({})",
            utc("2026-11-07T10:00:00"),
            utc("2026-11-07T10:10:00"),
            utc("2026-11-07T12:00:00")
        ));

        rig.at("2026-11-07T10:07:00");
        rig.run(&actions, real).await;
        assert_eq!((rig.released(), rig.runs().len()), (0, 0));

        rig.at("2026-11-07T10:16:00");
        rig.run(&actions, real).await;
        assert_eq!(rig.released(), 2);
        assert_eq!(rig.runs(), vec![("holds.release".into(), "ok".into(), 2)]);
        let db = rusqlite::Connection::open(crate::layout::database(&rig.root, &rig.id)).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM __konae_notify_intents WHERE state='pending'", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );

        rig.at("2026-11-07T10:29:59");
        rig.run(&actions, real).await;
        rig.run(&actions, real).await;
        assert_eq!(rig.runs().len(), 1);

        rig.at("2026-11-07T10:30:00");
        rig.run(&actions, real).await;
        assert_eq!(rig.runs()[1], ("holds.release".into(), "ok".into(), 0));

        rig.sql("ALTER TABLE holds RENAME TO holds_away");
        rig.at("2026-11-07T10:45:00");
        rig.run(&actions, real).await;
        rig.at("2026-11-07T10:46:00");
        rig.run(&actions, real).await;
        rig.sql("ALTER TABLE holds_away RENAME TO holds");
        rig.at("2026-11-07T10:47:00");
        rig.run(&actions, real).await;
        rig.at("2026-11-07T10:48:00");
        rig.run(&actions, real).await;
        let outcomes = rig.runs().into_iter().skip(2).map(|run| run.1).collect::<Vec<_>>();
        assert_eq!(outcomes, ["failed", "failed", "ok"]);

        rig.at("2026-11-07T13:05:00");
        rig.run(&actions, real).await;
        rig.run(&actions, real).await;
        assert_eq!(rig.runs().len(), 6);
        assert_eq!(rig.released(), 3);

        crate::maintenance::pause_for_test(&rig.root, &rig.id, true);
        rig.at("2026-11-07T13:15:00");
        rig.run(&actions, real).await;
        assert_eq!(rig.runs().len(), 6);
        crate::maintenance::pause_for_test(&rig.root, &rig.id, false);
        rig.run(&actions, real).await;
        assert_eq!(rig.runs().len(), 7);

        let path = crate::layout::usage(&rig.root, &rig.id);
        let usage = usage::read_usage(&path, "2026-11-07", "2026-11-07").unwrap();
        assert!(
            usage["totals"]
                .as_array()
                .unwrap()
                .contains(&json!({"kind": "scheduled", "name": "holds.release", "count": 7})),
            "{usage}"
        );
        assert!(!usage["totals"].as_array().unwrap().iter().any(|total| total["kind"] == "refused"));
        let signals = usage::read_signals(&path, Some("holds.released"), None).unwrap();
        assert_eq!(signals["signals"].as_array().unwrap().len(), 2);
        assert_eq!(signals["signals"][0]["properties"], json!({"actor": null}));
        let failed =
            &usage["scheduled"].as_array().unwrap().iter().find(|run| run["outcome"] == "failed").unwrap()["error"];
        assert!(failed.as_str().unwrap().contains("no such table: holds"), "{failed}");
    }

    #[tokio::test]
    async fn the_timer_uses_the_slot_from_the_replacement_it_waited_for() {
        let rig = Rig::new("replaced-usage").await;
        let clock = Clock { test_seconds: None };
        let actions = release(json!({"every": "15m"}));
        rig.sql("INSERT INTO holds(until) VALUES (0)");
        rig.at("2026-11-07T10:00:00");
        rig.run(&actions, clock).await;

        let lock = crate::database_lock(&rig.state, &rig.id).await;
        let entry = lock.entry.as_ref().unwrap();
        let holders = Arc::strong_count(entry);
        let at = utc("2026-11-07T10:15:00");
        let batch = rig.publish(&actions).await;
        let (slot, key) = clock.place(&batch.work[0].2, at);
        let state = rig.state.clone();
        let timer = tokio::spawn(async move { run_due(&state, clock, &batch, &|| at).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while Arc::strong_count(entry) == holders {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let incoming = rig.root.join("incoming");
        std::fs::create_dir(&incoming).unwrap();
        usage::schedule_baseline(&incoming, "holds.release", &key, slot).unwrap();
        let incoming = incoming.join(usage::USAGE_DATABASE);
        let live = crate::layout::usage(&rig.root, &rig.id);
        usage::replace(&live, Some(&incoming)).unwrap();
        drop(lock);
        timer.await.unwrap().unwrap();
        assert_eq!(rig.released(), 0);
        assert!(rig.runs().is_empty());
    }

    #[tokio::test]
    async fn work_selected_before_publication_cannot_run_a_removed_schedule() {
        let rig = Rig::new("retired-schedule").await;
        let clock = Clock { test_seconds: None };
        let actions = release(json!({"every": "15m"}));
        rig.sql("INSERT INTO holds(until) VALUES (0)");
        rig.at("2026-11-07T10:00:00");
        rig.run(&actions, clock).await;
        let previous = rig.publish(&actions).await;

        let publication = crate::AppLock::Publication.acquire(&rig.state, &rig.id, true).await;
        let state = rig.state.clone();
        let timer =
            tokio::spawn(async move { run_due(&state, clock, &previous, &|| utc("2026-11-07T10:15:00")).await });
        rig.publish(&json!({})).await;
        drop(publication);
        timer.await.unwrap().unwrap();
        assert_eq!(rig.released(), 0);
        assert!(rig.runs().is_empty());
    }

    #[tokio::test]
    async fn a_busy_sql_slot_leaves_copy_admission_and_the_schedule_slot_intact() {
        let mut rig = Rig::new("busy-sql").await;
        rig.state.guards =
            Arc::new(crate::limits::Guards::new(Vec::new()).with_statement_wait(Duration::from_millis(10)));
        let mut permits = Vec::new();
        while let Ok(permit) = rig.state.guards.statement_permit(&rig.id).await {
            permits.push(permit);
        }
        assert!(!permits.is_empty());
        let clock = Clock { test_seconds: None };
        let actions = release(json!({"every": "15m"}));
        rig.sql("INSERT INTO holds(until) VALUES (0)");
        rig.at("2026-11-07T10:00:00");
        rig.run(&actions, clock).await;
        rig.at("2026-11-07T10:15:00");
        rig.run(&actions, clock).await;
        assert_eq!(rig.released(), 0);
        assert!(rig.runs().is_empty());
        assert!(!rig.root.join(".copy-operations").exists());
        drop(permits);
        rig.run(&actions, clock).await;
        assert_eq!(rig.released(), 1);
    }

    #[tokio::test]
    async fn a_committed_slot_is_reconciled_without_repeating_its_mutation() {
        let rig = Rig::new("notice-without-usage").await;
        let clock = Clock { test_seconds: None };
        let actions = release(json!({"every": "15m"}));
        rig.sql("INSERT INTO holds(until) VALUES (0)");
        rig.at("2026-11-07T10:00:00");
        rig.run(&actions, clock).await;

        let usage = rusqlite::Connection::open(crate::layout::usage(&rig.root, &rig.id)).unwrap();
        usage
            .execute_batch(
                "CREATE TRIGGER reject_run BEFORE INSERT ON scheduled_runs BEGIN
            SELECT RAISE(FAIL, 'schedule history unavailable'); END;",
            )
            .unwrap();
        let batch = rig.publish(&actions).await;
        let failure = run_due(&rig.state, clock, &batch, &|| utc("2026-11-07T10:15:00")).await.unwrap_err();
        assert!(failure.to_string().contains("schedule history unavailable"), "{failure:#}");
        assert_eq!(rig.released(), 1);
        let db = rusqlite::Connection::open(crate::layout::database(&rig.root, &rig.id)).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM __konae_notify_intents WHERE state='pending'", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        let turn = tokio::time::timeout(
            Duration::from_secs(2),
            rig.state.dispatcher.next_turn(crate::execution::WorkResource::Notices),
        )
        .await
        .unwrap();
        assert_eq!(turn.app(), rig.id);
        drop(turn);

        usage.execute_batch("DROP TRIGGER reject_run").unwrap();
        rig.sql("INSERT INTO holds(until) VALUES (0)");
        let next = utc("2026-11-07T10:30:00");
        run_due(&rig.state, clock, &batch, &|| next).await.unwrap();
        assert_eq!(rig.released(), 1, "reconciling the previous slot ran the mutation again");
        let folder = crate::layout::data(&rig.root, &rig.id);
        let slot = clock.place(&batch.work[0].2, utc("2026-11-07T10:15:00")).0;
        assert_eq!(usage::schedule_slots(&folder).unwrap()["holds.release"].1, slot);
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM __konae_notify_intents", [], |row| row.get::<_, i64>(0)).unwrap(),
            1
        );

        run_due(&rig.state, clock, &batch, &|| next).await.unwrap();
        assert_eq!(rig.released(), 2, "the next slot can still run");
    }

    #[tokio::test]
    async fn load_deployments_keeps_a_legacy_route_and_schedule_running() {
        use axum::{
            body::{Body, to_bytes},
            extract::{Path as AxumPath, State},
            http::{Request, StatusCode, header},
        };
        let root = std::env::temp_dir().join(format!("konae-schedule-legacy-{}", uuid::Uuid::new_v4()));
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../test-fixtures/module-actions-schedule-route-0.9.0");
        for relative in ["konae.json", "app/actions.json", "app/schema.sql"] {
            let destination = crate::layout::folder(&root, "legacy_schedule_route").join(relative);
            std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
            std::fs::copy(fixture.join(relative), destination).unwrap();
        }
        let settings_path = crate::layout::settings(&root, "legacy_schedule_route");
        let mut settings: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
        settings["id"] = json!("legacy_schedule_route");
        settings["slug"] = json!("legacy-schedule-route");
        std::fs::write(&settings_path, serde_json::to_vec(&settings).unwrap()).unwrap();
        std::fs::create_dir_all(crate::layout::dist(&root, "legacy_schedule_route")).unwrap();
        std::fs::write(
            crate::layout::dist(&root, "legacy_schedule_route").join("index.html"),
            "<!doctype html><title>Legacy scheduled app</title>",
        )
        .unwrap();
        let actions =
            std::fs::read_to_string(crate::layout::sources(&root, "legacy_schedule_route").join("actions.json"))
                .unwrap();
        let installed = crate::Installed {
            hostname: "legacy-schedule-route.localhost".into(),
            created_at: 1,
            released_at: Some(2),
            source_digest: None,
            actions,
            artifact_version: "v1".into(),
            released: None,
        };
        std::fs::create_dir_all(crate::layout::private(&root, "legacy_schedule_route")).unwrap();
        std::fs::write(crate::layout::record(&root, "legacy_schedule_route"), serde_json::to_vec(&installed).unwrap())
            .unwrap();
        let database = crate::layout::database(&root, "legacy_schedule_route");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        rusqlite::Connection::open(&database)
            .unwrap()
            .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT NOT NULL);")
            .unwrap();

        let mut state = AppState::for_test(&root);
        state.deployments =
            Arc::new(tokio::sync::RwLock::new(crate::load_deployments(&root, "http://localhost").await.unwrap()));
        let deployment = state.deployments.read().await["legacy-schedule-route.localhost"].clone();
        assert!(deployment.modules["actions"]["on"].as_bool().unwrap());
        let request = Request::builder()
            .uri("/api/notes")
            .header(header::HOST, &deployment.hostname)
            .body(Body::empty())
            .unwrap();
        let response = crate::http::get_route(State(state.clone()), AxumPath("api/notes".into()), request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap()["result"],
            json!([])
        );

        let clock = Clock { test_seconds: None };
        let batch = ScheduleBatch::of(deployment);
        let before = utc("2026-11-07T10:00:00");
        run_due(&state, clock, &batch, &|| before).await.unwrap();
        let after = utc("2026-11-08T10:00:01");
        run_due(&state, clock, &batch, &|| after).await.unwrap();
        let rows: i64 = rusqlite::Connection::open(&database)
            .unwrap()
            .query_row("SELECT COUNT(*) FROM notes WHERE body='scheduled'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn test_mode_lists_paused_schedules_and_runs_one_through_the_kernel_action_path() {
        let mut rig = Rig::new("manual-test").await;
        rig.state.execution_mode = crate::execution::ExecutionMode::Test;
        let actions = release(json!({"every": "15m"}));
        let deployment = rig.publish(&actions).await.deployment;
        rig.sql("INSERT INTO holds(until) VALUES (0)");
        let folder = crate::layout::data(&rig.root, &rig.id);
        usage::schedule_baseline(&folder, "holds.release", "every 15m", 12).unwrap();
        assert_eq!(
            paused_schedules(&deployment),
            vec![json!({"action": "holds.release", "schedule": "every 15m", "paused": true})]
        );
        let answer = run_manually(&rig.state, &deployment, "holds.release").await.unwrap();
        assert_eq!(answer["changes"], 1);
        assert_eq!(answer["ran"], true);
        assert!(answer["notice"].as_str().unwrap().contains("mail queue is unavailable"));
        assert_eq!(rig.released(), 1);
        let second = run_manually(&rig.state, &deployment, "holds.release").await.unwrap();
        assert_eq!(second["changes"], 0);
        let first_day = usage::day(answer["at"].as_u64().unwrap());
        let last_day = usage::day(second["at"].as_u64().unwrap());
        let path = crate::layout::usage(&rig.root, &rig.id);
        let usage = usage::read_usage(&path, &first_day, &last_day).unwrap();
        assert_eq!(usage["scheduled"].as_array().unwrap().len(), 2);
        assert_eq!(usage::schedule_slots(&folder).unwrap()["holds.release"], ("every 15m".to_owned(), 12));
        let live = AppState { execution_mode: crate::execution::ExecutionMode::Live, ..rig.state.clone() };
        assert_eq!(
            run_manually(&live, &deployment, "holds.release").await.unwrap_err().to_string(),
            "Manual schedule runs are available only in local test mode."
        );
    }

    #[tokio::test]
    async fn a_daily_job_runs_at_its_time_once_and_a_changed_schedule_starts_afresh() {
        let rig = Rig::new("daily").await;
        let real = Clock { test_seconds: None };
        let daily = release(json!({"daily": "02:00"}));
        rig.at("2026-11-07T10:00:00");
        rig.run(&daily, real).await;
        rig.at("2026-11-08T01:59:59");
        rig.run(&daily, real).await;
        assert!(rig.runs().is_empty(), "nothing before 02:00");
        rig.at("2026-11-08T02:00:30");
        rig.run(&daily, real).await;
        rig.at("2026-11-08T03:00:00");
        rig.run(&daily, real).await;
        assert_eq!(rig.runs().len(), 1);
        let moved = release(json!({"daily": "04:00"}));
        rig.at("2026-11-08T05:00:00");
        rig.run(&moved, real).await;
        assert_eq!(rig.runs().len(), 1);
        rig.at("2026-11-09T04:00:00");
        rig.run(&moved, real).await;
        assert_eq!(rig.runs().len(), 2);
        rig.run(&moved, Clock { test_seconds: Some(2) }).await;
        assert_eq!(rig.runs().len(), 2);
        rig.at("2026-11-09T04:00:02");
        rig.run(&moved, Clock { test_seconds: Some(2) }).await;
        assert_eq!(rig.runs().len(), 3);
    }

    #[test]
    fn a_run_binds_now_its_literals_and_no_actor() {
        let program = program(&json!({
            "holds.release": {"kind": "mutation", "access": "authenticated", "schedule": {"every": "5m"},
                "statement": "UPDATE holds SET released_at = ?1 WHERE until < ?1 AND (?2 IS NULL) AND kind = ?3",
                "bindings": [{"source": "kernel", "field": "now"}, {"source": "actor", "field": "id"}, {"source": "literal", "value": "room"}]}
        }));
        assert_eq!(
            parameters(&program.actions["holds.release"], 42),
            vec![SqlValue::Integer(42), SqlValue::Null, SqlValue::Text("room".into())]
        );
    }
}
