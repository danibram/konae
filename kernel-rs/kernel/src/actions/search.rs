use std::{
    collections::{BTreeSet, VecDeque},
    ffi::c_void,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use konae_backup::database_log::ReadRevision;
use rusqlite::{
    Connection, ffi, params_from_iter,
    types::{ToSqlOutput, Value, ValueRef},
};
use serde::Deserialize;

use super::{ActionDefinition, SqlTokKind, sql_tokens};
use crate::refusal::{Refusal, refuse};

const MAX_ROWS: usize = 50_000;
const MAX_TEXT_BYTES: usize = 8 * 1024 * 1024;
const MAX_INDEX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TERMS_BYTES: usize = 1024;
const MAX_INDEXES_RETAINED: usize = 8;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Search {
    table: String,
    columns: Vec<String>,
    input: String,
}

fn identifier(text: &str) -> bool {
    text.len() <= 63
        && text
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

pub(super) fn declared(action: &ActionDefinition) -> bool {
    action
        .extra
        .get("search")
        .is_some_and(|value| !value.is_null())
}

pub(super) fn read(
    action: &ActionDefinition,
    name: &str,
) -> Result<Option<(Search, usize)>, Refusal> {
    let Some(value) = action.extra.get("search").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let invalid = || {
        refuse(
            "search.declaration",
            format!(
                "Action {name} search must name an app table, one to eight distinct text columns, and one non-null string input binding."
            ),
        )
    };
    let search: Search = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    if !identifier(&search.table)
        || search.table.starts_with("sqlite_")
        || !(1..=8).contains(&search.columns.len())
        || search.columns.iter().any(|column| !identifier(column))
        || search.columns.iter().collect::<BTreeSet<_>>().len() != search.columns.len()
    {
        return Err(invalid());
    }
    let mut bindings = action.bindings.iter().enumerate().filter(|(_, binding)| {
        binding.source == "input" && binding.key.as_ref() == Some(&search.input)
    });
    let (index, binding) = bindings.next().ok_or_else(invalid)?;
    if bindings.next().is_some()
        || binding.nullable
        || binding.value_type.as_deref() != Some("string")
    {
        return Err(invalid());
    }
    let position = index + 1;
    if !matches_predicate(&action.statement, position) {
        return Err(refuse(
            "search.predicate",
            format!(
                "Action {name} must use numbered bindings and use search input ?{position} once in id IN (SELECT value FROM json_each(?{position}))."
            ),
        ));
    }
    Ok(Some((search, index)))
}

fn matches_predicate(statement: &str, position: usize) -> bool {
    let tokens = sql_tokens(statement);
    let binding = position.to_string();
    let expected = [
        "id",
        "in",
        "(",
        "select",
        "value",
        "from",
        "json_each",
        "(",
        "?",
        &binding,
        ")",
        ")",
    ];
    let mut matches = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.kind != SqlTokKind::Symbol {
            continue;
        }
        let next = tokens.get(index + 1);
        if [":", "@", "$"].contains(&token.text.as_str())
            && next.is_some_and(|next| next.kind == SqlTokKind::Word)
        {
            return false;
        }
        if !token.is_symbol("?") {
            continue;
        }
        let Some(number) = next.filter(|number| {
            number.kind == SqlTokKind::Symbol
                && number.start == token.start + 1
                && number
                    .text
                    .bytes()
                    .next()
                    .is_some_and(|byte| matches!(byte, b'1'..=b'9'))
                && number.text.bytes().all(|byte| byte.is_ascii_digit())
        }) else {
            return false;
        };
        if number.text != binding {
            continue;
        }
        let Some(predicate) = index
            .checked_sub(8)
            .and_then(|start| tokens.get(start..start + expected.len()))
        else {
            return false;
        };
        if !predicate.iter().zip(expected).all(|(actual, part)| {
            actual.kind != SqlTokKind::String && actual.text.eq_ignore_ascii_case(part)
        }) {
            return false;
        }
        matches += 1;
    }
    matches == 1
}

pub(crate) fn check_schema(db: &Connection, action: &ActionDefinition, name: &str) -> Result<()> {
    let Some((search, _)) = read(action, name)? else {
        return Ok(());
    };
    let table: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema = 'main' AND type = 'table' AND name = ?1 COLLATE NOCASE)",
        [&search.table], |row| row.get(0),
    )?;
    let mut statement = db.prepare("SELECT name, type, pk FROM pragma_table_info(?1)")?;
    let columns = statement
        .query_map([&search.table], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let primary_key = columns
        .iter()
        .filter(|(_, _, pk)| *pk != 0)
        .collect::<Vec<_>>();
    if !table
        || !matches!(primary_key.as_slice(), [(key, kind, _)] if key.eq_ignore_ascii_case("id") && kind.eq_ignore_ascii_case("INTEGER"))
        || search.columns.iter().any(|column| {
            !columns.iter().any(|(name, kind, _)| {
                name.eq_ignore_ascii_case(column) && kind.eq_ignore_ascii_case("TEXT")
            })
        })
    {
        return Err(refuse("search.schema", format!("Action {name} search requires table {} with id as its INTEGER primary key and TEXT columns {}.", search.table, search.columns.join(", "))).into());
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
enum Revision {
    Connection {
        other_connections: i64,
        this_connection: u64,
    },
    Protected(ReadRevision),
}

struct CachedIndex {
    revision: Revision,
    search: Search,
    index: Connection,
}

type IndexSlot = Arc<Mutex<Option<CachedIndex>>>;

static INDEXES: Mutex<VecDeque<(uuid::Uuid, IndexSlot)>> = Mutex::new(VecDeque::new());

fn cache_slot(generation: uuid::Uuid) -> IndexSlot {
    let mut indexes = INDEXES.lock().unwrap_or_else(|error| error.into_inner());
    let entry = indexes
        .iter()
        .position(|(id, _)| *id == generation)
        .and_then(|position| indexes.remove(position))
        .unwrap_or_else(|| (generation, Arc::default()));
    let index = entry.1.clone();
    indexes.push_back(entry);
    if indexes.len() > MAX_INDEXES_RETAINED {
        indexes.pop_front();
    }
    index
}

unsafe extern "C" fn drop_connection_key(pointer: *mut c_void) {
    // SQLite passes back the boxed key when it drops the connection's client data.
    let key = unsafe { Box::from_raw(pointer.cast::<uuid::Uuid>()) };
    INDEXES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .retain(|(id, _)| id != key.as_ref());
}

fn connection_key(connection: &Connection) -> Result<uuid::Uuid> {
    // SQLite owns the pointer once registered. Only this function writes this
    // slot, and Connection is !Sync. Copy the key while the connection is alive.
    let db = unsafe { connection.handle() };
    let name = c"konae.actions.search";
    let mut pointer = unsafe { ffi::sqlite3_get_clientdata(db, name.as_ptr()) };
    if pointer.is_null() {
        pointer = Box::into_raw(Box::new(uuid::Uuid::new_v4())).cast();
        let status = unsafe {
            ffi::sqlite3_set_clientdata(db, name.as_ptr(), pointer, Some(drop_connection_key))
        };
        if status != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(ffi::Error::new(status), None).into());
        }
    }
    Ok(unsafe { *pointer.cast::<uuid::Uuid>() })
}

