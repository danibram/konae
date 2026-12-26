use rusqlite::Connection;
use serde_json::Value;

use crate::{
    ActionDefinition,
    refusal::{Refusal, refuse},
};

pub const MAX_SUBJECT_CHARS: usize = 120;
pub const MAX_BODY_CHARS: usize = 2000;
const MAX_CHANGES_COLUMNS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recipient {
    Owner,
    Actor,
    Column(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Part {
    Text(String),
    Input(String),
    ActorId,
    KernelNow,
    Changes,
    ChangesCount,
}

#[derive(Debug)]
pub struct Declaration {
    pub to: Recipient,
    pub(super) changes: Vec<String>,
    pub(super) subject: Vec<Part>,
    pub(super) body: Vec<Part>,
}

impl Declaration {
    pub fn returning(&self) -> Vec<String> {
        let mut columns = self.changes.clone();
        if let Recipient::Column(column) = &self.to {
            if !columns.contains(column) {
                columns.push(column.clone());
            }
        }
        columns
    }
}

fn is_column_name(value: &str) -> bool {
    let mut chars = value.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && value.len() <= 64
}

pub fn declaration(name: &str, action: &ActionDefinition) -> Result<Option<Declaration>, Refusal> {
    let Some(value) = action.notify.as_ref() else {
        return Ok(None);
    };
    if action.kind == "query" {
        return Err(refuse(
            "notify.not-mutation",
            format!("Action {name} is a query, so it cannot declare notify. Declare it on a mutation.")));
    }
    if action.kind != "mutation" {
        return Err(refuse(
            "notify.not-mutation",
            format!("Action {name} is a signal action, so it cannot declare notify. Declare it on a mutation.")));
    }
    let has_input = |key: &str| {
        action.bindings.iter().any(|binding| binding.source == "input" && binding.key.as_deref() == Some(key)) };
    parse_declaration(name, value, has_input).map(Some)
}

pub(super) fn saved_declaration(name: &str, value: &Value) -> Result<Declaration, Refusal> {
    parse_declaration(name, value, |_| true)
}

fn parse_declaration(
    name: &str,
    value: &Value,
    has_input: impl Fn(&str) -> bool,
) -> Result<Declaration, Refusal> {
    let record = value
        .as_object()
        .filter(|record| record.keys().all(|key| matches!(key.as_str(), "to" | "subject" | "body" | "changes")))
        .filter(|record| record.get("subject").is_some_and(Value::is_string) && record.get("body").is_some_and(Value::is_string))
        .ok_or_else(|| refuse("notify.invalid", format!(
            r#"Action {name} has an invalid notify declaration. Give "to", "subject", "body" and, to list changed rows, "changes", and nothing else."#
        )))?;
    let column = record
        .get("to")
        .and_then(Value::as_object)
        .filter(|to| to.len() == 1)
.and_then(|to| to.get("column")).and_then(Value::as_str).filter(|column| is_column_name(column));
    let to = match (record.get("to").and_then(Value::as_str), column) {
        (Some("owner"), _) => Recipient::Owner,
        (Some("actor"), _) => Recipient::Actor,
        (None, Some(column)) => Recipient::Column(column.to_owned()),
        _ => {
            return Err(refuse(
                "notify.recipient-invalid",
                format!(
                    r#"Action {name} has an invalid notify recipient. Use "owner", "actor" or {{"column": "<name>"}} for a column of account IDs."#
                ),
            ));
        }
    };
    let changes = match record.get("changes") {
        None => Vec::new(),
        Some(value) => {
            let columns: Option<Vec<String>> = value
                .as_array()
                .filter(|list| (1..=MAX_CHANGES_COLUMNS).contains(&list.len()))
                .and_then(|list| {
                    list.iter()
                        .map(|item| {
                            item.as_str().filter(|c| is_column_name(c)).map(str::to_owned) }).collect() });
            match columns {
                Some(columns)
                    if columns
                        .iter()
                        .enumerate()
                        .all(|(index, column)| !columns[..index].contains(column)) =>
                {
                    columns
                }
                _ => {
                    return Err(refuse(
                        "notify.changes-invalid",
                        format!(
                            "Action {name} has an invalid notify changes list. Name 1 to 8 columns of the changed table, each once, in letters, digits and underscores."
                        ),
                    ));
                }
            }
        }
    };
    let subject = record["subject"].as_str().unwrap_or_default();
    if subject.trim().is_empty()
        || subject.chars().count() > MAX_SUBJECT_CHARS
        || subject.chars().any(is_control)
    {
        return Err(refuse(
            "notify.subject-invalid",
            format!("Action {name} has an invalid notify subject. Use 1 to 120 characters on one line.")));
    }
    let body = record["body"].as_str().unwrap_or_default();
    if body.trim().is_empty()
        || body.chars().count() > MAX_BODY_CHARS
        || body.chars().any(|c| c != '\n' && is_control(c))
    {
        return Err(refuse(
            "notify.body-invalid",
            format!(
                "Action {name} has an invalid notify body. Use 1 to 2000 characters, with line breaks and no other control characters."
            ),
        ));
    }
    let subject = parts(name, "subject", subject, &has_input)?;
    let body = parts(name, "body", body, &has_input)?;
    if subject.contains(&Part::Changes) {
        return Err(refuse(
            "notify.changes-in-subject",
            format!(
                "Action {name} puts {{changes}} in its notify subject. Put {{changes}} in the body, and {{changes.count}} in the subject."
            ),
        ));
    }
    if body.contains(&Part::Changes) && changes.is_empty() {
        return Err(refuse(
            "notify.changes-undeclared",
            format!(
                r#"Action {name} uses {{changes}} in its notify body without a changes list. Name the columns to show in notify "changes"."#
            ),
        ));
    }
    Ok(Declaration {
        to,
        changes,
        subject,
        body,
    })
}

fn is_control(c: char) -> bool {
    (c as u32) < 0x20 || c as u32 == 0x7f
}

fn parts(
    name: &str,
    field: &str,
    template: &str,
    has_input: &impl Fn(&str) -> bool,
) -> Result<Vec<Part>, Refusal> {
    let mut parts = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        if open > 0 {
            parts.push(Part::Text(rest[..open].to_owned()));
        }
        let Some(close) = rest[open..].find('}') else {
            return Err(refuse(
                "notify.placeholder-unclosed",
                format!(
                    r#"Action {name} has an unclosed placeholder in its notify {field}. Close it with "}}"."#
                ),
            ));
        };
        let token = &rest[open + 1..open + close];
        let part = match token.strip_prefix("input.") {
            Some(key) if has_input(key) => Part::Input(key.to_owned()),
            _ if token == "actor.id" => Part::ActorId,
            _ if token == "kernel.now" => Part::KernelNow,
            _ if token == "changes" => Part::Changes,
            _ if token == "changes.count" => Part::ChangesCount,
            _ => {
                return Err(refuse(
                    "notify.placeholder-unknown",
                    format!(
                        "Action {name} names an unknown placeholder {{{token}}} in its notify {field}. Use {{input.<key>}} for one of its input bindings, {{actor.id}}, {{kernel.now}}, {{changes}} or {{changes.count}}."
                    ),
                ));
            }
        };
        parts.push(part);
        rest = &rest[open + close + 1..];
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest.to_owned()));
    }
    Ok(parts)
}

