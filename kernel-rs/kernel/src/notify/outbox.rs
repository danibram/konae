use std::path::{Path, PathBuf};

use anyhow::Context;
use futures_util::FutureExt;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{
    Fill, MAX_RECIPIENTS_PER_RUN, Recipient, declaration::saved_declaration, recipients, render,
    verified_email,
};
use crate::mail::{Notice, NoticeOutcome};
use crate::{ActionDefinition, AppState, Deployment};

const INTENT_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS __konae_notify_intents (id TEXT PRIMARY KEY, payload_json TEXT NOT NULL, state TEXT NOT NULL CHECK (state IN ('pending','handed_off','paused')), created_at INTEGER NOT NULL) WITHOUT ROWID";
const MAX_PENDING_INTENTS_PER_APP: i64 = 1000;

#[derive(Clone)]
pub struct MutationContext {
    pub app: String,
    pub release: String,
    pub action: String,
    pub input: Value,
    pub account: Option<String>,
    pub actor_id: Option<String>,
    pub at: u64,
    pub documents_rule: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct IntentPayload {
    app: String,
    release: String,
    action: String,
    declaration: Value,
    input: Value,
    account: Option<String>,
    actor_id: Option<String>,
    count: u64,
    rows: Vec<Map<String, Value>>,
    at: u64,
}

pub struct IntentEffect {
    pub id: String,
    payload: IntentPayload,
}

impl IntentEffect {
    pub fn new(
        id: String,
        action: &ActionDefinition,
        context: MutationContext,
        changed: &crate::Ran,
    ) -> anyhow::Result<Self> {
        let declaration = action.notify.clone().ok_or_else(|| anyhow::anyhow!("Notify declaration is missing."))?;
        Ok(Self {
            id,
            payload: IntentPayload {
                app: context.app,
                release: context.release,
                action: context.action,
                declaration,
                input: context.input,
                account: context.account,
                actor_id: context.actor_id,
                count: changed.answer["changes"].as_u64().unwrap_or(0),
                rows: changed.rows.clone(),
                at: context.at,
            },
        })
    }
}

impl crate::execution::TransactionEffect for IntentEffect {
    fn prepare(
        &self,
        connection: &crate::execution::EffectTransaction<'_>,
    ) -> rusqlite::Result<()> {
        ensure_intent_schema(connection)?;
        let pending: i64 = connection.query_row(
            "SELECT COUNT(*) FROM __konae_notify_intents WHERE state='pending'",
            [],
            |row| row.get(0),
        )?;
        if pending >= MAX_PENDING_INTENTS_PER_APP {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let payload = serde_json::to_string(&self.payload)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        connection.execute("INSERT INTO __konae_notify_intents (id,payload_json,state,created_at) VALUES (?1,?2,'pending',?3)",
            params![self.id, payload, self.payload.at as i64])?;
        Ok(())
    }
}

pub(super) fn ensure_intent_schema(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch(INTENT_SCHEMA)?;
    if !crate::table_has_column(connection, "__konae_notify_intents", "transfer_state")? {
        connection.execute("ALTER TABLE __konae_notify_intents ADD COLUMN transfer_state TEXT", [])?;
    }
    connection.execute_batch(
        "CREATE INDEX IF NOT EXISTS __konae_notify_pending
           ON __konae_notify_intents(state,created_at,id);",
    )?;
    Ok(())
}

pub(crate) fn pause_exported_intents(path: &std::path::Path) -> anyhow::Result<()> {
    let Some(connection) = open_outbox(path, OutboxAccess::Write)? else {
        return Ok(());
    };
    check_portable_pending(&connection, None)?;
    connection.execute("UPDATE __konae_notify_intents SET transfer_state='paused' WHERE state='pending'", [])?;
    Ok(())
}

pub(crate) fn resume_imported_intents(path: &Path, destination: &str) -> anyhow::Result<()> {
    let Some(connection) = open_outbox(path, OutboxAccess::Write)? else {
        return Ok(());
    };
    check_handed_off_receipts(&connection)?;
    check_portable_pending(&connection, Some(destination))?;
    connection.execute("UPDATE __konae_notify_intents SET transfer_state=NULL WHERE state='pending' AND transfer_state='paused'", [])?;
    Ok(())
}

#[must_use = "Keep the hold alive until the app transfer has finished."]
pub(crate) struct TransferHold {
    data_root: PathBuf,
    app: String,
    owned: bool,
}

impl TransferHold {
    pub(crate) fn created_marker(&self) -> bool {
        self.owned
    }

