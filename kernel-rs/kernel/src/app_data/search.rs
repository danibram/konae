use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    ActionProgram,
    refusal::{Refusal, refuse},
};

pub(crate) const FILE: &str = "search.json";
pub(crate) const MANIFEST: &str = "search";
pub(crate) const PREFIX: &str = "__konae_fts_";

#[derive(Clone, Debug, Default)]
pub(crate) struct Search {
    indexes: BTreeMap<String, Index>,
    enabled: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    table: String,
    key: String,
    columns: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declaration {
    version: Value,
    indexes: BTreeMap<String, Index>,
}

fn invalid(message: impl Into<String>) -> Refusal {
    refuse("search.invalid", message)
}

fn identifier(value: &str) -> bool {
    let mut bytes = value.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z'))
        && value.len() <= 48
        && bytes.all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

pub(crate) fn is_owned(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with(PREFIX)
}

fn table_name(index: &str) -> String {
    format!("{PREFIX}{index}")
}

impl Search {
    pub(crate) fn parse(source: Option<&str>, enabled: bool) -> Result<Self, Refusal> {
        let Some(source) = source else {
            return Ok(Self::default());
        };
        if source.len() > 65_536 {
            return Err(invalid("search.json exceeds 65536 bytes."));
        }
        let declaration: Declaration = serde_json::from_str::<Value>(source)
            .and_then(serde_json::from_value)
            .map_err(|_| invalid("search.json must declare version 1 and an indexes object of tables, keys and columns."))?;
        if declaration.version.as_f64() != Some(1.0) {
            return Err(invalid(
                "search.json must declare version 1 and an indexes object of tables, keys and columns.",
            ));
        }
        if declaration.indexes.len() > 32 {
            return Err(invalid("search.json may declare at most 32 indexes."));
        }
        let mut tables = BTreeSet::new();
        for (name, index) in &declaration.indexes {
            if !identifier(name)
                || name.contains("__")
                || !identifier(&index.table)
                || !identifier(&index.key)
                || index.columns.is_empty()
                || index.columns.len() > 16
                || index.columns.iter().any(|column| {
                    !identifier(column) || matches!(column.as_str(), "rowid" | "rank")
                })
                || index.columns.iter().collect::<BTreeSet<_>>().len() != index.columns.len()
            {
                return Err(invalid(format!(
                    "Search index {name} must name a table, an integer key and 1 to 16 distinct columns using lowercase SQL identifiers."
                )));
            }
            if !tables.insert(&index.table) {
                return Err(invalid(format!(
                    "search.json declares more than one index for table {}.",
                    index.table
                )));
            }
            if ["config", "content", "data", "docsize", "idx"]
                .iter()
                .any(|suffix| name.ends_with(&format!("_{suffix}")))
            {
                return Err(invalid(format!(
                    "Search index {name} uses a reserved suffix."
                )));
            }
        }
        Ok(Self {
            indexes: declaration.indexes,
            enabled,
        })
    }

    pub(crate) fn published(deployment: &crate::Deployment) -> Result<Self, Refusal> {
        Self::from_manifest(
            &deployment.manifest,
            crate::modules::is_on(&deployment.modules, "search"),
        )
    }

    pub(crate) fn from_manifest(manifest: &Value, enabled: bool) -> Result<Self, Refusal> {
        Self::parse(
            manifest.get(MANIFEST).map(Value::to_string).as_deref(),
            enabled,
        )
    }

    pub(crate) fn check_actions(&self, program: &ActionProgram) -> Result<(), Refusal> {
        let mut names: Vec<_> = program.actions.keys().collect();
        names.sort();
        for name in names {
            for object in references(&program.actions[name].statement) {
                if !self.indexes.contains_key(&object[PREFIX.len()..]) {
                    return Err(invalid(format!(
                        "Action {name} names search index {}, which search.json does not declare.",
                        &object[PREFIX.len()..]
                    )));
                }
                if !self.enabled {
                    return Err(crate::modules::require_on(&BTreeMap::new(), "search").unwrap_err());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_schema(&self, db: &Connection) -> Result<()> {
        for (name, index) in &self.indexes {
            index.check_schema(db, name)?;
        }
        Ok(())
    }

    pub(crate) fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub(crate) fn active(&self) -> bool {
        self.enabled && !self.indexes.is_empty()
    }

    pub(crate) fn matches_database(&self, path: &std::path::Path) -> Result<bool> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        if !self.active() {
            return Ok(!has_indexes(&db)?);
        }
        let count: usize = db.query_row(
            "SELECT count(*) FROM pragma_table_list WHERE schema='main' AND type='virtual' AND lower(name) GLOB '__konae_fts_*'",
            [], |row| row.get(0),
        )?;
        if count != self.indexes.len() {
            return Ok(false);
        }
        for (name, index) in &self.indexes {
            if !matches_definitions(&db, &index.definitions(name))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn discard_declared_indexes(&self, path: &std::path::Path) -> Result<()> {
        let mut db = Connection::open(path)?;
        let transaction = db.transaction()?;
        for (name, index) in &self.indexes {
            if matches_definitions(&transaction, &index.definitions(name))? {
                drop_index(&transaction, &table_name(name))?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn install(&self, db: &Connection) -> Result<()> {
        self.check_schema(db)?;
        if self.enabled {
            for (name, index) in &self.indexes {
                for (_, definition) in index.definitions(name) {
                    db.execute_batch(&definition)?;
                }
                let object = quote(&table_name(name));
                db.execute_batch(&format!("INSERT INTO {object}({object}) VALUES('rebuild')"))?;
            }
        }
        Ok(())
    }
}

impl Index {
    fn check_schema(&self, db: &Connection, name: &str) -> Result<()> {
        let primary_key: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1 COLLATE NOCASE AND type='table' AND wr=0)
             AND EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name=?2 COLLATE NOCASE AND upper(type)='INTEGER' AND pk=1)
             AND NOT EXISTS(SELECT 1 FROM pragma_index_list(?1) WHERE origin='pk')",
            params![self.table, self.key],
            |row| row.get(0),
        )?;
        if !primary_key {
            return Err(invalid(format!(
                "Search index {name} needs {}.{} to be an INTEGER PRIMARY KEY in a rowid table.",
                self.table, self.key
            ))
            .into());
        }
        for column in &self.columns {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_xinfo(?1) WHERE name=?2 COLLATE NOCASE AND hidden=0)",
                params![self.table, column], |row| row.get(0),
            )?;
            if !exists {
                return Err(invalid(format!(
                    "Search index {name} names missing column {}.{column}.",
                    self.table
                ))
                .into());
            }
        }
        Ok(())
    }

    fn definitions(&self, name: &str) -> [(String, String); 4] {
        let index = table_name(name);
        let table = &self.table;
        let key = &self.key;
        let columns = self
            .columns
            .iter()
            .map(|column| quote(column))
            .collect::<Vec<_>>()
            .join(", ");
        let values = |record| {
            self.columns
                .iter()
                .map(|column| format!("{record}.{}", quote(column)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let new_values = values("new");
        let old_values = values("old");
        let insert = format!(
            r#"INSERT INTO "{index}"(rowid, {columns}) VALUES(new."{key}", {new_values});"#
        );
        let delete = format!(
            r#"INSERT INTO "{index}"("{index}", rowid, {columns}) VALUES('delete', old."{key}", {old_values});"#
        );
        let trigger = |event: &str, body: &str| {
            let name = format!("{index}__{event}");
            let definition = format!(
                r#"CREATE TRIGGER "{name}" AFTER {} ON "{table}" BEGIN {body} END"#,
                event.to_ascii_uppercase()
            );
            (name, definition)
        };
        [
            (
                index.clone(),
                format!(
                    r#"CREATE VIRTUAL TABLE "{index}" USING fts5({columns}, content='{table}', content_rowid='{key}', tokenize='unicode61 remove_diacritics 2')"#
                ),
            ),
            trigger("insert", &insert),
            trigger("delete", &delete),
            trigger("update", &format!("{delete} {insert}")),
        ]
    }
}

fn quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

pub(crate) fn references(sql: &str) -> BTreeSet<String> {
    use crate::SqlTokKind;
    let tokens = crate::actions::sql_tokens(sql);
    let mut from = BTreeSet::new();
    let mut names = BTreeSet::new();
    for (at, token) in tokens.iter().enumerate() {
        if token.is_any(&["FROM", "JOIN"]) {
            from.insert(token.depth);
        } else if token.is_any(&[
            "SELECT",
            "WHERE",
            "GROUP",
            "HAVING",
            "ORDER",
            "LIMIT",
            "RETURNING",
            "UNION",
            "INTERSECT",
            "EXCEPT",
        ]) {
            from.remove(&token.depth);
        }
        let previous = at.checked_sub(1).and_then(|index| tokens.get(index));
        let relation = previous.is_some_and(|previous| {
            previous.is_any(&["FROM", "JOIN", "UPDATE", "INTO", "TABLE"])
                || previous.is_symbol(".")
                || previous.is_symbol(",") && from.contains(&token.depth)
                || previous.is_any(&["ROLLBACK", "ABORT", "FAIL", "IGNORE", "REPLACE"])
                    && at
                        .checked_sub(2)
                        .and_then(|index| tokens.get(index))
                        .is_some_and(|token| token.is_word("OR"))
        });
        if (matches!(token.kind, SqlTokKind::Ident | SqlTokKind::Word)
            || token.kind == SqlTokKind::String && relation)
            && is_owned(&token.text)
        {
            names.insert(token.text.to_ascii_lowercase());
        }
    }
    names
}

pub(crate) fn check_statement(name: &str, action: &crate::ActionDefinition) -> Result<(), Refusal> {
    if references(&action.statement).into_iter().any(|object| {
        let index = &object[PREFIX.len()..];
        action.kind != "query"
            || !identifier(index)
            || index.contains("__")
            || ["config", "content", "data", "docsize", "idx"]
                .iter()
                .any(|suffix| index.ends_with(&format!("_{suffix}")))
    }) {
        return Err(invalid(format!(
            "Action {name} can only read a declared search index from a query."
        )));
    }
    Ok(())
}

pub(crate) fn used(actions: &str) -> bool {
    serde_json::from_str::<ActionProgram>(actions).is_ok_and(|program| {
        program
            .actions
            .values()
            .any(|action| !references(&action.statement).is_empty())
    })
}

pub(crate) fn pin(manifest: &mut Value, source: Option<&str>) -> Result<()> {
    if let Some(source) = source {
        manifest[MANIFEST] = serde_json::from_str(source)?;
    } else if let Some(object) = manifest.as_object_mut() {
        object.remove(MANIFEST);
    }
    Ok(())
}

fn matches_definitions(db: &Connection, objects: &[(String, String)]) -> Result<bool> {
    for (name, expected) in objects {
        let stored: Option<String> = db
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name=?1 COLLATE NOCASE",
                [name],
                |row| row.get(0),
            )
            .optional()?;
        if stored.as_deref() != Some(expected) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn drop_index(db: &Connection, name: &str) -> Result<()> {
    for event in ["insert", "delete", "update"] {
        db.execute_batch(&format!(
            "DROP TRIGGER IF EXISTS {}",
            quote(&format!("{name}__{event}"))
        ))?;
    }
    db.execute_batch(&format!("DROP TABLE {}", quote(name)))?;
    Ok(())
}

pub(crate) fn remove(db: &Connection) -> Result<()> {
    let mut statement = db.prepare("SELECT name FROM pragma_table_list WHERE schema='main' AND type='virtual' AND lower(name) GLOB '__konae_fts_*'")?;
    let indexes = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    for name in indexes {
        drop_index(db, &name)?;
    }
    Ok(())
}

pub(crate) fn has_indexes(db: &Connection) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE name GLOB '__konae_fts_*' LIMIT 1",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) fn restore_projection(
    path: &std::path::Path,
    deployment: &crate::Deployment,
) -> Result<()> {
    synchronize(path, &Search::published(deployment)?)
}

pub(crate) fn discard_exported_projection(path: &std::path::Path) -> Result<()> {
    let snapshot = Connection::open(path)?;
    if has_indexes(&snapshot)? {
        remove(&snapshot)?;
        snapshot.execute_batch("VACUUM")?;
    }
    Ok(())
}

pub(crate) fn permits_trigger_step(name: &str, action: rusqlite::hooks::AuthAction<'_>) -> bool {
    use rusqlite::hooks::AuthAction;
    let Some((index, event)) = name.rsplit_once("__") else {
        return false;
    };
    let Some(suffix) = index.strip_prefix(PREFIX) else {
        return false;
    };
    if !identifier(suffix) || !matches!(event, "insert" | "delete" | "update") {
        return false;
    }
    match action {
        AuthAction::Read { table_name, .. } => !super::schema_change::is_internal_table(table_name),
        AuthAction::Insert { table_name } => table_name == index,
        _ => false,
    }
}

pub(crate) fn synchronize(path: &std::path::Path, search: &Search) -> Result<()> {
    if !path.is_file() {
        return Ok(());
    }
    let mut db = crate::app_recovery::open_read_write(path)?;
    if search.matches_database(path)? {
        return Ok(());
    }
    let transaction = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    remove(&transaction)?;
    crate::app_data::limit_database_size(&transaction, crate::app_data::MAX_APP_DATABASE_BYTES)?;
    search.install(&transaction)?;
    transaction.commit()?;
    crate::app_db::forget(path);
    Ok(())
}

pub(crate) fn configure(db: &Connection) -> rusqlite::Result<()> {
    db.pragma_update(None, "recursive_triggers", true)?;
    db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_declarations_and_text_literals_follow_the_editor() {
        let declaration = r#"{"version":0,"version":1,"indexes":{"notes":{"table":"notes","key":"id","columns":["title"]}}}"#;
        assert!(Search::parse(Some(declaration), true).unwrap().active());
        assert!(references("UPDATE notes SET title='__konae_fts_notes'").is_empty());
        assert_eq!(
            references("SELECT id FROM notes, '__konae_fts_notes' LIMIT 20"),
            BTreeSet::from(["__konae_fts_notes".into()])
        );
    }

    #[test]
    fn search_declaration_refusals_match_the_gate() -> Result<()> {
        let cases: Vec<Value> = serde_json::from_str(include_str!("../search-index-cases.json"))?;
        for case in cases {
            let db = Connection::open_in_memory()?;
            db.execute_batch(case["schema"].as_str().unwrap())?;
            let search = Search::parse(Some(&case["search"].to_string()), true)?;
            let error = search.check_schema(&db).unwrap_err();
            crate::refusal::assert_case::<()>(
                &case,
                Err(crate::refusal::of(&error).unwrap().clone()),
            );
        }
        Ok(())
    }
}
