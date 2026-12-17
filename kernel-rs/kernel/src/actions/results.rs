use anyhow::Result;
use serde_json::{Value, json};

pub(crate) const QUERY_RESULT_TOO_LARGE: &str = "Query result exceeds 2 MiB or 1000 rows.";

#[derive(Debug)]
pub(crate) struct ResultTooLarge;

impl std::fmt::Display for ResultTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(QUERY_RESULT_TOO_LARGE)
    }
}

impl std::error::Error for ResultTooLarge {}

pub struct ResultBudget {
    bytes: usize,
    rows: usize,
}

impl ResultBudget {
    pub(crate) fn reserve(&mut self, bytes: usize) -> bool {
        self.bytes = self.bytes.saturating_add(bytes);
        self.within_limit()
    }

    pub(crate) fn begin_row(&mut self, row_overhead: usize) -> bool {
        self.bytes = self.bytes.saturating_add(usize::from(self.rows > 0)).saturating_add(row_overhead);
        self.rows = self.rows.saturating_add(1);
        self.within_limit()
    }

    pub(crate) fn spend_column(&mut self, name: &str, value: rusqlite::types::ValueRef<'_>, first: bool) -> bool {
        self.bytes = self.bytes
            .saturating_add(usize::from(!first))
.saturating_add(json_string_cost(name.as_bytes())).saturating_add(1).saturating_add(sql_json_cost(value));
        self.within_limit()
    }

    pub(crate) fn spend_value(&mut self, value: rusqlite::types::ValueRef<'_>) -> bool {
        self.bytes = self.bytes.saturating_add(sql_json_cost(value));
        self.within_limit()
    }

    fn within_limit(&self) -> bool {
        self.bytes <= 2 * 1024 * 1024
    }

    pub fn spend(&mut self, value: rusqlite::types::ValueRef<'_>) -> bool {
        self.spend_value(value)
    }
}

pub(crate) fn json_string_cost(bytes: &[u8]) -> usize {
    let mut cost = 2usize;
    let mut remaining = bytes;
    while !remaining.is_empty() {
        match std::str::from_utf8(remaining) {
            Ok(valid) => {
                cost = cost.saturating_add(escaped_len(valid));
                break;
            }
            Err(error_value) => {
                let valid = &remaining[..error_value.valid_up_to()];
                cost = cost.saturating_add(
                    escaped_len(std::str::from_utf8(valid).expect("Utf8Error marks the prefix as valid")));
                remaining = &remaining[error_value.valid_up_to()..];
                let invalid_bytes = error_value.error_len().unwrap_or(remaining.len()).max(1);
                cost = cost.saturating_add(invalid_bytes.saturating_mul(3));
                remaining = &remaining[invalid_bytes..];
            }
        }
    }
    cost
}

fn escaped_len(text: &str) -> usize {
    // All JSON escapes are ASCII. Other bytes keep their UTF-8 length.
    text.len() + text.bytes().map(|byte| match byte {
        b'"' | b'\\' | 8 | 12 | b'\n' | b'\r' | b'\t' => 1,
        0..=31 => 5,
        _ => 0,
    }).sum::<usize>()
}

fn sql_json_cost(value: rusqlite::types::ValueRef<'_>) -> usize {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => 4,
        ValueRef::Integer(value) => value.to_string().len(),
        ValueRef::Real(value) => serde_json::Number::from_f64(value)
            .map(|number| number.to_string().len())
            .unwrap_or(4),
        ValueRef::Text(text) => json_string_cost(text),
        ValueRef::Blob(blob) => blob.len().saturating_mul(2).saturating_add(2),
    }
}

pub(crate) fn browse_column_json_cost(column: &Value) -> usize {
    let name = column["name"].as_str().unwrap_or_default();
    let column_type = column["type"].as_str().unwrap_or_default();
    json_string_cost(name.as_bytes())
        .saturating_add(json_string_cost(column_type.as_bytes()))
        .saturating_add(column["defaultValue"].as_str().map(|value| json_string_cost(value.as_bytes())).unwrap_or(4))
        .saturating_add(69)
}

pub(super) fn object_overhead(names: &[String]) -> usize {
    let braces_and_commas = 2 + names.len().saturating_sub(1);
    names.iter().fold(braces_and_commas, |bytes, name| {
        bytes.saturating_add(json_string_cost(name.as_bytes())).saturating_add(1)
    })
}

