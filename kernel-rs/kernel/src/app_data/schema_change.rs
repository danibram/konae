use super::database::{MAX_SQLITE_VALUE_BYTES, quote_identifier as quote};
use super::{MAX_APP_DATABASE_BYTES, denied_function, limit_database_size};
use crate::{
    actions::{ActionProgram, SqlTokKind, WordRules, scan_tokens},
    notify,
    refusal::refuse,
};
use anyhow::Result;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loss {
    pub table: String,
    pub column: Option<String>,
    pub sentence: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub statements: Vec<String>,
    pub losses: Vec<Loss>,
    pub transformations: Option<Vec<Transformation>>,
    search_indexes_rebuilt: bool,
    transformation_confirmation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transformation {
    pub id: String,
    pub definition_sha256: String,
    pub before: String,
    pub after: String,
    pub statements: Vec<String>,
    pub max_rows: u64,
    pub affected_rows: u64,
    pub baseline_skipped: bool,
}

impl Change {
    pub fn confirmation(&self) -> Option<String> {
        (!self.losses.is_empty() || self.transformation_confirmation).then(|| {
            let mut scope = json!({
                "version": 1,
                "statements": self.statements,
                "losses": self.losses.iter().map(|loss| (&loss.table, &loss.column, &loss.sentence)).collect::<Vec<_>>(),
            });
            if let Some(transformations) = &self.transformations {
                scope["transformations"] = json!(transformations.iter().map(|item| (
                    &item.id, &item.definition_sha256, &item.before, &item.after,
                    &item.statements, item.max_rows, item.affected_rows, item.baseline_skipped
                )).collect::<Vec<_>>());
            }
            crate::digest(scope.to_string().as_bytes())
        })
    }

    fn check_confirmation(&self, mode: &Mode<'_>) -> Result<()> {
        let Mode::Apply(provided) = mode else {
            return Ok(());
        };
        let Some(expected) = self.confirmation() else {
            return Ok(());
        };
        if *provided == Some(expected.as_str()) {
            return Ok(());
        }
        let lead = match (self.transformations.is_some(), provided.is_some()) {
            (false, false) => "This schema change loses data.",
            (false, true) => "The schema change differs from the plan that was confirmed.",
            (true, false) => "The schema transformation writes existing data.",
            (true, true) => "The schema transformation differs from the plan that was confirmed.",
        };
        let details = self.losses.iter().map(|loss| loss.sentence.as_str()).collect::<Vec<_>>().join(" ");
        let details = if self.transformations.is_some() { String::new() } else { format!(" {details}") };
        anyhow::bail!(refuse(
            NEEDS_CONFIRMATION,
            format!("{lead}{details} Confirm the plan release_plan returns to apply it.")
        ));
    }

    pub(crate) fn changes_database(&self) -> bool {
        !self.statements.is_empty()
            || self.transformations.as_ref().is_some_and(|items| !items.is_empty())
            || self.search_indexes_rebuilt
    }

    pub fn to_json(&self) -> Value {
        let mut output = json!({
            "statements": self.statements,
            "losses": self.losses.iter().map(|loss| json!({"table": loss.table, "column": loss.column, "sentence": loss.sentence})).collect::<Vec<_>>(),
            "confirmation": self.confirmation(),
        });
        if self.search_indexes_rebuilt {
            output["searchIndexesRebuilt"] = json!(true);
        }
        if let Some(transformations) = &self.transformations {
            output["transformations"] = json!(
                transformations
                    .iter()
                    .map(|item| json!({
                        "id": item.id,
                        "definitionSha256": item.definition_sha256,
                        "before": item.before,
                        "after": item.after,
                        "statements": item.statements,
                        "maxRows": item.max_rows,
                        "affectedRows": item.affected_rows,
                        "baselineSkipped": item.baseline_skipped,
                    }))
                    .collect::<Vec<_>>()
            );
        }
        output
    }
}

pub enum Mode<'a> {
    Apply(Option<&'a str>),
    Plan,
}

const NEEDS_CONFIRMATION: &str = "schema.confirmation-required";
pub(crate) fn is_internal_table(name: &str) -> bool {
    crate::modules::is_reserved_name(name) || super::search::is_owned(name)
}

pub(crate) struct TargetSchema<'a> {
    pub(crate) definition: &'a str,
    pub(crate) actions: &'a ActionProgram,
    pub(crate) transforms: Option<&'a str>,
    pub(crate) search: &'a super::search::Search,
}

pub fn apply(path: &Path, schema: &str, program: &ActionProgram, mode: Mode<'_>) -> Result<Change> {
    apply_plain(path, schema, program, &super::search::Search::default(), mode)
}

fn apply_plain(
    path: &Path,
    schema: &str,
    program: &ActionProgram,
    search: &super::search::Search,
    mode: Mode<'_>,
) -> Result<Change> {
    if let Some(refusal) = crate::actions::sql_rules::schema_refusal(schema) {
        anyhow::bail!(refusal);
    }
    let scratch = Scratch::load(schema)?;
    search.check_actions(program)?;
    search.check_schema(&scratch.connection)?;
    let mut connection = Connection::open(path)?;
    configure_schema_change(&connection)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    connection.progress_handler(10_000, Some(move || std::time::Instant::now() > deadline))?;
    connection.execute_batch("PRAGMA foreign_keys=OFF")?;
    let transaction = connection.transaction()?;
    let search_indexes_rebuilt = detach_search_indexes(&transaction, search)?;
    transaction.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Function { function_name } if denied_function(function_name) => Authorization::Deny,
        AuthAction::CreateTrigger { .. } | AuthAction::CreateTempTrigger { .. } => Authorization::Deny,
        AuthAction::CreateView { .. } | AuthAction::CreateTempView { .. } => Authorization::Deny,
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
        _ => Authorization::Allow,
    }))?;
    let violations_before = foreign_key_violations(&transaction)?;
    let mut change = Change { search_indexes_rebuilt, ..Change::default() };
    derive(&transaction, &scratch, &mut change)?;
    if foreign_key_violations(&transaction)?
        .iter()
        .any(|(key, count)| *count > violations_before.get(key).copied().unwrap_or(0))
    {
        anyhow::bail!(
            "schema.sql changes a table so that rows no longer match a foreign key. Keep the referenced columns, or change the rows first."
        );
    }
    install_search_and_check_actions(&transaction, search, program)?;
    change.check_confirmation(&mode)?;
    transaction.commit()?;
    connection.execute_batch("PRAGMA foreign_keys=ON")?;
    Ok(change)
}

pub fn apply_with_transforms(
    path: &Path,
    schema: &str,
    program: &ActionProgram,
    document: Option<&str>,
    mode: Mode<'_>,
) -> Result<Change> {
    apply_target(
        path,
        TargetSchema {
            definition: schema,
            actions: program,
            transforms: document,
            search: &super::search::Search::default(),
        },
        mode,
    )
}

pub(crate) fn plan_copy(
    path: &Path,
    target: TargetSchema<'_>,
    prepare: impl FnOnce(&Path) -> Result<()>,
) -> Result<Change> {
    let result = prepare(path).and_then(|()| apply_target(path, target, Mode::Plan));
    for file in konae_backup::sqlite_files::paths(path) {
        let _ = std::fs::remove_file(file);
    }
    result
}

