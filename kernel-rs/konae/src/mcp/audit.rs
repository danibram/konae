use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use rusqlite::params;
use serde_json::Value;

use crate::{Konae, now_ms};

use super::store;

pub(super) const AUDIT_MAX_ROWS: i64 = 10_000;
pub(super) const AUDIT_PRUNE_INTERVAL: i64 = 128;
const AUDIT_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const AUDIT_TEXT_CHARACTERS: usize = 128;

pub(super) fn tool_call(
    state: &Konae,
    principal: &str,
    name: &str,
    arguments: &Value,
    transfer: Option<&Value>,
    result: &Result<Value>,
) {
    let record_block = arguments["offset"] == 0 || result.is_err();
    if let Some(transfer) = transfer {
        if name == "transfer_read" && transfer["exportData"] == true {
            if record_block {
                record_audit(
                    &state.data_root,
                    principal,
                    "package_download",
                    transfer["projectId"].as_str(),
                    transfer["component"].as_str(),
                    result.is_ok(),
                );
            }
            return;
        }
        if name == "transfer_write" && transfer["component"].is_string() && !record_block {
            return;
        }
    }

    let (target, detail): (Option<String>, Option<String>) = match name {
        "release_apply" => {
            let project = store(state).ok().and_then(|db| {
                db.query_row(
                    "SELECT project FROM plans WHERE id=?1",
                    [arguments["planId"].as_str().unwrap_or("")],
                    |r| r.get::<_, String>(0),
                )
                .ok()
            });
            let deployment = result
                .as_ref()
                .ok()
                .and_then(|receipt| receipt["id"].as_str())
                .map(|id| format!("deployment {id}"));
            (project, deployment)
        }
        "app_user_enter" => (
            arguments["projectId"].as_str().map(str::to_owned),
            Some(match result {
                Ok(entered) => format!(
                    "as {} ({})",
                    entered["email"].as_str().unwrap_or_default(),
                    entered["userId"].as_str().unwrap_or_default()
                ),
                Err(_) => format!(
                    "as {} (refused)",
                    arguments["userId"].as_str().unwrap_or_default()
                ),
            }),
        ),
        "project_import" => (
            arguments["projectId"].as_str().map(str::to_owned),
            Some(match result {
                Ok(done) if done["imported"] == true => format!(
                    "{} after backup {}",
                    done["replace"].as_str().unwrap_or_default(),
                    done["backup"]["id"].as_str().unwrap_or_default()
                ),
                Ok(_) => format!(
                    "{} waits for a schema confirmation",
                    arguments["replace"].as_str().unwrap_or_default()
                ),
                Err(_) => format!(
                    "{} refused",
                    arguments["replace"].as_str().unwrap_or_default()
                ),
            }),
        ),
        _ => (arguments["projectId"].as_str().map(str::to_owned), None),
    };
    record_audit(
        &state.data_root,
        principal,
        name,
        target.as_deref(),
        detail.as_deref(),
        result.is_ok(),
    );
}

pub(crate) fn runtime_sink(root: PathBuf) -> crate::runtime::AuditSink {
    Arc::new(move |principal: &str, name: &str, app: &str, ok: bool| {
        record_audit(&root, principal, name, Some(app), None, ok)
    })
}

fn record_audit(
    root: &Path,
    principal: &str,
    name: &str,
    target: Option<&str>,
    detail: Option<&str>,
    ok: bool,
) {
    let written = kernel::installation::database::open(root).and_then(|db| {
        let text = |value: &str| value.chars().take(AUDIT_TEXT_CHARACTERS).collect::<String>();
        db.execute(
            "INSERT INTO audit(at,actor,tool,target,ok,detail) VALUES(?1,?2,?3,?4,?5,?6)",
            params![now_ms(), text(principal), text(name), target.map(text), ok, detail.map(text)],
        )?;
        let id = db.last_insert_rowid();
        if id % AUDIT_PRUNE_INTERVAL == 0 {
            db.execute("DELETE FROM audit WHERE at<?1", [now_ms().saturating_sub(AUDIT_RETENTION_MS)])?;



            let actor = text(principal);
            let (low, high) = audit_partition(&actor);
            db.execute(
                "DELETE FROM audit WHERE actor>=?1 AND actor<?2 AND id<=(SELECT id FROM audit WHERE actor>=?1 AND actor<?2 ORDER BY id DESC LIMIT 1 OFFSET ?3)",
                params![low, high, AUDIT_MAX_ROWS],
            )?;
        }
        Ok(())
    });
    if let Err(error_value) = written {
        eprintln!("Could not write the audit row for {principal} {name}: {error_value}");
    }
}

pub(super) fn audit_partition(actor: &str) -> (String, String) {
    let prefix = actor
        .strip_prefix("runtime:")
        .and_then(|rest| rest.split_once(':'))
        .map(|(deployment, _)| format!("runtime:{deployment}:"))
        .unwrap_or_else(|| actor.to_owned());

    let high = if prefix.starts_with("runtime:") {
        format!("{};", &prefix[..prefix.len() - 1])
    } else {
        format!("{prefix}\u{1}")
    };
    (prefix, high)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use uuid::Uuid;

    use super::*;

    #[test]
    fn component_transfers_audit_each_first_block_and_each_refusal() {
        let root = std::env::temp_dir().join(format!("konae-audit-blocks-{}", Uuid::new_v4()));
        let state = Konae::for_test(kernel::AppState::for_test(&root));
        let result = Ok(json!({}));
        let refusal = Err(anyhow::anyhow!("The transfer was refused."));
        for (name, transfer) in [
            (
                "transfer_read",
                json!({"projectId":"draft","component":"database","exportData":true}),
            ),
            (
                "transfer_write",
                json!({"projectId":"draft","component":"database"}),
            ),
        ] {
            for (offset, outcome) in [
                (0, &result),
                (0, &result),
                (65536, &result),
                (65536, &refusal),
            ] {
                tool_call(
                    &state,
                    "owner:ana",
                    name,
                    &json!({"offset":offset}),
                    Some(&transfer),
                    outcome,
                );
            }
        }
        let db = store(&state).unwrap();
        let mut query = db
            .prepare("SELECT tool, target, detail, ok FROM audit ORDER BY id")
            .unwrap();
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            rows,
            vec![
                (
                    "package_download".into(),
                    Some("draft".into()),
                    Some("database".into()),
                    true
                ),
                (
                    "package_download".into(),
                    Some("draft".into()),
                    Some("database".into()),
                    true
                ),
                (
                    "package_download".into(),
                    Some("draft".into()),
                    Some("database".into()),
                    false
                ),
                ("transfer_write".into(), None, None, true),
                ("transfer_write".into(), None, None, true),
                ("transfer_write".into(), None, None, false),
            ]
        );
        drop(query);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }
}