pub(super) fn query<T>(
    source: &Connection,
    search: Search,
    input: usize,
    mut params: Vec<Value>,
    run: impl FnOnce(&Connection, Vec<Value>) -> Result<T>,
) -> Result<T> {
    let phrase = search_phrase(&params, input)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    if !source.is_autocommit() {
        let index = build_index(source, &search, deadline)?;
        params[input] = Value::Text(matching_ids(&index, &phrase, deadline)?);
        return run(source, params);
    }

    let snapshot = source.unchecked_transaction()?;
    // Reading data_version pins the snapshot used by the index and the Action.
    let revision = Revision::Connection {
        other_connections: snapshot.query_row("PRAGMA main.data_version", [], |row| row.get(0))?,
        this_connection: snapshot.total_changes(),
    };
    {
        let index = cache_slot(connection_key(source)?);
        let mut cache = index.lock().unwrap_or_else(|error| error.into_inner());
        params[input] = Value::Text(cached_matches(
            &mut cache, &snapshot, search, revision, &phrase, deadline,
        )?);
    }
    let answer = run(&snapshot, params)?;
    snapshot.commit()?;
    Ok(answer)
}

pub(super) fn query_protected<T>(
    source: &crate::app_recovery::ProtectedConnection,
    search: Search,
    input: usize,
    mut params: Vec<Value>,
    run: impl FnOnce(&Connection, Vec<Value>) -> Result<T>,
) -> Result<T> {
    // The protected connection holds its local read guard through the Action.
    let Some((generation, revision)) = source.read_revision()? else {
        return query(source, search, input, params, run);
    };
    let phrase = search_phrase(&params, input)?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let index = cache_slot(generation);
    {
        let mut cache = index.lock().unwrap_or_else(|error| error.into_inner());
        params[input] = Value::Text(cached_matches(
            &mut cache,
            source,
            search,
            Revision::Protected(revision),
            &phrase,
            deadline,
        )?);
    }
    run(source, params)
}