    pub(crate) fn begin(data_root: &Path, app: &str) -> anyhow::Result<Self> {
        let already_held = crate::maintenance::read(data_root, app)["maintenance"] == true;
        if !already_held {
            crate::maintenance::set(data_root, app, true)?;
        }
        Ok(Self {
            data_root: data_root.to_path_buf(),
            app: app.to_owned(),
            owned: !already_held,
        })
    }
}

impl Drop for TransferHold {
    fn drop(&mut self) {
        if self.owned
            && let Err(error) = crate::maintenance::set(&self.data_root, &self.app, false)
        {
            eprintln!("Could not restore maintenance after app transfer: {error}");
        }
    }
}

pub(crate) fn prepare_transfer(state: &AppState, app: &str) -> anyhow::Result<()> {
    let scope = crate::auth::deployment_scope(app);
    if let Some(queue) = state.accounts.queue.as_ref() {
        queue.prepare_app_transfer(&scope)?;
    }
    let path = crate::layout::database(&state.data_root, app);
    if let Some(connection) = open_outbox(&path, OutboxAccess::Inspect)? {
        check_handed_off_receipts(&connection)?;
    }
    Ok(())
}

fn check_handed_off_receipts(connection: &Connection) -> anyhow::Result<()> {
    check_intents(connection, "handed_off", |id, payload| {
        anyhow::ensure!(
            !payload["results"]
                .as_object()
                .is_some_and(|results| results.values().any(|result| result == "queued")),
            "App transfer is blocked because notice intent {id} still has an unconfirmed mail receipt. Keep the app on this installation until mail.sqlite records a terminal result."
        );
        Ok(())
    })
}

fn check_portable_pending(connection: &Connection, destination: Option<&str>) -> anyhow::Result<()> {
    check_intents(connection, "pending", |id, payload| {
        anyhow::ensure!(
            !payload["results"]
                .as_object()
                .is_some_and(|results| !results.is_empty()),
            "App transfer is blocked because notice intent {id} has a partial handoff. Finish handing off the notice on the source installation, then export again."
        );
        if let Some(destination) = destination {
            anyhow::ensure!(
                payload["app"].as_str() == Some(destination),
                "Notice intent {id} needs its original app ID. Import into that app or finish handing off the notice on the source installation, then export again."
            );
        }
        Ok(())
    })
}

fn check_intents(
    connection: &Connection, state: &str, check: impl Fn(&str, &Value) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut statement = connection.prepare("SELECT id,payload_json FROM __konae_notify_intents WHERE state=?1")?;
    for row in statement.query_map([state], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))? {
        let (id, payload) = row?;
        check(&id, &serde_json::from_str(&payload)?)?;
    }
    Ok(())
}

pub(crate) fn validate_imported_intents(path: &Path, destination: &str) -> anyhow::Result<()> {
    if let Some(connection) = open_outbox(path, OutboxAccess::Inspect)? {
        check_handed_off_receipts(&connection)?;
        check_portable_pending(&connection, Some(destination))?;
    }
    Ok(())
}

pub(crate) fn wake_for_commit(state: &AppState, app: &str) {
    state.dispatcher.wake(crate::execution::WorkResource::Notices, app.to_owned());
}

enum OutboxAccess {
    Inspect,
    Write,
}

fn open_outbox(
    path: &Path, access: OutboxAccess,
) -> anyhow::Result<Option<crate::app_recovery::ProtectedConnection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let connection = match access {
        OutboxAccess::Inspect => crate::app_recovery::open_read_only(path)?,
        OutboxAccess::Write => crate::app_recovery::open_read_write(path)?,
    };
    if !crate::table_exists(&connection, "__konae_notify_intents")? {
        return connection.verified_read(None);
    }
    if matches!(access, OutboxAccess::Write) {
        ensure_intent_schema(&connection)?;
    }
    Ok(Some(connection))
}

