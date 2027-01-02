#[cfg(test)]
use rusqlite::Connection;
use rusqlite::OptionalExtension;
use serde_json::{Map, Value};

use super::mail::{self, Notice, NoticeOutcome};
use super::{ActionDefinition, AppState, Deployment};

mod declaration;
mod outbox;

#[cfg(test)]
use outbox::ensure_intent_schema;
#[cfg(test)]
pub(crate) use outbox::wake_pending;
pub use outbox::{IntentEffect, MutationContext, spawn_worker};
pub(crate) use outbox::{
    TransferHold, handle_intent, pause_exported_intents, prepare_transfer, record_delivery_result,
    resume_imported_intents, validate_imported_intents, wake_for_commit,
};

use declaration::Part;
pub use declaration::{
    Declaration, MAX_BODY_CHARS, MAX_SUBJECT_CHARS, Recipient, check_columns, declaration, returning, with_returning,
};

pub const CONTACT_EMAIL_INVALID: &str = "The contact email is not a valid email address.";

pub fn owner_notices(actions: &str) -> Vec<String> {
    let program: Value = serde_json::from_str(actions).unwrap_or(Value::Null);
    let mut names: Vec<String> = program["actions"]
        .as_object()
        .map(|actions| {
            actions
                .iter()
                .filter(|(_, action)| action["notify"]["to"] == "owner")
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

pub fn contact_view(deployment: &Deployment) -> Value {
    serde_json::json!({
        "deploymentId": deployment.id,
        "contactEmail": deployment.contact_email,
        "ownerNotices": owner_notices(&deployment.actions),
    })
}

pub async fn set_contact_email(
    state: &AppState,
    deployment: &Deployment,
    email: Option<&str>,
) -> anyhow::Result<Value> {
    let email = email
        .map(|email| super::auth::normalize_email(email).map_err(|_| anyhow::anyhow!(CONTACT_EMAIL_INVALID)))
        .transpose()?;
    let updated = Deployment { contact_email: email, ..deployment.clone() };
    super::persist_deployment(state, &updated).await?;
    crate::deployments::register_deployment(state, &updated).await;
    Ok(contact_view(&updated))
}

const MAX_VALUE_CHARS: usize = 200;
const MAX_RENDERED_SUBJECT_CHARS: usize = 200;
const MAX_RENDERED_BODY_CHARS: usize = 5000;

pub const MAX_RETURNED_ROWS: usize = 1000;
const MAX_LISTED_ROWS: usize = 50;
pub const MAX_RECIPIENTS_PER_RUN: usize = 50;

pub fn format_now(now_ms: u64) -> String {
    let minutes = now_ms / 60_000;
    let (year, month, day) = super::copies::civil_from_days((minutes / 1440) as i64);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02} UTC", minutes % 1440 / 60, minutes % 60)
}

pub struct Changed<'a> {
    pub count: u64,
    pub rows: &'a [Map<String, Value>],
    pub now: u64,
}

struct Fill<'a> {
    input: &'a Value,
    actor: Option<&'a str>,
    now: u64,
    columns: &'a [String],
    rows: &'a [&'a Map<String, Value>],
    count: u64,
}

fn value_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(value)) => mail::one_line(value, MAX_VALUE_CHARS),
        Some(Value::Null) | None => String::new(),
        Some(value) => mail::one_line(&value.to_string(), MAX_VALUE_CHARS),
    }
}

fn listed(fill: &Fill<'_>) -> String {
    let mut lines: Vec<String> = fill
        .rows
        .iter()
        .take(MAX_LISTED_ROWS)
        .map(|row| {
            let values: Vec<String> = fill.columns.iter().map(|column| value_text(row.get(column))).collect();
            format!("- {}", values.join(" · "))
        })
        .collect();
    let more = fill.count.saturating_sub(lines.len() as u64);
    if more > 0 {
        lines.push(format!("- and {more} more"));
    }
    lines.join("\n")
}

