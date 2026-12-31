use crate::{lower_sql_identifier, quote_identifier as quote};

pub(crate) const PREFIX: &str = "__konae_fts_";

pub(crate) fn valid_fields(name: &str, table: &str, key: &str, columns: &[impl AsRef<str>]) -> bool {
    lower_sql_identifier(name, 48)
        && !name.contains("__")
        && lower_sql_identifier(table, 48)
        && lower_sql_identifier(key, 48)
        && (1..=16).contains(&columns.len())
        && columns.iter().enumerate().all(|(index, column)| {
            let column = column.as_ref();
            lower_sql_identifier(column, 48)
                && !matches!(column, "rowid" | "rank")
                && !columns[..index].iter().any(|other| other.as_ref() == column)
        })
}

pub(crate) fn table_name(index: &str) -> String {
    format!("{PREFIX}{index}")
}

pub(crate) fn definitions(name: &str, table: &str, key: &str, columns: &[impl AsRef<str>]) -> [(String, String); 4] {
    let index_name = table_name(name);
    let index = quote(&index_name);
    let columns = columns.iter().map(|column| quote(column.as_ref())).collect::<Vec<_>>();
    let fields = columns.join(", ");
    let values = |record| columns.iter().map(|column| format!("{record}.{column}")).collect::<Vec<_>>().join(", ");
    let quoted_key = quote(key);
    let insert =
        format!(include_str!("insert.sql"), index = index, fields = fields, key = quoted_key, values = values("new"),);
    let delete =
        format!(include_str!("delete.sql"), index = index, fields = fields, key = quoted_key, values = values("old"),);
    let trigger = |event: &str, body: &str| {
        let name = format!("{index_name}__{event}");
        let definition = format!(
            include_str!("trigger.sql"),
            name = quote(&name),
            event = event.to_ascii_uppercase(),
            table = quote(table),
            body = body
        );
        (name, definition)
    };
    let definition = format!(include_str!("table.sql"), index = index, fields = fields, table = table, key = key);
    [
        (index_name.clone(), definition),
        trigger("insert", &insert),
        trigger("delete", &delete),
        trigger("update", &format!("{delete} {insert}")),
    ]
}