pub(crate) fn apply_target(path: &Path, target: TargetSchema<'_>, mode: Mode<'_>) -> Result<Change> {
    let TargetSchema { definition: schema, actions: program, transforms, search } = target;
    let Some(document) = transforms else {
        let connection = Connection::open(path)?;
        super::schema_transform::check_document_presence(&connection, false).map_err(anyhow::Error::new)?;
        drop(connection);
        return apply_plain(path, schema, program, search, mode);
    };
    anyhow::ensure!(
        crate::modules::has_migration("actions", "schema-transforms"),
        "The schema transformation migration is not registered."
    );
    let definition = super::schema_transform::parse(document).map_err(anyhow::Error::new)?;
    if definition.transitions.is_empty() {
        let mut connection = Connection::open(path)?;
        let transaction = connection.transaction()?;
        super::search::remove(&transaction)?;
        super::schema_transform::check_document_presence(&transaction, true).map_err(anyhow::Error::new)?;
        super::schema_transform::plan(&transaction, &definition).map_err(anyhow::Error::new)?;
        transaction.rollback()?;
        drop(connection);
        return apply_plain(path, schema, program, search, mode);
    }
    if let Some(refusal) = crate::actions::sql_rules::schema_refusal(schema) {
        anyhow::bail!(refusal);
    }
    search.check_actions(program)?;
    search.check_schema(&Scratch::connection(schema)?)?;
    let mut connection = Connection::open(path)?;
    configure_schema_change(&connection)?;
    connection.execute_batch("PRAGMA foreign_keys=ON")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let transaction = connection.transaction()?;
    transaction.progress_handler(10_000, Some(move || std::time::Instant::now() > deadline))?;
    let search_indexes_rebuilt = detach_search_indexes(&transaction, search)?;
    let (applied, transformation_confirmation) = if super::schema_transform::user_schema_is_empty(&transaction)?
        && super::schema_transform::load_history(&transaction).map_err(anyhow::Error::new)?.entries.is_empty()
    {
        (
            super::schema_transform::initialize_fresh_baseline(&transaction, &definition, schema)
                .map_err(anyhow::Error::new)?,
            false,
        )
    } else {
        let plan = super::schema_transform::plan(&transaction, &definition).map_err(anyhow::Error::new)?;
        (
            super::schema_transform::apply_in_transaction(&transaction, &plan, schema).map_err(anyhow::Error::new)?,
            plan.requires_confirmation,
        )
    };
    transaction.progress_handler(10_000, Some(move || std::time::Instant::now() > deadline))?;
    let change = Change {
        transformations: Some(
            applied
                .transitions
                .iter()
                .filter_map(|applied_transition| {
                    let transition =
                        definition.transitions.iter().find(|transition| transition.id == applied_transition.id)?;
                    Some(Transformation {
                        id: transition.id.clone(),
                        definition_sha256: applied_transition.definition_sha256.clone(),
                        before: transition.before.clone(),
                        after: transition.after.clone(),
                        statements: transition.statements.clone(),
                        max_rows: transition.max_rows,
                        affected_rows: applied_transition.affected_rows,
                        baseline_skipped: applied_transition.baseline_skipped,
                    })
                })
                .collect(),
        ),
        transformation_confirmation,
        search_indexes_rebuilt,
        ..Change::default()
    };
    let final_fingerprint = super::schema_transform::fingerprint(&transaction).map_err(anyhow::Error::new)?;
    anyhow::ensure!(
        final_fingerprint == super::schema_transform::fingerprint_schema(schema).map_err(anyhow::Error::new)?,
        "schema transformation chain did not produce schema.sql"
    );
    install_search_and_check_actions(&transaction, search, program)?;
    let violations: i64 =
        transaction.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))?;
    anyhow::ensure!(violations == 0, "schema transformations leave rows that do not match a foreign key.");
    let integrity = konae_backup::sqlite_files::integrity_check(&transaction)?;
    anyhow::ensure!(integrity == "ok", "schema transformations fail SQLite integrity_check: {integrity}");
    change.check_confirmation(&mode)?;
    match mode {
        Mode::Apply(_) => transaction.commit()?,
        Mode::Plan => transaction.rollback()?,
    }
    Ok(change)
}

fn detach_search_indexes(transaction: &rusqlite::Transaction<'_>, search: &super::search::Search) -> Result<bool> {
    let rebuild = super::search::has_indexes(transaction)? || search.active();
    super::search::remove(transaction)?;
    Ok(rebuild)
}

fn configure_schema_change(connection: &Connection) -> Result<()> {
    limit_database_size(connection, MAX_APP_DATABASE_BYTES)?;
    connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES)?;
    Ok(())
}