fn pending_intent(
    path: &Path,
    requested: Option<&str>,
) -> anyhow::Result<Option<(String, IntentPayload)>> {
    let Some(connection) = open_outbox(path, OutboxAccess::Write)? else {
        return Ok(None);
    };
    let result: Option<(String, String)> = connection
        .query_row(
            "SELECT id,payload_json FROM __konae_notify_intents
         WHERE state='pending' AND COALESCE(transfer_state,'')<>'paused' AND (?1 IS NULL OR id=?1)
         ORDER BY created_at,id LIMIT 1",
            [requested],
            |row| Ok((row.get(0)?, row.get(1)?)),
).optional()?;
    result
        .map(|(id, json)| Ok((id, serde_json::from_str(&json)?)))
        .transpose()
}

enum Turn {
    Idle,
    Maintenance,
    HandedOff,
}

async fn deliver_turn(
    state: &AppState,
    app: &str,
    requested: Option<String>,
    publication: crate::NamedLockGuard,
) -> anyhow::Result<Turn> {
    let Some(deployment) = crate::deployment_by_id(state, app).await else {
        return Ok(Turn::Idle);
    };
    let operation = state.copies.operations.clone().read_owned().await;
    let guard = crate::database_lock(state, app).await;
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let _operation = operation;
        let _publication = publication;
        let _guard = guard;
        state.app_recovery.allow_store_change(&deployment.id, "deliver app notices")?;
        if crate::maintenance::pause(&state.data_root, &deployment.id).is_some() {
            return Ok(Turn::Maintenance);
        }
        let Some(queue) = state.accounts.queue.as_ref() else {
            return Ok(Turn::Idle);
        };
        let path = crate::layout::database(&state.data_root, &deployment.id);
        let Some((id, payload)) = pending_intent(&path, requested.as_deref())? else {
            return Ok(Turn::Idle);
        };
        anyhow::ensure!(payload.app == deployment.id, "Notify intent {id} belongs to another app.");
        deliver(&state, &deployment, queue, &id, &payload)
            .with_context(|| format!("Notify intent {id} remains pending"))?;
        let changed = crate::app_recovery::open_read_write(&path)?.execute(
            "UPDATE __konae_notify_intents SET state='handed_off' WHERE id=?1 AND state='pending'",
            [&id],
        )?;
        anyhow::ensure!(changed == 1, "Notify intent {id} could not be handed off.");
        Ok(Turn::HandedOff)
    })
    .await
    .context("Notify delivery task stopped")?
}

