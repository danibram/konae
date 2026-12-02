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
        let declaration = action
            .notify
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Notify declaration is missing."))?;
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
    let has_transfer_state = connection
        .prepare(
            "SELECT 1 FROM pragma_table_info('__konae_notify_intents') WHERE name='transfer_state'",
        )?
        .exists([])?;
    if !has_transfer_state {
        connection.execute(
            "ALTER TABLE __konae_notify_intents ADD COLUMN transfer_state TEXT",
            [],
        )?;
    }
    connection.execute_batch(
        "CREATE INDEX IF NOT EXISTS __konae_notify_pending
           ON __konae_notify_intents(state,created_at,id);",
    )?;
    Ok(())
}

pub(crate) fn pause_exported_intents(path: &std::path::Path) -> anyhow::Result<()> {
    let Some(connection) = open_existing_outbox(path)? else {
        return Ok(());
    };
    check_portable_pending(&connection, None)?;
    connection.execute(
        "UPDATE __konae_notify_intents SET transfer_state='paused' WHERE state='pending'",
        [],
    )?;
    Ok(())
}

pub(crate) fn resume_imported_intents(path: &Path, destination: &str) -> anyhow::Result<()> {
    let Some(connection) = open_existing_outbox(path)? else {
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
    if let Some(connection) = read_outbox(&path)? {
        check_handed_off_receipts(&connection)?;
    }
    Ok(())
}

fn check_handed_off_receipts(connection: &Connection) -> anyhow::Result<()> {
    let mut statement = connection
        .prepare("SELECT id,payload_json FROM __konae_notify_intents WHERE state='handed_off'")?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (id, payload) = row?;
        let payload: Value = serde_json::from_str(&payload)?;
        anyhow::ensure!(
            !payload["results"]
                .as_object()
                .is_some_and(|results| results.values().any(|result| result == "queued")),
            "App transfer is blocked because notice intent {id} still has an unconfirmed mail receipt. Keep the app on this installation until mail.sqlite records a terminal result."
        );
    }
    Ok(())
}

fn check_portable_pending(
    connection: &Connection,
    destination: Option<&str>,
) -> anyhow::Result<()> {
    let mut statement = connection
        .prepare("SELECT id,payload_json FROM __konae_notify_intents WHERE state='pending'")?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (id, payload) = row?;
        let payload: Value = serde_json::from_str(&payload)?;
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
    }
    Ok(())
}

pub(crate) fn validate_imported_intents(path: &Path, destination: &str) -> anyhow::Result<()> {
    if let Some(connection) = read_outbox(path)? {
        check_handed_off_receipts(&connection)?;
        check_portable_pending(&connection, Some(destination))?;
    }
    Ok(())
}

fn read_outbox(path: &Path) -> anyhow::Result<Option<crate::app_recovery::ProtectedConnection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let connection = crate::app_recovery::open_read_only(path)?;
    if !crate::table_exists(&connection, "__konae_notify_intents")? {
        return Ok(None);
    }
    Ok(Some(connection))
}

pub(crate) fn wake_for_commit(state: &AppState, app: &str) {
    state
        .dispatcher
        .wake(crate::execution::WorkResource::Notices, app.to_owned());
}

fn open_existing_outbox(
    path: &Path,
) -> anyhow::Result<Option<crate::app_recovery::ProtectedConnection>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    let connection = crate::app_recovery::open_read_write(path)?;
    if !crate::table_exists(&connection, "__konae_notify_intents")? {
        return Ok(None);
    }
    ensure_intent_schema(&connection)?;
    Ok(Some(connection))
}

