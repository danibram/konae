use super::sql::{sql_tokens, SqlTok, SqlTokKind};

fn upper_keyword(name: &str) -> String {
    if cfg!(target_arch = "wasm32") { name.to_uppercase() } else { name.to_ascii_uppercase() }
}

pub const DENIED_FUNCTIONS: &[&str] = &[
    "load_extension",
    "readfile",
    "writefile",
    "edit",
    "fts3_tokenizer",
];

pub fn denied_function(name: &str) -> bool {
    DENIED_FUNCTIONS.contains(&name.to_ascii_lowercase().as_str())
}

const MUTATION_WORDS: [&str; 4] = ["INSERT", "UPDATE", "DELETE", "REPLACE"];
const STRUCTURE_WORDS: [&str; 3] = ["CREATE", "ALTER", "DROP"];

pub fn check_statement(name: &str, kind: &str, source: &str) -> Result<(), (&'static str, String)> {
    let tokens = sql_tokens(source);
    let first = tokens
        .iter()
        .find(|token| token.kind == SqlTokKind::Word)
        .map(|token| upper_keyword(&token.text))
        .unwrap_or_default();
    let starts_right = if kind == "query" { first == "SELECT" } else { MUTATION_WORDS.contains(&first.as_str()) };
    if !starts_right {
        return Err(first_word_refusal(name, kind, &first));
    }
    if let Some(end) = tokens.iter().position(|token| token.is_symbol(";")) {
        if end + 1 < tokens.len() {
            return Err(("statement.several", format!("Action {name} must contain one statement.")));
        }
    }
    if kind == "mutation" && returns_rows(&tokens) {
        return Err(("mutation.returning", format!(
            "Action {name} cannot use RETURNING. Mutations return changes and lastInsertId; use a query to read rows."
        )));
    }
    Ok(())
}

fn first_word_refusal(name: &str, kind: &str, first: &str) -> (&'static str, String) {
    let rule = if kind == "query" {
        format!("Action {name} is a query, so it must start with SELECT.")
    } else {
        format!("Action {name} is a mutation, so it must start with INSERT, UPDATE, DELETE or REPLACE.")
    };
    let hint = match (kind, first) {
        ("query", "WITH") => " Move the WITH clause into a subquery, as in SELECT ... FROM (WITH ... SELECT ...).",
        (_, "WITH") => " Put the WITH clause after INSERT INTO <table> (<columns>), or inside a subquery.",
        (_, word) if STRUCTURE_WORDS.contains(&word) => {
            " Tables and indexes belong in schema.sql, and Konae runs no triggers or views."
        }
        _ => "",
    };
    let code = if kind == "query" { "query.start" } else { "mutation.start" };
    (code, format!("{rule}{hint}"))
}

fn returns_rows(tokens: &[SqlTok]) -> bool {
    tokens.iter().enumerate().any(|(index, token)| {
        let parameter = index > 0 && [":", "@", "$"].iter().any(|symbol| tokens[index - 1].is_symbol(symbol));
        token.depth == 0 && token.is_word("RETURNING") && !parameter
    })
}

pub fn refused_schema_statements(schema: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let mut add = |refused: String| {
        if !found.contains(&refused) {
            found.push(refused);
        }
    };
    let tokens = sql_tokens(schema);
    for range in statement_ranges(&tokens) {
        let statement = &tokens[range];
        let words: Vec<String> = statement
            .iter()
            .filter(|token| token.kind == SqlTokKind::Word)
            .map(|token| upper_keyword(&token.text))
            .collect();
        let refused = match words.first().map(String::as_str) {
            None => Some("a statement that is not CREATE TABLE or CREATE INDEX".to_owned()),
            Some("CREATE") => refused_create(statement, &words),
            Some(word) => Some(word.to_owned()),
        };
        if let Some(refused) = refused {
            add(refused);
        }
        // The Gate reports only the statement refusal when no word token identifies it.
        if cfg!(target_arch = "wasm32") && words.is_empty() {
            continue;
        }
        for name in refused_functions(statement) {
            add(format!("{name}()"));
        }
    }
    found
}

fn refused_functions(tokens: &[SqlTok]) -> Vec<String> {
    tokens
        .windows(2)
        .filter(|pair| matches!(pair[0].kind, SqlTokKind::Word | SqlTokKind::Ident) && pair[1].is_symbol("("))
        .map(|pair| pair[0].text.to_ascii_lowercase())
        .filter(|name| denied_function(name))
        .collect()
}