fn install_search_and_check_actions(
    transaction: &rusqlite::Transaction<'_>,
    search: &super::search::Search,
    program: &ActionProgram,
) -> Result<()> {
    transaction.authorizer::<fn(AuthContext<'_>) -> Authorization>(None)?;
    search.install(transaction)?;
    for (name, action) in program.actions.iter().filter(|(_, action)| action.kind != "signal") {
        crate::actions::search::check_schema(transaction, action, name)?;
        let statement = transaction
            .prepare(&action.statement)
            .map_err(|error| anyhow::anyhow!("action {name} does not match the deployed schema: {error}"))?;
        if action.kind == "mutation" && statement.column_count() > 0 {
            anyhow::bail!(
                "Action {name} cannot use RETURNING. Mutations return changes and lastInsertId; use a query to read rows."
            );
        }
        drop(statement);
        notify::check_columns(transaction, name, action)?;
        crate::documents::check_snapshot_columns(transaction, name, action)?;
    }
    crate::modules::check_pending_work(transaction)
}

fn derive(transaction: &Connection, scratch: &Scratch, change: &mut Change) -> Result<()> {
    let live = Schema::read(transaction)?;
    let before_tables = change.statements.len();
    for wanted in &scratch.schema.tables {
        match live.table(&wanted.name) {
            None => run(transaction, change, wanted.sql.clone())?,
            Some(current) if current.matches(wanted) => {}
            Some(current) => change_table(transaction, scratch, current, wanted, change)?,
        }
    }
    for current in &live.tables {
        if scratch.schema.table(&current.name).is_none() {
            let rows: i64 =
                transaction
                    .query_row(&format!("SELECT count(*) FROM {}", quote(&current.name)), [], |row| row.get(0))?;
            change.losses.push(Loss {
                table: current.name.clone(),
                column: None,
                sentence: format!("Drops table {} and its {}.", current.name, count(rows, "row")),
            });
            run(transaction, change, format!("DROP TABLE {}", quote(&current.name)))?;
        }
    }
    // Dropping or rebuilding a table also removes its indexes.
    let indexes =
        if change.statements.len() == before_tables { live.indexes } else { Schema::read(transaction)?.indexes };
    for current in &indexes {
        let wanted = scratch.schema.index(&current.name);
        if !wanted.is_some_and(|wanted| same_sql(&wanted.sql, &current.sql)) {
            run(transaction, change, format!("DROP INDEX {}", quote(&current.name)))?;
        }
    }
    for wanted in &scratch.schema.indexes {
        let kept = indexes
            .iter()
            .any(|current| current.name.eq_ignore_ascii_case(&wanted.name) && same_sql(&wanted.sql, &current.sql));
        if !kept {
            run(transaction, change, wanted.sql.clone())?;
        }
    }
    Ok(())
}

fn change_table(
    transaction: &Connection,
    scratch: &Scratch,
    current: &Table,
    wanted: &Table,
    change: &mut Change,
) -> Result<()> {
    let mut losses = Vec::new();
    for column in current.columns.iter().filter(|column| column.stored) {
        let target = wanted.stored_column(&column.name);
        if target.is_some_and(|target| target.declared.eq_ignore_ascii_case(&column.declared)) {
            continue;
        }
        let filled: i64 = transaction.query_row(
            &format!("SELECT count(*) FROM {} WHERE {} IS NOT NULL", quote(&current.name), quote(&column.name)),
            [],
            |row| row.get(0),
        )?;
        let sentence = match target {
            None => {
                format!("Drops column {}.{} and the {} it holds.", current.name, column.name, count(filled, "value"))
            }
            Some(target) => format!(
                "Changes column {}.{} from {} to {}, and SQLite converts its {} to the new type where it can.",
                current.name,
                column.name,
                type_name(&column.declared),
                type_name(&target.declared),
                count(filled, "value")
            ),
        };
        losses.push(Loss { table: current.name.clone(), column: Some(column.name.clone()), sentence });
    }
    if losses.is_empty() && add_columns(transaction, current, wanted, change)? {
        return Ok(());
    }
    change.losses.extend(losses);
    rebuild(transaction, scratch, current, wanted, change)
}

fn add_columns(transaction: &Connection, current: &Table, wanted: &Table, change: &mut Change) -> Result<bool> {
    let same_start = wanted.columns.len() > current.columns.len()
        && current.columns.iter().zip(&wanted.columns).all(|(a, b)| a.name.eq_ignore_ascii_case(&b.name));
    if !same_start {
        return Ok(false);
    }
    let mut statements = Vec::new();
    for column in &wanted.columns[current.columns.len()..] {
        let Some(definition) = column_definition(&wanted.sql, &column.name) else { return Ok(false) };
        statements.push(format!("ALTER TABLE {} ADD COLUMN {definition}", quote(&wanted.name)));
    }
    transaction.execute_batch("SAVEPOINT konae_add_columns")?;
    let added = statements.iter().try_for_each(|statement| transaction.execute_batch(statement)).is_ok()
        && Schema::read(transaction)?.table(&wanted.name).is_some_and(|table| table.matches(wanted));
    if added {
        transaction.execute_batch("RELEASE konae_add_columns")?;
        change.statements.extend(statements);
    } else {
        transaction.execute_batch("ROLLBACK TO konae_add_columns; RELEASE konae_add_columns")?;
    }
    Ok(added)
}

fn rebuild(
    transaction: &Connection,
    scratch: &Scratch,
    current: &Table,
    wanted: &Table,
    change: &mut Change,
) -> Result<()> {
    let mut temporary = format!("konae_new_{}", wanted.name);
    while Schema::read(transaction)?.table(&temporary).is_some() || scratch.schema.table(&temporary).is_some() {
        temporary.push('_');
    }
    let create = scratch.renamed(&wanted.name, &temporary)?;
    let copied = wanted
        .columns
        .iter()
        .filter(|column| column.stored)
        .filter(|column| current.stored_column(&column.name).is_some())
        .map(|column| quote(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    run(transaction, change, create)?;
    if !copied.is_empty() {
        let copy =
            format!("INSERT INTO {} ({copied}) SELECT {copied} FROM {}", quote(&temporary), quote(&current.name));
        transaction.execute_batch(&copy).map_err(|error| {
            anyhow::anyhow!("schema.sql cannot change table {} and keep its rows: {error}", wanted.name)
        })?;
        change.statements.push(copy);
    }
    let counter: Option<i64> = transaction
        .query_row("SELECT seq FROM sqlite_sequence WHERE name = ?1", [&current.name], |row| row.get(0))
        .optional()
        .unwrap_or(None);
    run(transaction, change, format!("DROP TABLE {}", quote(&current.name)))?;
    run(transaction, change, format!("ALTER TABLE {} RENAME TO {}", quote(&temporary), quote(&wanted.name)))?;
    if let Some(counter) = counter {
        transaction.execute(
            "UPDATE sqlite_sequence SET seq = ?1 WHERE name = ?2 AND seq < ?1",
            rusqlite::params![counter, wanted.name],
        )?;
    }
    Ok(())
}

fn run(transaction: &Connection, change: &mut Change, statement: String) -> Result<()> {
    transaction
        .execute_batch(&statement)
        .map_err(|error| anyhow::anyhow!("schema change failed at {statement}: {error}"))?;
    change.statements.push(statement);
    Ok(())
}

fn foreign_key_violations(connection: &Connection) -> Result<HashMap<(String, String), i64>> {
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    let mut counts = HashMap::new();
    while let Some(row) = rows.next()? {
        *counts.entry((row.get::<_, String>(0)?, row.get::<_, String>(2)?)).or_insert(0) += 1;
    }
    Ok(counts)
}

pub(crate) struct Scratch {
    connection: Connection,
    schema: Schema,
}

impl Scratch {
    fn load(schema: &str) -> Result<Self> {
        let connection = schema_connection(schema)?;
        let schema = Schema::read(&connection)?;
        Ok(Self { connection, schema })
    }

    pub(crate) fn connection(schema: &str) -> Result<Connection> {
        schema_connection(schema)
    }

    fn renamed(&self, name: &str, to: &str) -> Result<String> {
        self.connection.execute_batch("SAVEPOINT konae_rename")?;
        let renamed = self
            .connection
            .execute_batch(&format!("ALTER TABLE {} RENAME TO {}", quote(name), quote(to)))
            .map_err(anyhow::Error::from)
            .and_then(|()| {
                self.connection
                    .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name=?1", [to], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()?
                    .ok_or_else(|| anyhow::anyhow!("SQLite did not rename table {name}."))
            });
        self.connection.execute_batch("ROLLBACK TO konae_rename; RELEASE konae_rename")?;
        renamed
    }
}

fn schema_connection(schema: &str) -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES)?;
    connection.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::CreateTable { .. } | AuthAction::CreateIndex { .. } => Authorization::Allow,
        AuthAction::Function { function_name } if denied_function(function_name) => Authorization::Deny,
        AuthAction::Function { .. } => Authorization::Allow,
        AuthAction::Insert { table_name: "sqlite_master" } => Authorization::Allow,
        AuthAction::Update { table_name: "sqlite_master", .. } => Authorization::Allow,
        AuthAction::Read { .. } => Authorization::Allow,
        AuthAction::Reindex { .. } => Authorization::Allow,
        _ => Authorization::Deny,
    }))?;
    connection
        .execute_batch(schema)
        .map_err(|error| anyhow::anyhow!("schema may only create tables and indexes: {error}"))?;
    connection.execute_batch(schema).map_err(|error| {
        anyhow::anyhow!("schema.sql is not idempotent: it fails when it is run a second time. {error}")
    })?;
    connection.authorizer::<fn(AuthContext<'_>) -> Authorization>(None)?;
    let reserved: Option<String> = connection.query_row(
            &format!("SELECT name FROM sqlite_schema WHERE lower(name) IN ({}) OR lower(name) GLOB '__konae_fts_*' ORDER BY lower(name), name LIMIT 1", crate::modules::reserved_sql_names()),
            [], |row| row.get(0),
        ).optional()?;
    if let Some(name) = reserved {
        anyhow::bail!(refuse(
            "schema.statement-refused",
            format!("schema.sql cannot create the reserved name {name}.")
        ));
    }
    Ok(connection)
}