fn deliver(
    state: &AppState,
    deployment: &Deployment,
    queue: &crate::mail::MailQueue,
    id: &str,
    payload: &IntentPayload,
) -> anyhow::Result<()> {
    let declared = saved_declaration(&payload.action, &payload.declaration)?;
    let creator = crate::accounts::project_creator(state, &deployment.project_id)
        .unwrap_or_else(|| "operator".into());
    let scope = crate::auth::deployment_scope(&deployment.id);
    let record_refusals = |recipients: &[&str], reason: &str| -> anyhow::Result<()> {
        if recipients.is_empty() { return Ok(()); }
        record_delivery_results(&state.data_root, &scope, id, recipients, &format!("refused:{reason}"))?
            .context("The app database is unavailable for the notice receipt.")?;
        Ok(())
    };
    let record_refusal = |recipient: &str, reason: &str| record_refusals(&[recipient], reason);
    let send = |account: Option<&str>,
                recipient: &str,
                rows: &[&Map<String, Value>],
                count|
     -> anyhow::Result<()> {
        let values = Fill {
            input: &payload.input,
            actor: payload.actor_id.as_deref(),
            now: payload.at,
            columns: &declared.changes,
            rows,
            count,
        };
        let (subject, text, html) = render(&declared, &deployment.project_name, &values);
        let notice = Notice {
            recipient,
            scope: &scope,
            creator: &creator,
            app_name: &deployment.project_name,
            action: &payload.action,
            subject: &subject,
            text: &text,
            html: &html,
            account_id: account,
            intent_id: Some(id),
        };
        match queue.record_notice_intent(&notice)? {
            NoticeOutcome::Queued => Ok(()),
            NoticeOutcome::Refused(kind) => record_refusal(recipient, kind),
        }
    };
    let send_to_account =
        |account: &str, rows: &[&Map<String, Value>], count, absent| match verified_email(
            state,
            &deployment.id,
            account,
        )? {
            Some(email) => send(Some(account), &email, rows, count),
            None => record_refusal(account, absent),
        };
    match &declared.to {
        Recipient::Owner => match deployment.contact_email.as_deref() {
            Some(email) => send(
                None,
                email,
                &payload.rows.iter().collect::<Vec<_>>(),
                payload.count,
            ),
            None => record_refusal("", "owner-has-no-email"),
        },
        Recipient::Actor => match payload.account.as_deref() {
            Some(account) => send_to_account(
                account,
                &payload.rows.iter().collect::<Vec<_>>(),
                payload.count,
                "unverified-email",
            ),
            None => record_refusal("", "no-account"),
        },
        Recipient::Column(column) => {
            let mut first_failure = None;
            let mut named = recipients(column, &payload.rows).into_iter();
            for (account, rows) in named.by_ref().take(MAX_RECIPIENTS_PER_RUN) {
                if let Err(failure) = send_to_account(account, &rows, rows.len() as u64, "not-a-verified-account") {
                    first_failure.get_or_insert(failure);
                }
            }
            let over_the_cap = named.map(|(account, _)| account).collect::<Vec<_>>();
            if let Err(failure) = record_refusals(&over_the_cap, "recipient-cap") {
                first_failure.get_or_insert(failure);
            }
            first_failure.map_or(Ok(()), Err)
        }
    }
}

pub(crate) async fn handle_intent(state: &AppState, app: &str, id: &str) -> anyhow::Result<()> {
    anyhow::ensure!(state.accounts.queue.is_some(), "The mail queue is unavailable.");
    let publication = crate::AppLock::Publication.acquire(state, app, false).await;
    match deliver_turn(state, app, Some(id.to_owned()), publication).await? {
        Turn::HandedOff | Turn::Idle => Ok(()),
        Turn::Maintenance => anyhow::bail!("The app is in maintenance."),
    }
}

pub fn spawn_worker(state: AppState) {
    use crate::{execution::{AppTimers, NextTurn, TimerOnWake, WorkResource, serve_serial_work}, installation::app_wakes};
    use std::time::{Duration, Instant};

    if state.accounts.queue.is_none() {
        return;
    }
    tokio::spawn(async move {
        let mut timers = AppTimers::default();
        if !matches!(app_wakes::recover_timers(&state, WorkResource::Notices, &mut timers).await, Ok(true)) {
            wake_pending(&state).await;
        }
        serve_serial_work(&state, WorkResource::Notices, TimerOnWake::Cancel, timers, async |state, app| {
            let _app_handle = match state.open_app(app).await {
                Ok(handle) => handle,
                Err(error) => {
                    eprintln!("Notice worker could not open app {app}: {error:#}");
                    return NextTurn::Retry;
                }
            };
            if state.app_recovery.allow_store_change(app, "deliver app notices").is_err() {
                return NextTurn::Disabled;
            }
            let Some(publication) = crate::AppLock::Publication.acquire(state, app, false).now_or_never() else {
                return NextTurn::Retry;
            };
            match deliver_turn(state, app, None, publication).await {
                Ok(Turn::Idle) => match notice_deadline(state, app).await {
                    Ok(Some(_)) => NextTurn::Rescan,
                    Ok(None) => NextTurn::Idle,
                    Err(error) => {
                        eprintln!("Could not reconcile notice deadline for {app}: {error:#}");
                        NextTurn::Retry
                    }
                },
                Ok(Turn::HandedOff) => NextTurn::Rescan,
                Ok(Turn::Maintenance) => NextTurn::CheckAt(Instant::now() + Duration::from_secs(60)),
                Err(failure) => {
                    eprintln!("Notify delivery for {app} failed: {failure:#}");
                    NextTurn::Retry } } }).await;
    });
}