fn fill(parts: &[Part], values: &Fill<'_>) -> String {
    let mut text = String::new();
    for part in parts {
        match part {
            Part::Text(value) => text.push_str(value),
            Part::Input(key) => text.push_str(&value_text(values.input.get(key))),
            Part::ActorId => text.push_str(values.actor.unwrap_or_default()),
            Part::KernelNow => text.push_str(&format_now(values.now)),
            Part::Changes => text.push_str(&listed(values)),
            Part::ChangesCount => text.push_str(&values.count.to_string()),
        }
    }
    text
}

fn render(declared: &Declaration, app_name: &str, values: &Fill<'_>) -> (String, String, String) {
    let app = mail::one_line(app_name, 80);
    let app = if app.is_empty() { "Konae".to_owned() } else { app };
    let subject = mail::one_line(&fill(&declared.subject, values), MAX_RENDERED_SUBJECT_CHARS);
    let subject = if subject.is_empty() { format!("Notice from {app}") } else { subject };
    let body: String = fill(&declared.body, values).trim().chars().take(MAX_RENDERED_BODY_CHARS).collect();
    let why = match declared.to {
        Recipient::Owner => format!("{app} sent this notice through Konae because you own the app."),
        Recipient::Actor => format!("{app} sent this notice through Konae after something you did in the app."),
        Recipient::Column(_) => {
            format!("{app} sent this notice through Konae because a change in the app names your account.")
        }
    };
    let text = format!("{body}\n\n-- \n{why}\n");
    let html = format!(
        "<!doctype html><html><body style=\"font-family:system-ui,sans-serif;line-height:1.5;color:#20232a\"><p>{}</p><p style=\"color:#586174\">{}</p></body></html>",
        mail::escape_html(&body).replace('\n', "<br>"),
        mail::escape_html(&why),
    );
    (subject, text, html)
}

pub struct Caller<'a> {
    pub account: Option<&'a str>,
    pub actor_id: Option<&'a str>,
}

pub async fn record(
    state: &AppState,
    deployment: &Deployment,
    name: &str,
    action: &ActionDefinition,
    input: &Value,
    caller: Caller<'_>,
    changed: Changed<'_>,
) {
    let Ok(Some(declared)) = declaration(name, action) else { return };
    let state = state.clone();
    let deployment = deployment.clone();
    let name = name.to_owned();
    let input = input.clone();
    let account = caller.account.map(str::to_owned);
    let actor_id = caller.actor_id.map(str::to_owned);
    let (count, rows, now) = (changed.count, changed.rows.to_vec(), changed.now);
    let outcome = tokio::task::spawn_blocking(move || {
        let run = Changed { count, rows: &rows, now };
        let outcomes =
            queue_notices(&state, &deployment, &name, &declared, &input, account.as_deref(), actor_id.as_deref(), &run)
                .unwrap_or_else(|error_value| {
                    eprintln!("Notice of {name} on {} could not be recorded: {error_value}", deployment.id);
                    vec![NoticeOutcome::Refused("storage-error")]
                });
        for outcome in outcomes {
            let reason = match outcome {
                NoticeOutcome::Queued => "queued",
                NoticeOutcome::Refused(kind) => kind,
            };
            super::usage::count(
                &state.data_root,
                &deployment.id,
                super::usage::Operation::Notify(format!("{name}: {reason}")),
            );
        }
    })
    .await;
    if let Err(error_value) = outcome {
        eprintln!("Notice task failed: {error_value}");
    }
}

fn recipients<'a>(
    column: &str,
    rows: &'a [Map<String, Value>],
) -> std::collections::BTreeMap<&'a str, Vec<&'a Map<String, Value>>> {
    let mut named: std::collections::BTreeMap<&str, Vec<&Map<String, Value>>> = std::collections::BTreeMap::new();
    for row in rows {
        if let Some(id) = row.get(column).and_then(Value::as_str).filter(|id| !id.is_empty()) {
            named.entry(id).or_default().push(row);
        }
    }
    named
}