fn refused_create(tokens: &[SqlTok], words: &[String]) -> Option<String> {
    let object = if words.get(1).map(String::as_str) == Some("UNIQUE") { words.get(2) } else { words.get(1) };
    let object = match object.map(String::as_str) {
        Some(object @ ("TABLE" | "INDEX")) => object,
        _ => return Some(format!("CREATE {}", words.get(1).map(String::as_str).unwrap_or("")).trim().to_owned()),
    };
    let start = tokens.iter().position(|token| token.is_word(object))?;
    let mut index = start + 1;
    if tokens.get(index).is_some_and(|token| token.is_word("IF")) {
        index += 3;
    }
    let name = |token: Option<&SqlTok>| token.filter(|token| matches!(token.kind, SqlTokKind::Word | SqlTokKind::Ident)).map(|token| token.text.clone());
    if tokens.get(index + 1).is_some_and(|token| token.is_symbol(".")) {
        if let Some(schema) = name(tokens.get(index)).filter(|schema| ["temp", "temporary"].contains(&schema.to_ascii_lowercase().as_str())) {
            return Some(format!("CREATE {object} {schema}.*"));
        }
    }
    if object == "INDEX" {
        return None;
    }
    let outer = tokens[start].depth;
    for token in tokens.iter().skip(index).filter(|token| token.depth == outer) {
        if token.is_symbol("(") {
            return None;
        }
        if token.is_word("AS") {
            return Some("CREATE TABLE ... AS".to_owned());
        }
    }
    None
}

pub(super) fn schema_refusal(schema: &str) -> Option<String> {
    let refused = refused_schema_statements(schema);
    (!refused.is_empty())
        .then(|| format!("schema.sql may only create tables and indexes, but it contains {}.", refused.join(", ")))
}

pub(super) fn statement_ranges(tokens: &[SqlTok]) -> Vec<std::ops::Range<usize>> {
    let mut statements = Vec::new();
    let mut start = 0;
    let mut trigger_body = false;
    let mut open_cases = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.is_word("BEGIN") && !trigger_body && is_trigger(&tokens[start..index]) {
            trigger_body = true;
        } else if token.is_word("CASE") && trigger_body {
            open_cases += 1;
        } else if token.is_word("END") && trigger_body {
            if open_cases > 0 {
                open_cases -= 1;
            } else {
                trigger_body = false;
            }
        }
        if token.is_symbol(";") && !trigger_body {
            if start < index {
                statements.push(start..index);
            }
            start = index + 1;
        }
    }
    if start < tokens.len() {
        statements.push(start..tokens.len());
    }
    statements
}

fn is_trigger(tokens: &[SqlTok]) -> bool {
    let words: Vec<&SqlTok> = tokens.iter().filter(|token| token.kind == SqlTokKind::Word).collect();
    words.first().is_some_and(|word| word.is_word("CREATE")) && words.iter().skip(1).take(3).any(|word| word.is_word("TRIGGER"))
}

const TRANSFORM_STATEMENTS: &str = "Write one supported SQL statement without a second statement.";
const TRANSFORM_ROLLBACK: &str =
    "ROLLBACK conflict policies are refused because they can end the caller's transaction.";

pub fn check_transform_words(mut words: Vec<String>) -> Result<(), &'static str> {
    if words.last().is_some_and(|word| word == ";") {
        words.pop();
    }
    if words.is_empty() || (!cfg!(target_arch = "wasm32") && words.iter().any(|word| word == ";")) {
        return Err(TRANSFORM_STATEMENTS);
    }
    if words.windows(3).any(|triple| triple == ["on", "conflict", "rollback"]) {
        return Err(TRANSFORM_ROLLBACK);
    }
    match words[0].as_str() {
        "create" => validate_create(&words)?,
        "alter" => validate_alter(&words)?,
        "insert" => validate_insert(&words)?,
        "update" => validate_update(&words)?,
        _ => return Err("Use CREATE TABLE/INDEX, ALTER TABLE RENAME/ADD COLUMN, INSERT or UPDATE."),
    }
    if words.iter().any(|word| is_forbidden_object(word)) {
        return Err("A transition cannot access SQLite schema tables or Konae's reserved metadata tables.");
    }
    if words.windows(2).any(|pair| pair[1] == "(" && transform_function_denied(&pair[0])) {
        return Err("Filesystem, network and extension functions are refused in transitions.");
    }
    Ok(())
}

pub fn transform_function_denied(name: &str) -> bool {
    denied_function(name) || matches!(
        name.to_ascii_lowercase().as_str(),
        "http_get" | "http_post" | "http_request" | "curl" | "fetch"
    )
}

fn transform_name(words: &[String], at: usize) -> Option<&str> {
    let name = words.get(at)?.as_str();
    if cfg!(target_arch = "wasm32") && name.is_empty() {
        return None;
    }
    Some(name)
}