pub(crate) async fn wake_pending(state: &AppState) {
    let resource = crate::execution::WorkResource::Notices;
    match crate::installation::app_wakes::deadlines(state, resource).await {
        Ok(entries) => for (app, _) in entries { wake_for_commit(state, &app); },
        Err(error) => eprintln!("Could not restore pending notice wakes: {error:#}"),
    }
    let mut apps = crate::deployments::deployment_ids(state).await;
    let after = match crate::installation::app_wakes::backfill_after(state, resource).await {
        Ok(after) => after,
        Err(error) => {
            eprintln!("Could not read notice backfill progress: {error:#}");
            return;
        }
    };
    for batch in crate::installation::app_wakes::backfill_batches(&mut apps, after.as_deref()) {
        for app in batch {
            let _app_handle = match state.open_app(app).await {
                Ok(handle) => handle,
                Err(failure) => {
                    eprintln!("Notify startup scan could not open {app}: {failure:#}");
                    wake_for_commit(state, app);
                    return;
                }
            };
            if let Err(error) = state.app_recovery.allow_store_change(app, "deliver app notices") {
                eprintln!("Notify startup scan for {app} was refused: {error:#}");
                wake_for_commit(state, app);
                return;
            }
            match notice_deadline(state, app).await {
                Ok(deadline) => {
                    if let Err(error) = crate::installation::app_wakes::record_backfill(state, resource, app, deadline).await {
                        eprintln!("Could not save notice deadline for {app}: {error:#}");
                        wake_for_commit(state, app);
                        return;
                    }
                    if deadline.is_some() { wake_for_commit(state, app); }
                }
                Err(failure) => {
                    eprintln!("Notify startup scan for {app} failed: {failure:#}");
                    wake_for_commit(state, app);
                    return;
                }
            }
        }
        tokio::task::yield_now().await;
    }
    if let Err(error) = crate::installation::app_wakes::finish_migration(state, resource).await {
        eprintln!("Could not finish migrating notice deadlines: {error:#}");
    }
}

async fn notice_deadline(state: &AppState, app: &str) -> anyhow::Result<Option<i64>> {
    let _operation = state.copies.operations.read().await;
    crate::installation::app_wakes::reconcile(state, crate::execution::WorkResource::Notices, app, async || {
        let path = crate::layout::database(&state.data_root, app);
        let pending = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            let Some(connection) = open_outbox(&path, OutboxAccess::Inspect)? else {
                return Ok(false);
            };
            let current_schema = crate::table_has_column(&connection, "__konae_notify_intents", "transfer_state")?;
            let sql = if current_schema {
                "SELECT EXISTS(SELECT 1 FROM __konae_notify_intents
                 WHERE state='pending' AND COALESCE(transfer_state,'')<>'paused')"
            } else {
                "SELECT EXISTS(SELECT 1 FROM __konae_notify_intents WHERE state='pending')"
            };
            let pending = connection.query_row(sql, [], |row| row.get(0))?;
            connection.verified_read(pending)
        }).await??;
        Ok(pending.then(|| crate::now_ms() as i64))
    }).await
}

pub(crate) fn record_delivery_result(
    data_root: &std::path::Path,
    scope: &str,
    intent_id: &str,
    recipient: &str,
    result: &str,
) -> anyhow::Result<Option<bool>> {
    record_delivery_results(data_root, scope, intent_id, &[recipient], result)
}