pub fn bounded_row(row: &rusqlite::Row<'_>, names: &[String], budget: &mut ResultBudget) -> rusqlite::Result<Option<Value>> {
    Ok(bounded_object(row, names, budget)?.map(Value::Object))
}

pub(super) fn bounded_object(
    row: &rusqlite::Row<'_>,
    names: &[String],
    budget: &mut ResultBudget,
) -> rusqlite::Result<Option<serde_json::Map<String, Value>>> {
    let mut object = serde_json::Map::new();
    let fits = bounded_columns(row, names, budget, |name, value| {
        object.insert(name.to_owned(), value);
    })?;
    Ok(fits.then_some(object))
}

pub(super) fn bounded_columns(
    row: &rusqlite::Row<'_>,
    names: &[String],
    budget: &mut ResultBudget,
    mut append: impl FnMut(&str, Value),
) -> rusqlite::Result<bool> {
    if !budget.begin_row(2) {
        return Ok(false);
    }
    for (index, name) in names.iter().enumerate() {
        let value = row.get_ref(index)?;
        if !budget.spend_column(name, value, index == 0) {
            return Ok(false);
        }
        append(name, sql_json(value));
    }
    Ok(true)
}

impl Default for ResultBudget {
    fn default() -> Self {
        Self { bytes: 2, rows: 0 }
    }
}

pub fn bounded_rows(rows: impl Iterator<Item = rusqlite::Result<Value>>) -> Result<Vec<Value>> {
    let mut values = Vec::new();
    let mut bytes = 0;
    for row in rows.take(1001) {
        let row = row?;
        bytes += serde_json::to_vec(&row)?.len();
        anyhow::ensure!(bytes <= 2 * 1024 * 1024 && values.len() < 1000, "{QUERY_RESULT_TOO_LARGE}");
        values.push(row);
    }
    Ok(values)
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    pub static COLUMNS_CONVERTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn sql_json(value: rusqlite::types::ValueRef<'_>) -> Value {
    #[cfg(any(test, feature = "testing"))]
    COLUMNS_CONVERTED.with(|count| count.set(count.get() + 1));
    match value {
        rusqlite::types::ValueRef::Null => Value::Null,
        rusqlite::types::ValueRef::Integer(value) => json!(value),
        rusqlite::types::ValueRef::Real(value) => json!(value),
        rusqlite::types::ValueRef::Text(value) => {
            Value::String(String::from_utf8_lossy(value).into_owned())
        }
        rusqlite::types::ValueRef::Blob(value) => Value::String(hex::encode(value)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::types::ValueRef;

    #[test]
    fn function_row_budget_matches_per_column_accounting() {
        let names = ["a", "b\n", "c\"", "d🍉"].map(String::from);
        let values = [ValueRef::Null, ValueRef::Integer(-123), ValueRef::Text(b"a\tb"), ValueRef::Blob(b"ab")];
        let mut columns = ResultBudget::default();
        let mut rows = ResultBudget::default();
        let overhead = object_overhead(&names);
        for _ in 0..2 {
            assert!(columns.begin_row(2));
            assert!(rows.begin_row(overhead));
            for (i, value) in values.iter().enumerate() {
                assert!(columns.spend_column(&names[i], *value, i == 0));
                assert!(rows.spend_value(*value));
            }
            assert_eq!(columns.bytes, rows.bytes);
        }
        let remaining = 2 * 1024 * 1024 - rows.bytes;
        assert!(rows.reserve(remaining));
        assert!(!rows.begin_row(overhead));
    }

    #[test]
    fn sqlite_json_cost_covers_escaped_text_and_binary_values() {
        let all_bytes: Vec<u8> = (0..=255).collect();
        for value in [
            ValueRef::Null,
            ValueRef::Integer(i64::MIN),
            ValueRef::Real(-0.0),
            ValueRef::Real(f64::INFINITY),
            ValueRef::Real(f64::MIN_POSITIVE),
            ValueRef::Text("á🍉\n\0\\\"".as_bytes()),
            ValueRef::Text(&all_bytes),
            ValueRef::Text(&[0xF0, 0x9F, 0x92]),
            ValueRef::Blob(&all_bytes),
        ] {
            let encoded = serde_json::to_vec(&sql_json(value)).unwrap();
            assert!(sql_json_cost(value) >= encoded.len());
        }
    }
}