#[derive(Debug)]
struct Column {
    name: String,
    declared: String,
    stored: bool,
}

#[derive(Debug)]
struct Table {
    name: String,
    sql: String,
    columns: Vec<Column>,
}

impl Table {
    fn matches(&self, wanted: &Self) -> bool {
        self.columns.len() == wanted.columns.len()
            && self
                .columns
                .iter()
                .zip(&wanted.columns)
                .all(|(current, target)| current.name.eq_ignore_ascii_case(&target.name))
            && same_sql(&self.sql, &wanted.sql)
    }

    fn stored_column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|column| column.stored && column.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug)]
struct Index {
    name: String,
    sql: String,
}

#[derive(Debug, Default)]
struct Schema {
    tables: Vec<Table>,
    indexes: Vec<Index>,
}

impl Schema {
    fn read(connection: &Connection) -> Result<Self> {
        let mut schema = Schema::default();
        let entries = crate::query_rows(
            connection,
            &format!(
                "SELECT type, name, sql FROM sqlite_master WHERE type IN ('table','index') AND sql IS NOT NULL AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND lower(name) NOT IN ({0}) AND lower(tbl_name) NOT IN ({0}) AND lower(name) NOT GLOB '__konae_fts_*' AND lower(tbl_name) NOT GLOB '__konae_fts_*' ORDER BY rowid",
                crate::modules::reserved_sql_names()
            ),
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
        )?;
        for (kind, name, sql) in entries {
            if kind == "index" {
                schema.indexes.push(Index { name, sql });
                continue;
            }
            let columns = super::database::table_xinfo(connection, &name, |row| {
                let hidden: i64 = row.get(6)?;
                Ok(Column { name: row.get(1)?, declared: row.get(2)?, stored: !matches!(hidden, 2 | 3) })
            })?;
            schema.tables.push(Table { name, sql, columns });
        }
        Ok(schema)
    }

    fn table(&self, name: &str) -> Option<&Table> {
        self.tables.iter().find(|table| table.name.eq_ignore_ascii_case(name))
    }

    fn index(&self, name: &str) -> Option<&Index> {
        self.indexes.iter().find(|index| index.name.eq_ignore_ascii_case(name))
    }
}

fn count(n: i64, noun: &str) -> String {
    if n == 1 { format!("1 {noun}") } else { format!("{n} {noun}s") }
}

fn type_name(declared: &str) -> &str {
    if declared.is_empty() { "no type" } else { declared }
}

#[derive(Debug)]
struct Token {
    text: String,
    quote: Option<char>,
    start: usize,
    end: usize,
}

fn tokens(sql: &str) -> Vec<Token> {
    let chars: Vec<(usize, char)> = sql.char_indices().collect();
    let byte_offset = |index: usize| chars.get(index).map_or(sql.len(), |(offset, _)| *offset);
    scan_tokens(
        WordRules::Schema,
        chars.len(),
        |index| chars[index].1,
        |kind, text, _, span, _| {
            let quote = matches!(kind, SqlTokKind::String | SqlTokKind::Ident).then(|| chars[span.start].1);
            let text = if quote == Some('\'') { format!("'{text}'") } else { text.to_lowercase() };
            Token { text, quote, start: byte_offset(span.start), end: byte_offset(span.end) }
        },
    )
}

pub(crate) fn canonical_tokens(sql: &str) -> Vec<String> {
    let mut words: Vec<String> = tokens(sql).into_iter().map(|token| token.text).collect();
    remove_if_not_exists(&mut words);
    words
}

pub(crate) fn fingerprint_tokens(
    sql: &str,
    identifiers: &std::collections::HashSet<String>,
    defaults: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut words: Vec<String> = tokens(sql)
        .into_iter()
        .map(|token| {
            let raw = &sql[token.start..token.end];
            if token.quote == Some('"') && (defaults.contains(raw) || !identifiers.contains(&token.text)) {
                raw.to_owned()
            } else {
                token.text
            }
        })
        .collect();
    remove_if_not_exists(&mut words);
    words
}

fn remove_if_not_exists(words: &mut Vec<String>) {
    if let Some(at) = words.windows(3).take(4).position(|window| window == ["if", "not", "exists"]) {
        words.drain(at..at + 3);
    }
}

pub(crate) fn double_quoted_tokens(sql: &str) -> std::collections::HashSet<String> {
    tokens(sql)
        .into_iter()
        .filter(|token| token.quote == Some('"'))
        .map(|token| sql[token.start..token.end].to_owned())
        .collect()
}

fn same_sql(a: &str, b: &str) -> bool {
    canonical_tokens(a) == canonical_tokens(b)
}