#[allow(clippy::too_many_arguments)]
fn queue_notices(
    state: &AppState,
    deployment: &Deployment,
    name: &str,
    declared: &Declaration,
    input: &Value,
    account: Option<&str>,
    actor_id: Option<&str>,
    changed: &Changed<'_>,
) -> anyhow::Result<Vec<NoticeOutcome>> {
    let Some(queue) = state.accounts.queue.as_ref() else {
        return Ok(vec![NoticeOutcome::Refused("no-transport")]);
    };
    let creator = super::accounts::project_creator(state, &deployment.project_id).unwrap_or_else(|| "operator".into());
    let send = |account_id: Option<&str>,
                recipient: &str,
                rows: &[&Map<String, Value>],
                count: u64|
     -> anyhow::Result<NoticeOutcome> {
        let values = Fill { input, actor: actor_id, now: changed.now, columns: &declared.changes, rows, count };
        let (subject, text, html) = render(declared, &deployment.project_name, &values);
        let scope = super::auth::deployment_scope(&deployment.id);
        queue.record_notice(&Notice {
            recipient,
            scope: &scope,
            creator: &creator,
            app_name: &deployment.project_name,
            action: name,
            subject: &subject,
            text: &text,
            html: &html,
            account_id,
            intent_id: None,
        })
    };
    let all: Vec<&Map<String, Value>> = changed.rows.iter().collect();
    match &declared.to {
        Recipient::Owner => match deployment.contact_email.as_deref() {
            Some(email) => Ok(vec![send(None, email, &all, changed.count)?]),
            None => Ok(vec![NoticeOutcome::Refused("owner-has-no-email")]),
        },
        Recipient::Actor => {
            let Some(account) = account else {
                return Ok(vec![NoticeOutcome::Refused("no-account")]);
            };
            match verified_email(state, &deployment.id, account)? {
                Some(email) => Ok(vec![send(Some(account), &email, &all, changed.count)?]),
                None => Ok(vec![NoticeOutcome::Refused("unverified-email")]),
            }
        }
        Recipient::Column(column) => {
            let mut outcomes = Vec::new();
            for (index, (id, rows)) in recipients(column, changed.rows).into_iter().enumerate() {
                if index >= MAX_RECIPIENTS_PER_RUN {
                    outcomes.push(NoticeOutcome::Refused("recipient-cap"));
                    continue;
                }
                outcomes.push(match verified_email(state, &deployment.id, id)? {
                    Some(email) => send(Some(id), &email, &rows, rows.len() as u64)?,
                    None => NoticeOutcome::Refused("not-a-verified-account"),
                });
            }
            Ok(outcomes)
        }
    }
}