fn validate_create(words: &[String]) -> Result<(), &'static str> {
    let (is_table, name_at) = match words.get(1).map(String::as_str) {
        Some("table") => (true, 2),
        Some("index") => (false, 2),
        Some("unique") if words.get(2).is_some_and(|word| word == "index") => (false, 3),
        _ => return Err("CREATE is limited to TABLE and INDEX."),
    };
    let name_at = optional_if_not_exists(words, name_at);
    let missing_name = if is_table {
        "CREATE table needs a name."
    } else {
        "CREATE index needs a name."
    };
    let name = transform_name(words, name_at).ok_or(missing_name)?;
    if is_qualified(name) || name == "temp" || name == "temporary" {
        return Err("Use an unqualified app table or index name.");
    }
    if is_table
        && words.get(name_at + 1).is_some_and(|word| word == "as")
        && words.get(name_at + 2).is_some_and(|word| word == "select")
    {
        return Err(
            "CREATE TABLE AS SELECT is refused. Use CREATE TABLE and a bounded INSERT SELECT.",
        );
    }
    if !is_table && !words.iter().any(|word| word == "on") {
        return Err("CREATE INDEX must name its table with ON.");
    }
    Ok(())
}

fn optional_if_not_exists(words: &[String], at: usize) -> usize {
    match words.get(at..at + 3) {
        Some(clause) if clause == ["if", "not", "exists"] => at + 3,
        _ => at,
    }
}

fn validate_alter(words: &[String]) -> Result<(), &'static str> {
    if words.get(1).is_none_or(|word| word != "table") || words.len() < 6 {
        return Err("ALTER is limited to ALTER TABLE RENAME or ADD COLUMN.");
    }
    let table_at = 2;
    if is_qualified(&words[table_at]) {
        return Err("ALTER TABLE must name an unqualified app table.");
    }
    match (
        words.get(3).map(String::as_str),
        words.get(4).map(String::as_str),
    ) {
        (Some("rename"), Some("to")) if words.len() == 6 => Ok(()),
        (Some("rename"), Some("column")) if words.len() == 8 && words[6] == "to" => Ok(()),
        (Some("add"), Some("column")) if words.len() >= 7 => Ok(()),
        _ => Err("ALTER TABLE supports only RENAME TO, RENAME COLUMN, or ADD COLUMN."),
    }
}

fn validate_insert(words: &[String]) -> Result<(), &'static str> {
    if words.iter().any(|word| word == "replace") {
        return Err("INSERT OR REPLACE and REPLACE are refused.");
    }
    if words.windows(2).any(|pair| pair == ["or", "rollback"]) {
        return Err(TRANSFORM_ROLLBACK);
    }
    let into = words
        .iter()
        .position(|word| word == "into")
        .ok_or("INSERT must use INTO.")?;
    let table_at = into + 1;
    let Some(table) = transform_name(words, table_at) else {
        return Err("INSERT INTO needs an app table.");
    };
    if is_qualified(table) {
        return Err("INSERT INTO must name an unqualified app table.");
    }
    if !words
        .iter()
        .any(|word| matches!(word.as_str(), "values" | "select" | "default"))
    {
        return Err("INSERT must provide VALUES, SELECT, or DEFAULT VALUES.");
    }
    Ok(())
}

fn validate_update(words: &[String]) -> Result<(), &'static str> {
    let mut table_at = 1;
    if words.get(table_at).is_some_and(|word| word == "or") {
        if words
            .get(table_at + 1)
            .is_some_and(|word| word == "rollback")
        {
            return Err(TRANSFORM_ROLLBACK);
        }
        if !words
            .get(table_at + 1)
            .is_some_and(|word| matches!(word.as_str(), "abort" | "fail" | "ignore"))
        {
            return Err("UPDATE OR supports ABORT, FAIL or IGNORE.");
        }
        table_at += 2;
    }
    let Some(table) = transform_name(words, table_at) else {
        return Err("UPDATE needs an app table.");
    };
    if is_qualified(table) || !words.iter().skip(table_at + 1).any(|word| word == "set") {
        return Err("UPDATE must name an unqualified app table and SET columns.");
    }
    Ok(())
}

fn is_qualified(name: &str) -> bool {
    name.contains('.')
}

fn is_forbidden_object(name: &str) -> bool {
    let name = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    matches!(
        name.as_str(),
        "sqlite_master"
            | "sqlite_schema"
            | "sqlite_temp_master"
            | "sqlite_temp_schema"
            | "__konae_schema_state"
            | "__konae_schema_history"
    )
}