fn column_definition(sql: &str, column: &str) -> Option<String> {
    let tokens = tokens(sql);
    let open = tokens.iter().position(|token| token.text == "(")?;
    let mut depth = 0;
    let mut start = open + 1;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        match token.text.as_str() {
            "(" => depth += 1,
            ")" | "," if depth == 1 => {
                if let Some(first) = tokens.get(start).filter(|first| first.text == column.to_lowercase()) {
                    if index > start {
                        return Some(sql[first.start..tokens[index - 1].end].to_owned());
                    }
                }
                if token.text == ")" {
                    return None;
                }
                start = index + 1;
            }
            ")" => depth -= 1,
            _ => {}
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionDefinition, ActionProgram};

    #[test]
    fn reserved_schema_names_match_the_gate() {
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../schema-reserved-cases.json")).unwrap();
        for case in cases {
            let error = schema_connection(case["schema"].as_str().unwrap()).unwrap_err();
            crate::refusal::assert_case::<()>(
                &case,
                Err(crate::refusal::of(&error).expect("coded schema refusal").clone()),
            );
        }
    }

    #[test]
    fn module_registry_owns_reserved_names_and_export_components() {
        let reserved = crate::modules::reserved_names();
        assert!(reserved.iter().any(|name| name == "__konae_schema_state"));
        assert!(reserved.iter().any(|name| name == "__konae_function_receipts"));
        assert!(reserved.iter().any(|name| name == "__konae_notify_intents"));
        assert!(reserved.iter().any(|name| name == "__konae_calls"));
        assert!(reserved.iter().any(|name| name == "__konae_documents"));
        assert_eq!(crate::modules::data_version("functions"), Some(1));
        assert!(crate::modules::has_migration("actions", "schema-transforms"));
        assert!(crate::modules::has_migration("functions", "function-receipts"));
        assert!(crate::modules::has_migration("actions", "notify-intents"));
        assert_eq!(crate::modules::data_version("documents"), Some(1));
        assert!(crate::modules::has_migration("documents", "documents-v1"));
        assert_eq!(crate::modules::data_version("calls"), Some(1));
        assert!(crate::modules::has_migration("calls", "calls-app-outbox"));
        let components = crate::package::component_names();
        for component in ["database", "identity", "files", "usage"] {
            assert!(components.iter().any(|name| name == component));
        }
    }

    #[test]
    fn schema_publication_keeps_registered_module_tables() {
        let (root, path) = database();
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(
            "CREATE TABLE __konae_schema_state(value TEXT); INSERT INTO __konae_schema_state VALUES('schema');\
             CREATE TABLE __konae_function_receipts(value TEXT); INSERT INTO __konae_function_receipts VALUES('receipt');",
        ).unwrap();
        drop(connection);
        apply(&path, "CREATE TABLE IF NOT EXISTS notes(value TEXT);", &program(&[]), Mode::Apply(None)).unwrap();
        let connection = Connection::open(&path).unwrap();
        assert_eq!(
            connection.query_row("SELECT value FROM __konae_schema_state", [], |row| row.get::<_, String>(0)).unwrap(),
            "schema"
        );
        assert_eq!(
            connection
                .query_row("SELECT value FROM __konae_function_receipts", [], |row| row.get::<_, String>(0))
                .unwrap(),
            "receipt"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    fn program(statements: &[(&str, &str)]) -> ActionProgram {
        let actions = statements
            .iter()
            .map(|(name, statement)| {
                let definition: ActionDefinition = serde_json::from_value(
                    json!({"kind": "query", "access": "anonymous", "statement": statement, "bindings": []}),
                )
                .unwrap();
                ((*name).to_owned(), definition)
            })
            .collect();
        ActionProgram { version: 1, actions }
    }

    fn database() -> (std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!("konae-schema-change-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("database.sqlite");
        crate::initialize_database(&path).unwrap();
        (root, path)
    }

    fn rows(path: &Path, sql: &str) -> Vec<Vec<String>> {
        let connection = Connection::open(path).unwrap();
        let mut statement = connection.prepare(sql).unwrap();
        let width = statement.column_count();
        statement
            .query_map([], |row| {
                (0..width).map(|i| row.get::<_, rusqlite::types::Value>(i).map(|v| format!("{v:?}"))).collect()
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    const TASKS: &str = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";

    fn seeded() -> (std::path::PathBuf, std::path::PathBuf) {
        let (root, path) = database();
        apply(&path, TASKS, &program(&[]), Mode::Apply(None)).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch("INSERT INTO tasks(title, done) VALUES ('first', 0), ('second', 1), ('third', 0);")
            .unwrap();
        (root, path)
    }

    #[test]
    fn deriving_indexes_after_a_rebuild_recreates_the_index_on_the_new_table() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(TASKS)?;
        db.execute_batch("INSERT INTO tasks(title) VALUES('keep')")?;
        let scratch = Scratch::load(&TASKS.replace("title TEXT NOT NULL", "title TEXT"))?;
        let tx = db.unchecked_transaction()?;
        let mut change = Change::default();
        derive(&tx, &scratch, &mut change)?;
        let title: String = tx.query_row("SELECT title FROM tasks INDEXED BY tasks_title", [], |row| row.get(0))?;
        assert_eq!(title, "keep");
        let mut second = Change::default();
        derive(&tx, &scratch, &mut second)?;
        assert_eq!(second, Change::default());
        Ok(())
    }

    #[test]
    #[ignore = "measures schema comparison inside a publication transaction"]
    fn bench_round5_schemadiff() -> Result<()> {
        for (case, tables, extra) in [
            ("single", 1, ""),
            ("unchanged", 100, ""),
            ("index", 100, "CREATE INDEX IF NOT EXISTS by_name ON t0(name);"),
            ("table", 100, "CREATE TABLE IF NOT EXISTS added(id INTEGER PRIMARY KEY);"),
        ] {
            let schema = (0..tables)
                .map(|i| format!("CREATE TABLE IF NOT EXISTS t{i}(id INTEGER PRIMARY KEY, name TEXT);"))
                .collect::<String>();
            let db = Connection::open_in_memory()?;
            db.execute_batch(&schema)?;
            let scratch = Scratch::load(&(schema + extra))?;
            let mut samples = Vec::new();
            for run in 0..36 {
                let tx = db.unchecked_transaction()?;
                let mut change = Change::default();
                let start = std::time::Instant::now();
                derive(&tx, &scratch, &mut change)?;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(change.statements.len(), usize::from(!extra.is_empty()));
                assert!(change.losses.is_empty());
                tx.rollback()?;
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("schemadiff case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }

    #[test]
    fn an_unchanged_schema_changes_nothing_and_a_second_pass_is_empty() {
        let (root, path) = seeded();
        assert_eq!(apply(&path, TASKS, &program(&[]), Mode::Apply(None)).unwrap(), Change::default());
        let respelled = "-- the tasks\ncreate table if not exists tasks (\n  \"id\" integer primary key,\n  title text not null,\n  done integer not null default 0\n);\ncreate index if not exists tasks_title on tasks (title);";
        assert_eq!(apply(&path, respelled, &program(&[]), Mode::Apply(None)).unwrap(), Change::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_new_table_column_and_index_apply_and_keep_every_row() {
        let (root, path) = seeded();
        let before = rows(&path, "SELECT id, title, done FROM tasks ORDER BY id");
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, note TEXT, priority INTEGER NOT NULL DEFAULT 2);
            CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);
            CREATE INDEX IF NOT EXISTS tasks_done ON tasks(done);
            CREATE TABLE IF NOT EXISTS tags (id INTEGER PRIMARY KEY, task_id INTEGER NOT NULL REFERENCES tasks(id), name TEXT NOT NULL);";
        let actions = program(&[("tasks.list", "SELECT id, title, note, priority FROM tasks LIMIT 50")]);
        let change = apply(&path, wanted, &actions, Mode::Apply(None)).unwrap();
        assert!(change.losses.is_empty(), "{change:?}");
        assert_eq!(change.confirmation(), None);
        assert_eq!(
            change.statements,
            vec![
                "ALTER TABLE \"tasks\" ADD COLUMN note TEXT".to_owned(),
                "ALTER TABLE \"tasks\" ADD COLUMN priority INTEGER NOT NULL DEFAULT 2".to_owned(),
                "CREATE TABLE tags (id INTEGER PRIMARY KEY, task_id INTEGER NOT NULL REFERENCES tasks(id), name TEXT NOT NULL)".to_owned(),
                "CREATE INDEX tasks_done ON tasks(done)".to_owned(),
            ]);
        assert_eq!(rows(&path, "SELECT id, title, done FROM tasks ORDER BY id"), before);
        assert_eq!(rows(&path, "SELECT DISTINCT priority FROM tasks"), vec![vec!["Integer(2)".to_owned()]]);
        assert_eq!(apply(&path, wanted, &actions, Mode::Apply(None)).unwrap(), Change::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_new_column_add_column_refuses_is_rebuilt_without_confirmation() {
        let (root, path) = seeded();
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, slug TEXT UNIQUE, created_at TEXT NOT NULL DEFAULT (datetime('now')));
            CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let change = apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap();
        assert!(change.losses.is_empty());
        assert!(change.statements.iter().any(|statement| statement.starts_with("INSERT INTO \"konae_new_tasks\" (\"id\", \"title\", \"done\")")), "{change:?}");
        assert_eq!(
            rows(&path, "SELECT count(*), count(created_at) FROM tasks"),
            vec![vec!["Integer(3)".to_owned(), "Integer(3)".to_owned()]]
        );
        assert_eq!(
            rows(&path, "SELECT name FROM sqlite_master WHERE type='index' AND sql IS NOT NULL"),
            vec![vec!["Text(\"tasks_title\")".to_owned()]]
        );
        assert_eq!(apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap(), Change::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_dropped_column_needs_the_confirmation_of_its_plan_and_keeps_every_other_column() {
        let (root, path) = seeded();
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let before = rows(&path, "SELECT id, title FROM tasks ORDER BY id");

        let refused = apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap_err();
        let refusal = crate::refusal::of(&refused).expect("a coded refusal");
        assert_eq!(refusal.code, NEEDS_CONFIRMATION);
        assert!(refusal.message.contains("Drops column tasks.done and the 3 values it holds."), "{refusal:?}");
        assert_eq!(
            rows(&path, "SELECT count(done) FROM tasks"),
            vec![vec!["Integer(3)".to_owned()]],
            "nothing changed"
        );

        let copy = root.join("copy.sqlite");
        Connection::open(&path).unwrap().execute("VACUUM INTO ?1", [copy.to_string_lossy().as_ref()]).unwrap();
        let plan = apply(&copy, wanted, &program(&[]), Mode::Plan).unwrap();
        let confirmation = plan.confirmation().expect("a change that loses data asks");
        assert_eq!(plan.to_json()["losses"][0]["column"], "done");

        assert!(
            crate::refusal::of(&apply(&path, wanted, &program(&[]), Mode::Apply(Some(&"0".repeat(64)))).unwrap_err())
                .is_some(),
            "a stale confirmation is refused"
        );
        let applied = apply(&path, wanted, &program(&[]), Mode::Apply(Some(&confirmation))).unwrap();
        assert_eq!(applied.statements, plan.statements);
        assert_eq!(rows(&path, "SELECT id, title FROM tasks ORDER BY id"), before);
        assert_eq!(
            rows(&path, "SELECT name FROM pragma_table_info('tasks')"),
            vec![vec!["Text(\"id\")".to_owned()], vec!["Text(\"title\")".to_owned()]]
        );
        assert_eq!(apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap(), Change::default());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_confirmation_refuses_new_values_that_were_not_in_the_reported_loss() {
        let (root, path) = seeded();
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let copy = root.join("before.sqlite");
        Connection::open(&path).unwrap().execute("VACUUM INTO ?1", [copy.to_string_lossy().as_ref()]).unwrap();
        let plan = apply(&copy, wanted, &program(&[]), Mode::Plan).unwrap();
        let confirmation = plan.confirmation().unwrap();

        Connection::open(&path)
            .unwrap()
            .execute("INSERT INTO tasks(title, done) VALUES ('Arrived after planning', 1)", [])
            .unwrap();
        let refused = apply(&path, wanted, &program(&[]), Mode::Apply(Some(&confirmation))).unwrap_err();
        let refusal = crate::refusal::of(&refused).unwrap();
        assert_eq!(refusal.code, NEEDS_CONFIRMATION);
        assert!(refusal.message.contains("4 values"), "{refusal:?}");
        assert_eq!(rows(&path, "SELECT count(done) FROM tasks"), vec![vec!["Integer(4)".to_owned()]]);

        let updated_copy = root.join("after.sqlite");
        Connection::open(&path).unwrap().execute("VACUUM INTO ?1", [updated_copy.to_string_lossy().as_ref()]).unwrap();
        let updated = apply(&updated_copy, wanted, &program(&[]), Mode::Plan).unwrap();
        assert_eq!(plan.statements, updated.statements);
        assert_ne!(plan.confirmation(), updated.confirmation());
        apply(&path, wanted, &program(&[]), Mode::Apply(updated.confirmation().as_deref())).unwrap();
        assert_eq!(rows(&path, "SELECT count(*) FROM tasks"), vec![vec!["Integer(4)".to_owned()]]);
        let _ = std::fs::remove_dir_all(root);
    }

    fn transform_document(before: &str, after: &str, statements: &[&str]) -> String {
        serde_json::json!({
            "version": 1,
            "transitions": [{
                "id": "add-note",
                "predecessor": null,
                "before": super::super::schema_transform::fingerprint_schema(before).unwrap(),
                "after": super::super::schema_transform::fingerprint_schema(after).unwrap(),
                "maxRows": 10,
                "statements": statements
            }]
        })
        .to_string()
    }

    #[test]
    fn transformations_plan_actual_rows_and_bind_confirmation_to_them() {
        let (_root, path) = seeded();
        let before = TASKS;
        let after = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, note TEXT); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let document = transform_document(
            before,
            after,
            &["ALTER TABLE tasks ADD COLUMN note TEXT", "UPDATE tasks SET note='checked'"],
        );
        let plan = apply_with_transforms(&path, after, &program(&[]), Some(&document), Mode::Plan).unwrap();
        assert_eq!(plan.to_json()["transformations"][0]["affectedRows"], 3);
        assert_eq!(plan.to_json()["transformations"][0]["baselineSkipped"], false);
        let confirmation = plan.confirmation().unwrap();
        assert!(
            apply_with_transforms(&path, after, &program(&[]), Some(&document), Mode::Apply(Some("stale"))).is_err()
        );
        assert!(
            crate::table_columns(&Connection::open(&path).unwrap(), "tasks")
                .unwrap()
                .iter()
                .all(|column| column["name"] != "note")
        );
        apply_with_transforms(&path, after, &program(&[]), Some(&document), Mode::Apply(Some(&confirmation))).unwrap();
        assert_eq!(rows(&path, "SELECT note FROM tasks ORDER BY id"), vec![vec![String::from("Text(\"checked\")")]; 3]);
        assert_eq!(
            super::super::schema_transform::load_history(&Connection::open(&path).unwrap()).unwrap().entries.len(),
            1
        );
        let empty = serde_json::json!({"version": 1, "transitions": []}).to_string();
        assert!(apply_with_transforms(&path, after, &program(&[]), Some(&empty), Mode::Apply(None)).is_err());
        assert_eq!(
            super::super::schema_transform::load_history(&Connection::open(&path).unwrap()).unwrap().entries.len(),
            1
        );
    }

    #[test]
    fn transformations_roll_back_when_actions_do_not_match_final_schema() {
        let (_root, path) = seeded();
        let after = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, note TEXT); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let document = transform_document(TASKS, after, &["ALTER TABLE tasks ADD COLUMN note TEXT"]);
        let invalid_actions = program(&[("tasks.read", "SELECT absent FROM tasks LIMIT 10")]);
        assert!(apply_with_transforms(&path, after, &invalid_actions, Some(&document), Mode::Apply(None)).is_err());
        let connection = Connection::open(&path).unwrap();
        assert!(crate::table_columns(&connection, "tasks").unwrap().iter().all(|column| column["name"] != "note"));
        assert!(super::super::schema_transform::load_history(&connection).unwrap().entries.is_empty());
        assert_eq!(
            rows(&path, "SELECT title FROM tasks ORDER BY id"),
            vec![
                vec![String::from("Text(\"first\")")],
                vec![String::from("Text(\"second\")")],
                vec![String::from("Text(\"third\")")]
            ]
        );
    }

    #[test]
    fn pending_work_checks_the_candidate_before_plan_or_apply_can_finish() {
        let after = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, completed INTEGER NOT NULL DEFAULT 0); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let document = transform_document(TASKS, after, &["ALTER TABLE tasks RENAME COLUMN done TO completed"]);
        for transforms in [None, Some(document.as_str())] {
            let (_root, path) = seeded();
            let connection = Connection::open(&path).unwrap();
            crate::calls::install_outbox(&connection).unwrap();
            assert_eq!(
                super::super::schema_transform::fingerprint(&connection).unwrap(),
                super::super::schema_transform::fingerprint_schema(TASKS).unwrap()
            );
            let continuation = serde_json::json!({"action":"tasks.finish", "definition": {
                "kind":"mutation", "access":"anonymous", "bindings":[],
                "statement":"UPDATE tasks SET done=1 WHERE id=1" }})
            .to_string();
            connection.execute(
                "INSERT INTO __konae_calls (id,deployment,action,continuation,input,state,next_attempt_at,created_at,updated_at) VALUES ('queued','app','remote',?1,'{}','pending',0,0,0)",
                [continuation],
            ).unwrap();
            for mode in [Mode::Plan, Mode::Apply(None)] {
                let error = apply_with_transforms(&path, after, &program(&[]), transforms, mode).unwrap_err();
                assert_eq!(crate::refusal::of(&error).unwrap().code, "schema.pending-work");
                assert!(
                    crate::table_columns(&connection, "tasks").unwrap().iter().any(|column| column["name"] == "done")
                );
                assert_eq!(
                    connection.query_row("SELECT count(*) FROM tasks", [], |row| row.get::<_, i64>(0)).unwrap(),
                    3
                );
            }
            connection.execute("UPDATE __konae_calls SET state='delivered',then_state='done'", []).unwrap();
            apply_with_transforms(&path, after, &program(&[]), transforms, Mode::Plan).unwrap();
            assert_eq!(connection.query_row("SELECT count(*) FROM sqlite_schema WHERE type='index' AND tbl_name='__konae_calls' AND sql IS NOT NULL", [], |row| row.get::<_, i64>(0)).unwrap(), 2);
        }
    }

    #[test]
    fn transformations_keep_foreign_key_cascades_and_count_them_for_the_bound() {
        let (_root, path) = database();
        let schema = "CREATE TABLE IF NOT EXISTS parents(id INTEGER PRIMARY KEY); CREATE TABLE IF NOT EXISTS children(id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parents(id) ON UPDATE CASCADE);";
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE parents(id INTEGER PRIMARY KEY); CREATE TABLE children(id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parents(id) ON UPDATE CASCADE); INSERT INTO parents VALUES(1); INSERT INTO children VALUES(1,1),(2,1),(3,1);").unwrap();
        let fingerprint = super::super::schema_transform::fingerprint(&db).unwrap();
        drop(db);
        let document = serde_json::json!({
            "version": 1,
            "transitions": [{
                "id": "move-parent",
                "predecessor": null,
                "before": fingerprint,
                "after": super::super::schema_transform::fingerprint_schema(schema).unwrap(),
                "maxRows": 4,
                "statements": ["UPDATE parents SET id=2 WHERE id=1"] }] })
        .to_string();
        let plan = apply_with_transforms(&path, schema, &program(&[]), Some(&document), Mode::Plan).unwrap();
        assert_eq!(plan.to_json()["transformations"][0]["affectedRows"], 4);
        let confirmation = plan.confirmation().unwrap();
        apply_with_transforms(&path, schema, &program(&[]), Some(&document), Mode::Apply(Some(&confirmation))).unwrap();
        let db = Connection::open(&path).unwrap();
        let parent_id: i64 = db.query_row("SELECT parent_id FROM children WHERE id=1", [], |row| row.get(0)).unwrap();
        assert_eq!(parent_id, 2);
        assert_eq!(
            db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get::<_, i64>(0)).unwrap(),
            0
        );
    }

    #[test]
    fn a_fresh_database_marks_every_transformation_as_baseline_skipped() {
        let (_root, path) = database();
        let schema = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL);";
        let document = serde_json::json!({
            "version": 1,
            "transitions": [{
                "id": "v4",
                "predecessor": null,
                "before": format!("sha256:{}", "0".repeat(64)),
                "after": super::super::schema_transform::fingerprint_schema(schema).unwrap(),
                "maxRows": 10,
                "statements": ["CREATE TABLE tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL)"] }] })
        .to_string();
        let change = apply_with_transforms(&path, schema, &program(&[]), Some(&document), Mode::Apply(None)).unwrap();
        assert_eq!(change.to_json()["transformations"][0]["baselineSkipped"], true);
        assert_eq!(change.to_json()["transformations"][0]["affectedRows"], 0);
        let history = super::super::schema_transform::load_history(&Connection::open(&path).unwrap()).unwrap();
        assert_eq!(history.entries.len(), 1);
        assert!(history.entries[0].baseline_skipped);
    }

    #[test]
    fn a_non_ascii_case_change_in_a_column_requires_confirmation() {
        let (root, path) = database();
        let old = r#"CREATE TABLE IF NOT EXISTS notes(id INT, "É" TEXT);"#;
        let wanted = r#"CREATE TABLE IF NOT EXISTS notes(id INT, "é" TEXT);"#;
        apply(&path, old, &program(&[]), Mode::Apply(None)).unwrap();
        Connection::open(&path).unwrap().execute("INSERT INTO notes VALUES(1, 'kept')", []).unwrap();
        let error = apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap_err();
        assert_eq!(crate::refusal::of(&error).unwrap().code, NEEDS_CONFIRMATION);
        assert!(error.to_string().contains("Drops column notes.É and the 1 value it holds."));
        assert_eq!(rows(&path, r#"SELECT "É" FROM notes"#), vec![vec![r#"Text("kept")"#.to_owned()]]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_dropped_table_and_a_retyped_column_say_what_they_lose() {
        let (root, path) = seeded();
        let with_notes = format!("{TASKS} CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, body TEXT);");
        apply(&path, &with_notes, &program(&[]), Mode::Apply(None)).unwrap();
        Connection::open(&path).unwrap().execute_batch("INSERT INTO notes(body) VALUES ('a'), ('b');").unwrap();
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done TEXT NOT NULL DEFAULT '0'); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let error = apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap_err().to_string();
        assert!(error.contains("Changes column tasks.done from INTEGER to TEXT, and SQLite converts its 3 values to the new type where it can."), "{error}");
        assert!(error.contains("Drops table notes and its 2 rows."), "{error}");
        let plan = apply(&path, wanted, &program(&[]), Mode::Plan).unwrap();
        assert!(plan.statements.contains(&"DROP TABLE \"notes\"".to_owned()));
        assert_eq!(
            rows(&path, "SELECT typeof(done), count(*) FROM tasks GROUP BY 1"),
            vec![vec!["Text(\"text\")".to_owned(), "Integer(3)".to_owned()]]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_rebuild_keeps_foreign_keys_and_refuses_to_break_them() {
        let (root, path) = database();
        let schema = "CREATE TABLE IF NOT EXISTS lists (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, list_id INTEGER NOT NULL REFERENCES lists(id), label TEXT);";
        apply(&path, schema, &program(&[]), Mode::Apply(None)).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch("INSERT INTO lists VALUES (1, 'home'); INSERT INTO items VALUES (1, 1, 'milk');")
            .unwrap();
        let reordered = "CREATE TABLE IF NOT EXISTS lists (name TEXT NOT NULL, id INTEGER PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, list_id INTEGER NOT NULL REFERENCES lists(id), label TEXT);";
        apply(&path, reordered, &program(&[]), Mode::Apply(None)).unwrap();
        assert_eq!(rows(&path, "SELECT count(*) FROM pragma_foreign_key_check"), vec![vec!["Integer(0)".to_owned()]]);
        assert_eq!(rows(&path, "SELECT name FROM lists"), vec![vec!["Text(\"home\")".to_owned()]]);
        let broken = "CREATE TABLE IF NOT EXISTS lists (name TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS items (id INTEGER PRIMARY KEY, list_id INTEGER NOT NULL REFERENCES lists(id), label TEXT);";
        let plan = apply(&path, broken, &program(&[]), Mode::Plan);
        assert!(plan.is_err(), "{plan:?}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_rebuild_that_cannot_keep_its_rows_changes_nothing() {
        let (root, path) = seeded();
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0, owner TEXT NOT NULL); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title);";
        let error = format!("{:#}", apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap_err());
        assert!(error.contains("cannot change table tasks and keep its rows"), "{error}");
        assert_eq!(rows(&path, "SELECT count(*) FROM tasks"), vec![vec!["Integer(3)".to_owned()]]);
        assert_eq!(rows(&path, "SELECT count(*) FROM pragma_table_info('tasks')"), vec![vec!["Integer(3)".to_owned()]]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_dropped_or_changed_index_applies_without_confirmation() {
        let (root, path) = seeded();
        let wanted = "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0); CREATE INDEX IF NOT EXISTS tasks_title ON tasks(title, done);";
        let change = apply(&path, wanted, &program(&[]), Mode::Apply(None)).unwrap();
        assert_eq!(
            change.statements,
            vec!["DROP INDEX \"tasks_title\"".to_owned(), "CREATE INDEX tasks_title ON tasks(title, done)".to_owned()]
        );
        let change = apply(&path, "CREATE TABLE IF NOT EXISTS tasks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL DEFAULT 0);", &program(&[]), Mode::Apply(None)).unwrap();
        assert_eq!(change.statements, vec!["DROP INDEX \"tasks_title\"".to_owned()]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_rebuilt_autoincrement_table_never_hands_out_a_deleted_id_again() {
        let (root, path) = database();
        apply(
            &path,
            "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT, extra TEXT);",
            &program(&[]),
            Mode::Apply(None),
        )
        .unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch("INSERT INTO notes(body) VALUES ('a'), ('b'), ('c'); DELETE FROM notes WHERE id = 3;")
            .unwrap();
        let wanted = "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY AUTOINCREMENT, body TEXT);";
        let plan = apply(&path, wanted, &program(&[]), Mode::Plan).unwrap();
        assert_eq!(plan.losses.len(), 1);
        Connection::open(&path).unwrap().execute("INSERT INTO notes(body) VALUES ('d')", []).unwrap();
        assert_eq!(rows(&path, "SELECT max(id) FROM notes"), vec![vec!["Integer(4)".to_owned()]]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_schema_that_fails_its_second_run_is_refused_as_the_gate_refuses_it() {
        let (root, path) = database();
        let error = apply(&path, "CREATE TABLE notes (id INTEGER PRIMARY KEY);", &program(&[]), Mode::Apply(None))
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("schema.sql is not idempotent: it fails when it is run a second time."), "{error}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_schema_change_cases_answer_as_written() {
        let file: Value = serde_json::from_str(include_str!("../schema-change-cases.json")).unwrap();
        for case in file["cases"].as_array().unwrap() {
            let (root, path) = database();
            apply(&path, case["live"].as_str().unwrap(), &program(&[]), Mode::Apply(None)).unwrap();
            Connection::open(&path).unwrap().execute_batch(case["rows"].as_str().unwrap()).unwrap();
            let schema = case["schema"].as_str().unwrap();
            let confirmation = match case["confirmation"].as_str() {
                Some("plan") => {
                    let copy = root.join("copy.sqlite");
                    Connection::open(&path)
                        .unwrap()
                        .execute("VACUUM INTO ?1", [copy.to_string_lossy().as_ref()])
                        .unwrap();
                    apply(&copy, schema, &program(&[]), Mode::Plan).unwrap().confirmation()
                }
                other => other.map(str::to_owned),
            };
            let outcome = apply(&path, schema, &program(&[]), Mode::Apply(confirmation.as_deref())).map_err(|error| {
                crate::refusal::of(&error).cloned().unwrap_or_else(|| panic!("{}: {error}", case["case"]))
            });
            crate::refusal::assert_case(case, outcome);
            let _ = std::fs::remove_dir_all(root);
        }
    }

    #[test]
    fn column_definitions_come_back_as_written() {
        let sql = "CREATE TABLE t (\n  a INTEGER PRIMARY KEY, -- key\n  \"b c\" TEXT CHECK (length(\"b c\") > 0),\n  d TEXT DEFAULT 'x,y',\n  UNIQUE (a, d)\n)";
        assert_eq!(column_definition(sql, "b c").as_deref(), Some("\"b c\" TEXT CHECK (length(\"b c\") > 0)"));
        assert_eq!(column_definition(sql, "d").as_deref(), Some("d TEXT DEFAULT 'x,y'"));
        assert!(same_sql("CREATE TABLE IF NOT EXISTS t(a)", "create table [T] ( \"a\" )"));
        assert!(!same_sql("CREATE TABLE t(a TEXT DEFAULT 'X')", "CREATE TABLE t(a TEXT DEFAULT 'x')"));
    }
}