fn verified_email(state: &AppState, deployment_id: &str, account: &str) -> anyhow::Result<Option<String>> {
    let path = crate::layout::identity(&state.data_root, deployment_id);
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(crate::app_db::read_current_identity(&path, |db| {
        db.prepare_cached("SELECT email FROM app_users WHERE id = ?1 AND state = 'active' AND verified_at IS NOT NULL")?
            .query_row([account], |row| row.get(0))
            .optional()
    })?)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_counts_one_notice_outcome_per_intent_and_recipient() {
        let root = std::env::temp_dir().join(format!("konae-notice-usage-{}", uuid::Uuid::new_v4()));
        let app = "booking";
        let database = crate::layout::database(&root, app);
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let connection = Connection::open(database).unwrap();
        ensure_intent_schema(&connection).unwrap();
        connection.execute(
            "INSERT INTO __konae_notify_intents (id,payload_json,state,created_at) VALUES ('test',?1,'handed_off',1)",
            [json!({"action":"bookings.create"}).to_string()],
        ).unwrap();
        drop(connection);
        let today = crate::usage::day(crate::now_ms());
        for (recipient, result) in [
            ("first", "queued"),
            ("first", "queued"),
            ("first", "delivered"),
            ("first", "queued"),
            ("second", "delivered"),
            ("third", "refused:unverified-email"),
            ("third", "refused:unverified-email"),
            ("fourth", "failed"),
            ("fourth", "accepted"),
        ] {
            record_delivery_result(&root, "deployment:booking", "test", recipient, result).unwrap();
        }
        crate::usage::flush();
        let end = crate::usage::day(crate::now_ms());
        let usage = crate::usage::read_usage(&crate::layout::usage(&root, app), &today, &end).unwrap();
        assert_eq!(
            usage["totals"],
            json!([
                {"kind":"notify","name":"bookings.create: queued","count":3},
                {"kind":"notify","name":"bookings.create: unverified-email","count":1}
            ])
        );
        let state = AppState::for_test(&root);
        prepare_transfer(&state, app).unwrap();
        let connection = Connection::open(crate::layout::database(&root, app)).unwrap();
        let saved: String = connection
            .query_row("SELECT payload_json FROM __konae_notify_intents WHERE id='test'", [], |row| row.get(0))
            .unwrap();
        let saved: Value = serde_json::from_str(&saved).unwrap();
        assert_eq!(saved["results"]["first"], "delivered");
        assert_eq!(saved["results"]["fourth"], "failed");
        drop(connection);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn startup_wakes_a_committed_notice_when_its_post_commit_signal_was_lost() {
        let root = std::env::temp_dir().join(format!("konae-notify-recovery-{}", uuid::Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let deployment: Deployment = serde_json::from_value(json!({
            "id": "notice_app", "projectId": "notice_project", "projectName": "Notice app",
            "slug": "notice-app", "url": "http://notice-app.localhost", "createdAt": 1,
            "manifest": {}, "hostname": "notice-app.localhost", "actions": "{}",
            "artifactVersion": "v1", "signupPolicy": {"mode": "open", "allowlist": []},
            "signInMethods": ["password"] }))
        .unwrap();
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        let database = crate::layout::data(&root, &deployment.id).join("database.sqlite");
        std::fs::create_dir_all(database.parent().unwrap()).unwrap();
        let connection = Connection::open(&database).unwrap();
        ensure_intent_schema(&connection).unwrap();
        connection.execute(
            "INSERT INTO __konae_notify_intents (id,payload_json,state,created_at) VALUES ('committed-intent','{}','pending',1)",
            [],
        ).unwrap();
        drop(connection);

        wake_pending(&state).await;
        assert_eq!(state.dispatcher.next(crate::execution::WorkResource::Notices).await, deployment.id);
        let _ = std::fs::remove_dir_all(root);
    }

    fn program(actions: &Value) -> super::super::ActionProgram {
        serde_json::from_value(json!({"version": 1, "actions": actions})).unwrap()
    }

    #[test]
    fn notify_refuses_what_the_editor_refuses_with_the_same_message() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("notify-cases.json")).unwrap();
        assert!(cases.len() >= 15);
        for case in cases {
            let program = program(&case["actions"]);
            let outcome = super::super::action_shape::check_program(&program);
            crate::refusal::assert_case(&case, outcome);
        }
    }

    fn plain<'a>(input: &'a Value, actor: Option<&'a str>) -> Fill<'a> {
        Fill { input, actor, now: 0, columns: &[], rows: &[], count: 1 }
    }

    #[test]
    fn notify_columns_are_checked_against_the_schema_as_the_editor_checks_them() {
        let cases: Vec<Value> = serde_json::from_str(include_str!("notify-column-cases.json")).unwrap();
        assert!(cases.len() >= 8);
        for case in cases {
            let program = program(&case["actions"]);
            let connection = Connection::open_in_memory().unwrap();
            connection.execute_batch(case["schema"].as_str().unwrap()).unwrap();
            let outcome = program.actions.iter().try_for_each(|(name, action)| {
                connection.prepare(&action.statement).expect("the statement prepares on its own");
                check_columns(&connection, name, action)
            });
            crate::refusal::assert_case(&case, outcome);
        }
    }

    #[test]
    fn the_kernel_appends_its_returning_clause_after_cutting_a_trailing_semicolon() {
        let columns = vec!["title".to_owned(), "assignee_id".to_owned()];
        assert_eq!(
            with_returning("UPDATE t SET a = 1 ; -- done", &columns),
            "UPDATE t SET a = 1\nRETURNING [title], [assignee_id]"
        );
        assert_eq!(
            with_returning("UPDATE t SET a = ';' -- x", &columns),
            "UPDATE t SET a = ';' -- x\nRETURNING [title], [assignee_id]"
        );
    }

    #[test]
    fn kernel_now_reads_as_a_utc_minute() {
        assert_eq!(format_now(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_now(1_793_948_400_000 + 59_999), "2026-11-06 07:00 UTC");
    }

    fn reminders() -> super::super::ActionProgram {
        program(&json!({
            "tasks.remind": {"kind": "mutation", "access": "authenticated", "schedule": {"daily": "07:00"},
                "statement": "UPDATE tasks SET reminded_at = ?1 WHERE reminded_at IS NULL",
                "bindings": [{"source": "kernel", "field": "now"}],
                "notify": {"to": {"column": "assignee_id"}, "changes": ["title", "due_day"],
                    "subject": "{changes.count} due", "body": "At {kernel.now}:\n{changes}"}}
        }))
    }

    fn row(title: &str, assignee: Value) -> Map<String, Value> {
        let value = json!({"title": title, "due_day": "2026-11-08", "assignee_id": assignee});
        value.as_object().unwrap().clone()
    }

    #[test]
    fn each_named_account_reads_only_the_rows_that_name_it() {
        let program = reminders();
        let declared = declaration("tasks.remind", &program.actions["tasks.remind"]).unwrap().unwrap();
        assert_eq!(declared.returning(), vec!["title", "due_day", "assignee_id"]);
        let rows = vec![
            row("Water\nplants", json!("ana")),
            row("File taxes", json!("ben")),
            row("Call mum", json!("ana")),
            row("Nobody", Value::Null),
            row("Number", json!(7)),
        ];
        let named = recipients("assignee_id", &rows);
        assert_eq!(named.keys().copied().collect::<Vec<_>>(), vec!["ana", "ben"]);
        let input = json!({});
        let ana = &named["ana"];
        let values = Fill {
            input: &input,
            actor: None,
            now: 1_793_948_400_000,
            columns: &declared.changes,
            rows: ana,
            count: ana.len() as u64,
        };
        let (subject, text, _) = render(&declared, "Chores", &values);
        assert_eq!(subject, "2 due");
        assert!(
            text.starts_with("At 2026-11-06 07:00 UTC:\n- Water plants · 2026-11-08\n- Call mum · 2026-11-08\n\n-- \n"),
            "{text}"
        );
        assert!(!text.contains("File taxes"));
        assert!(text.contains("because a change in the app names your account."));
    }

    #[test]
    fn changes_lists_fifty_rows_and_counts_the_rest() {
        let program = reminders();
        let declared = declaration("tasks.remind", &program.actions["tasks.remind"]).unwrap().unwrap();
        let rows: Vec<Map<String, Value>> = (0..60).map(|index| row(&format!("t{index}"), json!("ana"))).collect();
        let listed: Vec<&Map<String, Value>> = rows.iter().collect();
        let input = json!({});
        let values =
            Fill { input: &input, actor: None, now: 0, columns: &declared.changes, rows: &listed, count: 1200 };
        let (_, text, _) = render(&declared, "Chores", &values);
        assert!(text.contains("- t49 · 2026-11-08\n- and 1150 more\n"), "{text}");
        assert!(!text.contains("t50 "));
    }

    fn booking() -> super::super::ActionProgram {
        program(&json!({
            "bookings.create": {"kind": "mutation", "access": "authenticated",
                "statement": "INSERT INTO bookings (user_id, room, title) VALUES (?1, ?2, ?3)",
                "bindings": [{"source": "actor", "field": "id"}, {"source": "input", "key": "room", "type": "string"},
                    {"source": "input", "key": "title", "type": "string", "nullable": true},
                    {"source": "input", "key": "hours", "type": "number", "nullable": true}],
                "notify": {"to": "actor", "subject": "Booked {input.room}{input.title}",
                    "body": "Room {input.room} for {input.hours} h.\nBooked by {actor.id}. Braces } stay."}}
        }))
    }

    #[test]
    fn a_notice_escapes_values_strips_their_line_breaks_and_caps_them() {
        let program = booking();
        let action = &program.actions["bookings.create"];
        let declared = declaration("bookings.create", action).unwrap().unwrap();
        assert_eq!(declared.to, Recipient::Actor);
        let input = json!({"room": "Oak\r\nBcc: x@example.test <b>", "title": "x".repeat(500), "hours": 2});
        let (subject, text, html) = render(&declared, "Room\nboard", &plain(&input, Some("user-1")));
        assert!(!subject.contains(['\r', '\n']));
        assert!(subject.starts_with("Booked Oak Bcc: x@example.test <b>"));
        assert_eq!(subject.chars().count(), MAX_RENDERED_SUBJECT_CHARS);
        assert!(
            text.starts_with("Room Oak Bcc: x@example.test <b> for 2 h.\nBooked by user-1. Braces } stay.\n\n-- \n")
        );
        assert!(text.contains("Room board sent this notice through Konae after something you did in the app."));
        assert!(
            html.contains("Room Oak Bcc: x@example.test &lt;b&gt; for 2 h.<br>Booked by user-1.")
                && !html.contains("<b>")
        );
        let (subject, text, _) = render(&declared, "Rooms", &plain(&json!({"room": "Oak", "title": null}), None));
        assert_eq!(subject, "Booked Oak");
        assert!(text.starts_with("Room Oak for  h.\nBooked by . Braces } stay."));
    }

    #[test]
    fn a_subject_that_renders_empty_names_the_app() {
        let program = program(&json!({
            "notes.add": {"kind": "mutation", "access": "authenticated", "statement": "INSERT INTO notes (body) VALUES (?1)",
                "bindings": [{"source": "input", "key": "body", "type": "string", "nullable": true}],
                "notify": {"to": "owner", "subject": "{input.body}", "body": "{input.body}"}}
        }));
        let declared = declaration("notes.add", &program.actions["notes.add"]).unwrap().unwrap();
        let (subject, text, _) = render(&declared, "Notes", &plain(&json!({}), None));
        assert_eq!(subject, "Notice from Notes");
        assert!(text.ends_with("Notes sent this notice through Konae because you own the app.\n"));
    }
}

#[cfg(test)]
mod recipient_reads {
    use super::*;

    fn seed(path: &std::path::Path) -> Connection {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "CREATE TABLE app_users(id TEXT PRIMARY KEY, email TEXT, state TEXT, verified_at INTEGER);
            WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<49)
            INSERT INTO app_users SELECT 'id'||i, i||'@example.test', 'active', 1 FROM n;",
        )
        .unwrap();
        db
    }

    #[test]
    fn recipient_reads_follow_suspension_and_identity_replacement() {
        let app = crate::accounts::tests::fixture(crate::auth::Verification::Local, false);
        let path = crate::layout::identity(&app.root, "notes");
        let email = || verified_email(&app.state, "notes", "id0").unwrap();
        assert_eq!(email(), None);
        let db = seed(&path);
        assert_eq!(email().as_deref(), Some("0@example.test"));
        db.execute("UPDATE app_users SET state='suspended' WHERE id='id0'", []).unwrap();
        assert_eq!(email(), None);
        db.execute("UPDATE app_users SET state='active', verified_at=NULL WHERE id='id0'", []).unwrap();
        assert_eq!(email(), None);
        drop(db);
        let next = path.with_extension("new");
        let replacement = seed(&next);
        replacement.execute("UPDATE app_users SET email='new@example.test' WHERE id='id0'", []).unwrap();
        drop(replacement);
        std::fs::rename(next, &path).unwrap();
        assert_eq!(email().as_deref(), Some("new@example.test"));
        assert_eq!(verified_email(&app.state, "notes", "missing").unwrap(), None);
        crate::app_db::forget(&path);
    }

    #[test]
    #[ignore = "manual benchmark of recipient checks before queuing mail"]
    fn bench_round2_notices() {
        let app = crate::accounts::tests::fixture(crate::auth::Verification::Local, false);
        let path = crate::layout::identity(&app.root, "notes");
        drop(seed(&path));
        for count in [1, MAX_RECIPIENTS_PER_RUN] {
            let ids: Vec<_> = (0..count).map(|i| format!("id{i}")).collect();
            let mut samples = Vec::new();
            for run in 0..110 {
                let start = std::time::Instant::now();
                for id in &ids {
                    std::hint::black_box(verified_email(&app.state, "notes", id).unwrap().unwrap());
                }
                if run >= 10 {
                    samples.push(start.elapsed().as_nanos());
                }
            }
            samples.sort_unstable();
            eprintln!("notices recipients={count} n=100 p50={} p95={} ns", samples[49], samples[94]);
        }
        crate::app_db::forget(&path);
    }
}
