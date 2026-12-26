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
                cost = cost.saturating_add(escaped_len(valid.as_bytes()));
                break;
            }
            Err(error_value) => {
                let valid = &remaining[..error_value.valid_up_to()];
                cost = cost.saturating_add(escaped_len(valid));
                remaining = &remaining[error_value.valid_up_to()..];
                let invalid_bytes = error_value.error_len().unwrap_or(remaining.len()).max(1);
                cost = cost.saturating_add(invalid_bytes.saturating_mul(3));
                remaining = &remaining[invalid_bytes..];
            }
        }
    }
    cost
}

fn escaped_len(valid: &[u8]) -> usize {
    // JSON leaves every non-ASCII UTF-8 byte unchanged.
    const LENGTH: [u8; 256] = {
        let mut lengths = [1; 256];
        let mut byte = 0;
        while byte < 32 {
            lengths[byte] = match byte {
                8 | 9 | 10 | 12 | 13 => 2,
                _ => 6,
            };
            byte += 1;
        }
        lengths[b'"' as usize] = 2;
        lengths[b'\\' as usize] = 2;
        lengths
    };
    valid.iter().map(|&byte| LENGTH[byte as usize] as usize).sum()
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

pub fn bounded_row(row: &rusqlite::Row<'_>, names: &[String], budget: &mut ResultBudget) -> rusqlite::Result<Option<Value>> {
    Ok(bounded_object(row, names, budget)?.map(Value::Object))
}

pub(super) fn bounded_object(
    row: &rusqlite::Row<'_>,
    names: &[String],
    budget: &mut ResultBudget,
) -> rusqlite::Result<Option<serde_json::Map<String, Value>>> {
    let mut object = serde_json::Map::new();
    if !budget.begin_row(2) {
        return Ok(None);
    }
    for (index, name) in names.iter().enumerate() {
        let value = row.get_ref(index)?;
        if !budget.spend_column(name, value, index == 0) {
            return Ok(None);
        }
        object.insert(name.clone(), sql_json(value));
    }
    Ok(Some(object))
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
mod string_budget {
    use super::*;
    use rusqlite::types::ValueRef;

    #[test]
    fn text_cost_counts_json_escapes_and_keeps_the_invalid_utf8_reserve() {
        let ascii: Vec<u8> = (0..=127).collect();
        for bytes in [ascii.as_slice(), b"", "a\n東京🚀\t\u{0}\u{1f}".as_bytes()] {
            let encoded = serde_json::to_vec(std::str::from_utf8(bytes).unwrap()).unwrap();
            assert_eq!(json_string_cost(bytes), encoded.len());
        }
        assert_eq!(json_string_cost(b"x\xff\ny"), 2 + 1 + 3 + 2 + 1);
        assert_eq!(json_string_cost(b"\xe2\x82"), 2 + 2 * 3);
        for byte in 0..=255 {
            let bytes = [byte];
            let value = ValueRef::Text(&bytes);
            let encoded = serde_json::to_vec(&sql_json(value)).unwrap();
            assert_eq!(sql_json_cost(value), encoded.len());
        }
    }

    #[test]
    fn escaped_text_crosses_the_result_limit_at_the_same_byte() {
        let mut budget = ResultBudget::default();
        assert!(budget.reserve(2 * 1024 * 1024 - 10));
        assert!(budget.spend_value(ValueRef::Text(b"\0")));
        assert!(!budget.reserve(1));
    }

    #[test]
    #[ignore]
    fn bench_round6_jsonbudget() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        for (case, text) in [
            ("short", "hello".to_owned()),
            ("plain", "a".repeat(1024)),
            ("unicode", "東京🚀".repeat(100)),
            ("escaped", "a\n\t\0".repeat(256)),
        ] {
            let mut statement = db.prepare(
                "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<100)
                 SELECT ?1 AS body FROM seq"
            ).unwrap();
            let names = ["body".to_owned()];
            let mut samples = Vec::new();
            for run in 0..36 {
                let mut rows = statement.query([&text]).unwrap();
                let mut budget = ResultBudget::default();
                let mut values = Vec::with_capacity(100);
                let start = std::time::Instant::now();
                while let Some(row) = rows.next().unwrap() {
                    values.push(bounded_row(row, &names, &mut budget).unwrap().unwrap());
                }
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(values.len(), 100);
                assert_eq!(values[99]["body"], text);
                assert_eq!(budget.bytes, serde_json::to_vec(&values).unwrap().len());
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("jsonbudget case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
    }
}