fn record_delivery_results(
    data_root: &std::path::Path,
    scope: &str,
    intent_id: &str,
    recipients: &[&str],
    result: &str,
) -> anyhow::Result<Option<bool>> {
    let Some(app) = scope.strip_prefix("deployment:") else {
        return Ok(None);
    };
    let path = crate::layout::data(data_root, app).join("database.sqlite");
    crate::app_recovery::allow_path_store_change(&path, "record an email delivery result")?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let mut connection = crate::app_recovery::open_read_write(&path)?;
    connection.busy_timeout(std::time::Duration::from_secs(5))?;
    let transaction = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    anyhow::ensure!(
        crate::exact_table_exists(&transaction, "__konae_notify_intents")?,
        "Mail receipt for notice intent {intent_id} cannot be copied because the app database has no portable notice table."
    );
    let payload = transaction.query_row(
        "SELECT payload_json FROM __konae_notify_intents WHERE id=?1", [intent_id], |row| row.get::<_, String>(0),
    ).optional()?.with_context(|| format!("Mail receipt for notice intent {intent_id} cannot be copied because its app intent is missing."))?;
    let mut payload: Value = serde_json::from_str(&payload)?;
    if !payload["results"].is_object() {
        payload["results"] = Value::Object(Map::new());
    }
    let mut advanced = false;
    let mut first_receipts = 0;
    for recipient in recipients {
        let previous = payload["results"].get(*recipient);
        if previous.and_then(Value::as_str).is_some_and(|prior| delivery_progress(prior) >= delivery_progress(result)) {
            continue;
        }
        first_receipts += u64::from(previous.is_none());
        payload["results"][*recipient] = Value::String(result.to_owned());
        advanced = true;
    }
    if !advanced {
        transaction.commit()?;
        return Ok(Some(false));
    }
    let json = serde_json::to_string(&payload)?;
    let changed = transaction.execute(
        "UPDATE __konae_notify_intents SET payload_json=?1 WHERE id=?2",
        rusqlite::params![json, intent_id],
    )?;
    anyhow::ensure!(changed == 1, "Mail receipt for notice intent {intent_id} did not reach the app database.");
    transaction.commit()?;
    if let Some(action) = payload["action"].as_str() {
        let outcome = result.strip_prefix("refused:").unwrap_or("queued");
        for _ in 0..first_receipts {
            crate::usage::count(data_root, app, crate::usage::Operation::Notify(format!("{action}: {outcome}")));
        }
    }
    Ok(Some(true))
}

fn delivery_progress(result: &str) -> u8 {
    match result {
        "queued" => 0,
        "accepted" => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_recipients_share_one_commit() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("konae-notice-receipts-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(crate::layout::data(&root, "app"))?;
        let database = rusqlite::Connection::open(crate::layout::database(&root, "app"))?;
        database.execute_batch(
            r#"CREATE TABLE __konae_notify_intents(id TEXT PRIMARY KEY, payload_json TEXT NOT NULL);
               CREATE TABLE writes(id TEXT);
               CREATE TRIGGER count_writes AFTER UPDATE ON __konae_notify_intents BEGIN INSERT INTO writes VALUES(new.id); END;
               INSERT INTO __konae_notify_intents VALUES('intent','{"results":{"account-1":"accepted"}}');"#,
        )?;
        let accounts = (0..200).map(|index| format!("account-{index}")).collect::<Vec<_>>();
        let accounts = accounts.iter().map(String::as_str).collect::<Vec<_>>();
        let record = || record_delivery_results(&root, "deployment:app", "intent", &accounts, "refused:recipient-cap");
        assert_eq!(record()?, Some(true));
        assert_eq!(record()?, Some(false));
        assert_eq!(database.query_row("SELECT count(*) FROM writes", [], |row| row.get::<_, u32>(0))?, 1);
        let payload: String = database.query_row("SELECT payload_json FROM __konae_notify_intents", [], |row| row.get(0))?;
        let payload: Value = serde_json::from_str(&payload)?;
        assert_eq!(payload["results"].as_object().unwrap().len(), 200);
        assert_eq!(payload["results"]["account-7"], "refused:recipient-cap");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