pub fn with_returning(statement: &str, columns: &[String]) -> String {
    let mut body = statement;
    if statement.contains(';')
        && let Some(end) = crate::sql_tokens(statement).iter().find(|token| token.is_symbol(";"))
    {
        // SQL token offsets count characters, including those in quoted strings.
        if let Some((offset, _)) = statement.char_indices().nth(end.start) {
            body = &statement[..offset];
        }
    }
    let body = body.trim_end();
    let mut sql = String::with_capacity(body.len() + 11 + columns.iter().map(|name| name.len() + 4).sum::<usize>());
    sql.push_str(body);
    sql.push_str("\nRETURNING ");
    for (index, column) in columns.iter().enumerate() {
        if index != 0 {
            sql.push_str(", ");
        }
        sql.push('[');
        sql.push_str(column);
        sql.push(']');
    }
    sql
}

pub fn returning(name: &str, action: &ActionDefinition) -> Vec<String> {
    match declaration(name, action) {
        Ok(Some(declared)) => declared.returning(),
        _ => Vec::new(),
    }
}

pub fn check_columns(
    connection: &Connection,
    name: &str,
    action: &ActionDefinition,
) -> Result<(), Refusal> {
    let columns = returning(name, action);
    if columns.is_empty() {
        return Ok(());
    }
    let returns = connection
        .prepare(&with_returning(&action.statement, &columns))
        .is_ok_and(|statement| statement.column_count() == columns.len());
    if returns {
        Ok(())
    } else {
        Err(refuse(
            "notify.column-unknown",
            format!(
                "Action {name} names a notify column its statement cannot return. Name columns of the table the statement changes."
            ),
        ))
    }
}

#[cfg(test)]
mod returning_tests {
    use super::*;

    #[test]
    fn returning_keeps_quoted_semicolons_and_unicode_before_the_terminator() {
        let columns = ["title".to_owned(), "owner".to_owned()];
        for (statement, expected) in [
            ("UPDATE t SET title='café'  ", "UPDATE t SET title='café'"),
            ("UPDATE t SET title='雪;山' ; -- done", "UPDATE t SET title='雪;山'"),
            ("UPDATE t SET title='it''s;ready' /* ; */;", "UPDATE t SET title='it''s;ready' /* ; */"),
            ("UPDATE t SET [a;b]=?1 -- tail;", "UPDATE t SET [a;b]=?1 -- tail;"),
            ("UPDATE t SET title='🚀' -- ;\nWHERE id=?1;", "UPDATE t SET title='🚀' -- ;\nWHERE id=?1"),
        ] {
            assert_eq!(with_returning(statement, &columns), format!("{expected}\nRETURNING [title], [owner]"));
        }
    }

    #[test]
    #[ignore]
    fn bench_round7_returning() {
        let columns: Vec<_> = ["title", "owner", "status", "due", "id", "team", "zone", "tag"]
            .into_iter().map(str::to_owned).collect();
        let plain = "UPDATE tasks SET status=?1 WHERE id=?2 AND owner=?3";
        let quoted = "UPDATE tasks SET title='La reunión; mañana' WHERE id=?1";
        for (case, statement, body, count) in [
            ("plain", plain.to_owned(), plain, 1),
            ("multiple", plain.to_owned(), plain, 8),
            ("terminated", format!("{plain};"), plain, 1),
            ("quoted", format!("{quoted}; -- done"), quoted, 1),
        ] {
            let returned = &columns[..count];
            let expected = format!("{body}\nRETURNING [{}]", returned.join("], ["));
            let mut samples = Vec::new();
            for run in 0..36 {
                let start = std::time::Instant::now();
                for _ in 0..100 {
                    let result = with_returning(std::hint::black_box(&statement), returned);
                    std::hint::black_box(result);
                }
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(with_returning(&statement, returned), expected);
                if run >= 5 {
                    samples.push((elapsed + 50) / 100);
                }
            }
            samples.sort_unstable();
            eprintln!("returning case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
    }
}