fn search_phrase(params: &[Value], input: usize) -> Result<String> {
    let Some(Value::Text(terms)) = params.get(input) else {
        anyhow::bail!("Search needs a string input.");
    };
    ensure!(
        terms.len() <= MAX_TERMS_BYTES,
        "Search exceeds 1024 UTF-8 bytes."
    );
    Ok(format!("\"{}\"", terms.replace('"', "\"\"")))
}

fn cached_matches(
    cache: &mut Option<CachedIndex>,
    source: &Connection,
    search: Search,
    revision: Revision,
    phrase: &str,
    deadline: Instant,
) -> Result<String> {
    ensure!(
        Instant::now() <= deadline,
        "Search index exceeded its time limit."
    );
    if let Some(entry) = cache.as_ref().filter(|entry| {
        entry.revision == revision
            && entry.search.table == search.table
            && entry.search.columns == search.columns
    }) {
        return matching_ids(&entry.index, phrase, deadline);
    }
    *cache = None;
    let index = build_index(source, &search, deadline)?;
    let matches = matching_ids(&index, phrase, deadline)?;
    *cache = Some(CachedIndex {
        revision,
        search,
        index,
    });
    Ok(matches)
}
fn build_index(source: &Connection, search: &Search, deadline: Instant) -> Result<Connection> {
    let index = Connection::open_in_memory()?;
    crate::limit_database_size(&index, MAX_INDEX_BYTES)?;
    index.progress_handler(1_000, Some(move || Instant::now() > deadline))?;
    let fields = (0..search.columns.len())
        .map(|index| format!("text{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    index.execute_batch(&format!(
        "CREATE VIRTUAL TABLE documents USING fts5({fields}, content=''); BEGIN"
    ))?;
    {
        let selected = search
            .columns
            .iter()
            .map(|name| format!("CASE WHEN typeof(\"{name}\") = 'text' THEN \"{name}\" END"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut rows = source.prepare(&format!(
            "SELECT id, {selected} FROM main.\"{}\" WHERE typeof(id) = 'integer'",
            search.table
        ))?;
        let mut rows = rows.query([])?;
        let bindings = vec!["?"; search.columns.len() + 1].join(", ");
        let mut insert = index.prepare(&format!(
            "INSERT INTO documents(rowid, {fields}) VALUES({bindings})"
        ))?;
        let mut count = 0;
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            count += 1;
            let values = (0..=search.columns.len())
                .map(|index| row.get_ref(index))
                .collect::<rusqlite::Result<Vec<_>>>()?;
            bytes += values
                .iter()
                .map(|value| match value {
                    ValueRef::Text(text) => text.len(),
                    _ => 0,
                })
                .sum::<usize>();
            ensure!(
                count <= MAX_ROWS && bytes <= MAX_TEXT_BYTES,
                "Search index exceeds 50000 rows or 8 MiB of text."
            );
            ensure!(
                Instant::now() <= deadline,
                "Search index exceeded its time limit."
            );
            insert.execute(params_from_iter(
                values.into_iter().map(ToSqlOutput::Borrowed),
            ))?;
        }
    }
    index.execute_batch("COMMIT")?;
    Ok(index)
}

fn matching_ids(index: &Connection, phrase: &str, deadline: Instant) -> Result<String> {
    index.progress_handler(1_000, Some(move || Instant::now() > deadline))?;
    let mut statement =
        index.prepare_cached("SELECT rowid FROM documents WHERE documents MATCH ?1")?;
    let ids = statement
        .query_map([phrase], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(serde_json::to_string(&ids)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn query_as(
        connection: &Connection,
        action: &ActionDefinition,
        actor: &str,
        terms: &str,
    ) -> Vec<i64> {
        let params =
            crate::resolve_bindings(action, &json!({ "terms": terms }), Some(actor)).unwrap();
        crate::run_query_on_connection(connection, action, params)
            .unwrap()
            .iter()
            .map(|row| row["id"].as_i64().unwrap())
            .collect()
    }

    fn notes_action() -> ActionDefinition {
        serde_json::from_value(json!({
            "kind": "query", "access": "authenticated",
            "search": { "table": "notes", "columns": ["title", "body"], "input": "terms" },
            "bindings": [{"source": "actor", "field": "id"}, {"source": "input", "key": "terms", "type": "string"}],
            "statement": "SELECT id FROM notes WHERE owner_id=?1 AND id IN (SELECT value FROM json_each(?2)) ORDER BY id LIMIT 20"
        })).unwrap()
    }

    fn notes(db: &Connection) -> Result<()> {
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE notes(id INTEGER PRIMARY KEY, owner_id TEXT, title TEXT, body TEXT);
             INSERT INTO notes VALUES(1, 'alice', 'Spring', 'Apple tree'), (2, 'bob', 'Private', 'Apple pie');",
        )?;
        Ok(())
    }

    #[test]
    fn search_respects_the_actor_refreshes_the_index_and_rebuilds_after_reopen() {
        let root = std::env::temp_dir().join(format!("konae-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("notes.sqlite");
        let copied = root.join("copied.sqlite");
        let source = Connection::open(&path).unwrap();
        notes(&source).unwrap();
        crate::restrict_database(&source).unwrap();
        let action = notes_action();
        crate::validate_action("notes.search", &action).unwrap();
        assert!(crate::resolve_bindings(&action, &json!({ "terms": "Apple" }), None).is_err());
        assert_eq!(query_as(&source, &action, "alice", "apple"), [1]);
        assert!(
            source
                .prepare("SELECT * FROM documents_data LIMIT 1")
                .is_err()
        );
        assert!(
            source
                .execute_batch("CREATE VIRTUAL TABLE unmanaged USING fts5(body)")
                .is_err()
        );
        {
            let slot = cache_slot(connection_key(&source).unwrap());
            let cache = slot.lock().unwrap();
            cache
                .as_ref()
                .unwrap()
                .index
                .execute_batch("PRAGMA user_version = 1")
                .unwrap();
        }
        assert_eq!(query_as(&source, &action, "bob", "apple"), [2]);
        assert_eq!(
            cache_slot(connection_key(&source).unwrap())
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .index
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            1
        );

        let other = Connection::open(&path).unwrap();
        other.execute_batch("UPDATE notes SET body='Pear tree' WHERE id=1; INSERT INTO notes VALUES(3, 'alice', 'Autumn', 'Apple butter');").unwrap();
        assert_eq!(query_as(&source, &action, "alice", "apple"), [3]);
        assert_eq!(query_as(&source, &action, "alice", "pear tree"), [1]);
        source
            .execute_batch("DELETE FROM notes WHERE id=3")
            .unwrap();
        assert!(query_as(&source, &action, "alice", "apple").is_empty());
        source
            .execute_batch("BEGIN; UPDATE notes SET body='Plum tree' WHERE id=1")
            .unwrap();
        assert_eq!(query_as(&source, &action, "alice", "plum"), [1]);
        source.execute_batch("ROLLBACK").unwrap();
        assert!(query_as(&source, &action, "alice", "plum").is_empty());
        assert_eq!(query_as(&source, &action, "alice", "pear"), [1]);

        other
            .execute("VACUUM INTO ?1", [copied.to_str().unwrap()])
            .unwrap();
        let restored = Connection::open(&copied).unwrap();
        assert!(
            crate::sql_rules::stored_virtual_table(&restored, "database")
                .unwrap()
                .is_none()
        );
        assert!(
            crate::sql_rules::stored_trigger_or_view(&restored, "database")
                .unwrap()
                .is_none()
        );
        check_schema(&restored, &action, "notes.search").unwrap();
        assert_eq!(query_as(&restored, &action, "bob", "apple"), [2]);
        assert_eq!(query_as(&restored, &action, "alice", "pear"), [1]);
        drop(restored);
        drop(other);
        drop(source);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn protected_cache_uses_the_sequence_and_snapshot_digest() -> Result<()> {
        let source = Connection::open_in_memory()?;
        notes(&source)?;
        let (search, _) = read(&notes_action(), "notes.search")?.unwrap();
        let mut cache = None;
        let found = |cache: &mut Option<CachedIndex>, sequence, snapshot: &str| {
            cached_matches(
                cache,
                &source,
                search.clone(),
                Revision::Protected(ReadRevision {
                    sequence,
                    snapshot_sha256: snapshot.into(),
                }),
                "\"apple\"",
                Instant::now() + Duration::from_secs(2),
            )
        };
        assert_eq!(found(&mut cache, 10, "a")?, "[1,2]");
        cache
            .as_ref()
            .unwrap()
            .index
            .execute_batch("PRAGMA user_version=1")?;
        assert_eq!(found(&mut cache, 10, "a")?, "[1,2]");
        let marker = |cache: &Option<CachedIndex>| {
            cache
                .as_ref()
                .unwrap()
                .index
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        };
        assert_eq!(marker(&cache)?, 1);
        source.execute("UPDATE notes SET body='Pear' WHERE id=1", [])?;
        assert_eq!(found(&mut cache, 11, "a")?, "[2]");
        assert_eq!(marker(&cache)?, 0);
        source.execute("UPDATE notes SET body='Apple' WHERE id=1", [])?;
        assert_eq!(found(&mut cache, 11, "b")?, "[1,2]");
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires the loopback S3 endpoint from tests/smoke/with-minio.py"]
    async fn protected_search_reuses_and_invalidates_after_a_confirmed_commit() -> Result<()> {
        use aws_credential_types::Credentials;
        use aws_sdk_s3::{
            Client,
            config::{BehaviorVersion, Region},
        };
        use konae_backup::database_log::{Database, Repository};

        let endpoint = std::env::var("KONAE_TEST_S3_ENDPOINT")?;
        ensure!(
            endpoint.starts_with("http://127.0.0.1:"),
            "The test needs a loopback S3 endpoint."
        );
        let client = Client::from_conf(
            aws_sdk_s3::Config::builder()
                .behavior_version(BehaviorVersion::latest())
                .region(Region::new("us-east-1"))
                .credentials_provider(Credentials::new(
                    std::env::var("KONAE_TEST_S3_ACCESS_KEY")?,
                    std::env::var("KONAE_TEST_S3_SECRET_KEY")?,
                    None,
                    None,
                    "protected-search-test",
                ))
                .endpoint_url(endpoint)
                .force_path_style(true)
                .build(),
        );
        let id = uuid::Uuid::new_v4().simple().to_string();
        let state =
            crate::AppState::for_test(&std::env::temp_dir().join(format!("konae-search-{id}")));
        let root = &state.data_root;
        std::fs::create_dir_all(root)?;
        let seed = root.join("seed.sqlite");
        let path = root.join("app.sqlite");
        notes(&Connection::open(&seed)?)?;
        let repository = Repository::new(
            client,
            std::env::var("KONAE_TEST_S3_BUCKET")?,
            &id,
            Arc::new(konae_backup::CopyKey::derive("protected search test key")),
            Duration::from_secs(30),
        )?;
        let database = Database::create(repository.clone(), seed, path.clone()).await?;
        state
            .app_recovery
            .install_database(id, path.clone(), repository, database.clone())?;
        let action = notes_action();
        let search = |actor: &str| -> Result<_> {
            let connection = crate::app_recovery::open_read_for_response(&path)?;
            let revision = connection.read_revision()?.unwrap();
            let params =
                crate::resolve_bindings(&action, &json!({ "terms": "apple" }), Some(actor))
                    .map_err(anyhow::Error::msg)?;
            let rows = super::super::execution::query_protected(&connection, &action, params)?;
            Ok((revision, rows))
        };

        let ((generation, cold), alice) = search("alice")?;
        assert_eq!(alice, vec![json!({ "id": 1 })]);
        cache_slot(generation)
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .index
            .execute_batch("PRAGMA user_version=1")?;
        let ((_, warm), bob) = search("bob")?;
        assert_eq!(cold, warm);
        assert_eq!(bob, vec![json!({ "id": 2 })]);
        assert_eq!(
            cache_slot(generation)
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .index
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
            1
        );

        database
            .write(|transaction| {
                transaction.execute("UPDATE notes SET body='Pear' WHERE id=1", [])?;
                Ok(())
            })
            .await?;
        let ((_, updated), alice) = search("alice")?;
        assert!(updated.sequence > warm.sequence);
        assert!(alice.is_empty());
        assert_eq!(
            cache_slot(generation)
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .index
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))?,
            0
        );

        let replacement = root.join("replacement.sqlite");
        notes(&Connection::open(&replacement)?)?;
        database.replace_image(replacement).await?;
        let ((_, replaced), alice) = search("alice")?;
        assert_eq!(replaced.sequence, updated.sequence);
        assert_ne!(replaced.snapshot_sha256, updated.snapshot_sha256);
        assert_eq!(alice, vec![json!({ "id": 1 })]);
        drop(database);
        let root = state.data_root.clone();
        drop(state);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn shared_search_declarations() {
        let cases: serde_json::Value =
            serde_json::from_str(include_str!("../search-cases.json")).unwrap();
        for case in cases.as_array().unwrap() {
            let name = "notes.search";
            let action: ActionDefinition = serde_json::from_value(case["action"].clone()).unwrap();
            let result = (|| -> Result<()> {
                crate::validate_action(name, &action)?;
                let db = Connection::open_in_memory()?;
                db.execute_batch(case["schema"].as_str().unwrap())?;
                check_schema(&db, &action, name)
            })();
            if let Some(code) = case["code"].as_str() {
                let error = result.unwrap_err();
                let refusal = crate::refusal::of(&error).unwrap();
                assert_eq!(refusal.code, code, "{}", case["name"]);
                assert_eq!(
                    refusal.message,
                    case["message"].as_str().unwrap(),
                    "{}",
                    case["name"]
                );
            } else {
                assert!(result.is_ok(), "{}: {result:?}", case["name"]);
            }
        }
    }
}