fn pending_intent(
    path: &Path,
    requested: Option<&str>,
) -> anyhow::Result<Option<(String, IntentPayload)>> {
    let Some(connection) = open_existing_outbox(path)? else {
        return Ok(None);
    };
    let result: Option<(String, String)> = connection
        .query_row(
            "SELECT id,payload_json FROM __konae_notify_intents
         WHERE state='pending' AND COALESCE(transfer_state,'')<>'paused' AND (?1 IS NULL OR id=?1)
         ORDER BY created_at,id LIMIT 1",
            [requested],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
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
    let guard = crate::database_lock(state, app).await;
    let state = state.clone();
    tokio::task::spawn_blocking(move || {
        let _publication = publication;
        let _guard = guard;
        state
            .app_recovery
            .allow_store_change(&deployment.id, "deliver app notices")?;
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
        anyhow::ensure!(
            payload.app == deployment.id,
            "Notify intent {id} belongs to another app."
        );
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
    let record_refusal = |recipient: &str, reason: &str| -> anyhow::Result<()> {
        record_delivery_result(
            &state.data_root,
            &scope,
            id,
            recipient,
            &format!("refused:{reason}"),
        )?
        .context("The app database is unavailable for the notice receipt.")?;
        Ok(())
    };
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
            for (index, (account, rows)) in
                recipients(column, &payload.rows).into_iter().enumerate()
            {
                let result = if index < MAX_RECIPIENTS_PER_RUN {
                    send_to_account(account, &rows, rows.len() as u64, "not-a-verified-account")
                } else {
                    record_refusal(account, "recipient-cap")
                };
                if let Err(failure) = result {
                    first_failure.get_or_insert(failure);
                }
            }
            first_failure.map_or(Ok(()), Err)
        }
    }
}

#[cfg(test)]
pub(crate) async fn handle_intent(state: &AppState, deployment: &Deployment, id: &str) {
    let publication = crate::AppLock::Publication
        .acquire(state, &deployment.id, false)
        .await;
    if let Err(error) = deliver_turn(state, &deployment.id, Some(id.to_owned()), publication).await
    {
        eprintln!("Notify intent {id} failed: {error:#}");
    }
}

pub fn spawn_worker(state: AppState) {
    if state.accounts.queue.is_none() {
        return;
    }
    tokio::spawn(async move {
        wake_pending(&state).await;
        let resource = crate::execution::WorkResource::Notices;
        let mut timers = crate::execution::AppTimers::default();
        loop {
            let turn = state.dispatcher.next_due_turn(resource, &mut timers).await;
            let app = turn.app().to_owned();
            timers.cancel(&app);
            if state
                .app_recovery
                .allow_store_change(&app, "deliver app notices")
                .is_err()
            {
                timers.remove(&app);
                continue;
            }
            let Some(publication) = crate::AppLock::Publication
                .acquire(&state, &app, false)
                .now_or_never()
            else {
                timers.schedule_retry(app, std::time::Instant::now());
                continue;
            };
            match deliver_turn(&state, &app, None, publication).await {
                Ok(Turn::Idle) => timers.reset_retries(&app),
                Ok(Turn::HandedOff) => {
                    timers.reset_retries(&app);
                    state.dispatcher.wake(resource, app);
                }
                Ok(Turn::Maintenance) => {
                    timers.reset_retries(&app);
                    timers.schedule(
                        app,
                        std::time::Instant::now() + std::time::Duration::from_secs(60),
                    );
                }
                Err(failure) => {
                    eprintln!("Notify delivery for {app} failed: {failure:#}");
                    timers.schedule_retry(app, std::time::Instant::now());
                }
            }
        }
    });
}

pub(crate) async fn wake_pending(state: &AppState) {
    let apps: Vec<String> = state
        .deployments
        .read()
        .await
        .values()
        .map(|deployment| deployment.id.clone())
        .collect();
    for app in apps {
        if state
            .app_recovery
            .allow_store_change(&app, "deliver app notices")
            .is_err()
        {
            continue;
        }
        let path = crate::layout::database(&state.data_root, &app);
        let pending = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            let Some(connection) = open_existing_outbox(&path)? else {
                return Ok(false);
            };
            Ok(connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM __konae_notify_intents
                 WHERE state='pending' AND COALESCE(transfer_state,'')<>'paused')",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .context("Notify startup scan stopped")
        .and_then(|pending| pending);
        match pending {
            Ok(false) => continue,
            Ok(true) => {}
            Err(failure) => eprintln!("Notify startup scan for {app} failed: {failure:#}"),
        }
        wake_for_commit(state, &app);
    }
}

pub(crate) fn record_delivery_result(
    data_root: &std::path::Path,
    scope: &str,
    intent_id: &str,
    recipient: &str,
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
    let transaction =
        connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    anyhow::ensure!(
        transaction
            .prepare(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='__konae_notify_intents'"
            )?
            .exists([])?,
        "Mail receipt for notice intent {intent_id} cannot be copied because the app database has no portable notice table."
    );
    let payload = transaction.query_row(
        "SELECT payload_json FROM __konae_notify_intents WHERE id=?1", [intent_id], |row| row.get::<_, String>(0),
    ).optional()?.with_context(|| format!("Mail receipt for notice intent {intent_id} cannot be copied because its app intent is missing."))?;
    let mut payload: Value = serde_json::from_str(&payload)?;
    let previous = payload["results"].get(recipient);
    if previous
        .and_then(Value::as_str)
        .is_some_and(|prior| delivery_progress(prior) >= delivery_progress(result))
    {
        transaction.commit()?;
        return Ok(Some(false));
    }
    let first_receipt = previous.is_none();
    if !payload["results"].is_object() {
        payload["results"] = Value::Object(Map::new());
    }
    payload["results"][recipient] = Value::String(result.to_owned());
    let json = serde_json::to_string(&payload)?;
    let changed = transaction.execute(
        "UPDATE __konae_notify_intents SET payload_json=?1 WHERE id=?2",
        rusqlite::params![json, intent_id],
    )?;
    anyhow::ensure!(
        changed == 1,
        "Mail receipt for notice intent {intent_id} did not reach the app database."
    );
    transaction.commit()?;
    if first_receipt && let Some(action) = payload["action"].as_str() {
        let outcome = result.strip_prefix("refused:").unwrap_or("queued");
        crate::usage::count(
            data_root,
            app,
            crate::usage::Operation::Notify(format!("{action}: {outcome}")),
        );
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
