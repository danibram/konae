use rusqlite::types::Value as SqlValue;
use serde_json::Value;

use crate::{ActionDefinition, now_ms};

pub fn resolve_bindings(
    action: &ActionDefinition,
    input: &Value,
    actor_id: Option<&str>,
) -> std::result::Result<Vec<SqlValue>, String> {
    let object = input.as_object().ok_or_else(|| "Action input must be an object.".to_string())?;
    let accepted = action.input_keys().collect::<Vec<_>>();
    if let Some(key) = object.keys().find(|key| !accepted.contains(&key.as_str())) {
        return Err(format!("Unexpected action input: {key}"));
    }
    action
        .bindings
        .iter()
        .map(|binding| match binding.source.as_str() {
            "actor" if binding.field.as_deref() == Some("id") => actor_id
                .map(|id| SqlValue::Text(id.to_owned()))
                .ok_or_else(|| "This action requires an authenticated actor.".to_string()),
            "kernel" if binding.field.as_deref() == Some("now") => Ok(SqlValue::Integer(now_ms() as i64)),
            "literal" => json_sql(binding.value.as_ref().unwrap_or(&Value::Null)),
            "input" => {
                let key = binding.key.as_ref().ok_or_else(|| "Input binding has no key.".to_string())?;
                if binding.nullable && object.get(key).is_none_or(Value::is_null) {
                    return Ok(SqlValue::Null);
                }
                let value = object.get(key).ok_or_else(|| format!("Missing action input: {key}"))?;
                if binding.value_type.as_deref() == Some("string") {
                    let text = value
                        .as_str()
                        .filter(|value| !value.trim().is_empty())
                        .ok_or_else(|| format!("{key} must be a non-empty string."))?;

                    let limit = binding.max_length.unwrap_or(10_000);
                    // UTF-8 needs one to three bytes per UTF-16 unit, including surrogate pairs.
                    if text.len() > limit.saturating_mul(3)
                        || (text.len() > limit && text.encode_utf16().count() > limit)
                    {
                        return Err(format!("{key} is too long."));
                    }
                    Ok(SqlValue::Text(text.to_owned()))
                } else if binding.value_type.as_deref() == Some("number") {
                    value
                        .as_i64()
                        .map(SqlValue::Integer)
                        .or_else(|| value.as_f64().map(SqlValue::Real))
                        .ok_or_else(|| format!("{key} must be a number."))
                } else if binding.value_type.as_deref() == Some("boolean") {
                    value
                        .as_bool()
                        .map(|value| SqlValue::Integer(value as i64))
                        .ok_or_else(|| format!("{key} must be a boolean."))
                } else {
                    Err(format!("Unsupported input type for {key}."))
                }
            }
            _ => Err(format!("Unsupported binding source: {}", binding.source)),
        })
        .collect()
}

pub fn json_sql(value: &Value) -> std::result::Result<SqlValue, String> {
    match value {
        Value::Null => Ok(SqlValue::Null),
        Value::String(value) => Ok(SqlValue::Text(value.clone())),
        Value::Bool(value) => Ok(SqlValue::Integer(*value as i64)),
        Value::Number(value) => value
            .as_i64()
            .map(SqlValue::Integer)
            .or_else(|| value.as_f64().map(SqlValue::Real))
            .ok_or_else(|| "Invalid number.".into()),
        _ => Err("Literal values must be scalar.".into()),
    }
}

#[cfg(test)]
mod string_limits {
    use super::*;
    use serde_json::json;

    fn action(limit: Option<usize>) -> ActionDefinition {
        serde_json::from_value(json!({
            "kind": "query", "access": "anonymous", "statement": "SELECT ?1 LIMIT 1",
            "bindings": [{"source":"input", "key":"q", "type":"string", "maxLength":limit}]
        }))
        .unwrap()
    }

    #[test]
    fn string_limits_count_utf16_code_units_and_keep_the_original_text() {
        for text in ["a", "ñ", "東京", "a🚀", "e\u{301}", " q "] {
            let input = json!({"q": text});
            let units = text.encode_utf16().count();
            for limit in 0..=text.len() + 1 {
                let bound = resolve_bindings(&action(Some(limit)), &input, None);
                if limit < units {
                    assert_eq!(bound.unwrap_err(), "q is too long.");
                } else {
                    assert_eq!(bound.unwrap(), vec![SqlValue::Text(text.to_owned())]);
                }
            }
        }
        let default = action(None);
        assert!(resolve_bindings(&default, &json!({"q":"🚀".repeat(5000)}), None).is_ok());
        assert_eq!(resolve_bindings(&default, &json!({"q":"x".repeat(10001)}), None).unwrap_err(), "q is too long.");
        assert_eq!(resolve_bindings(&default, &json!({"q":" "}), None).unwrap_err(), "q must be a non-empty string.");
    }

    #[test]
    #[ignore]
    fn bench_round6_bindings() {
        for (case, text, limit, accepts) in [
            ("short", "hello".to_owned(), None, true),
            ("ascii", "a".repeat(8000), None, true),
            ("utf8", "東京".repeat(1000), None, true),
            ("boundary", "🚀".repeat(5000), None, true),
            ("reject", "a".repeat(8000), Some(20), false),
        ] {
            let action = action(limit);
            let input = json!({"q": text});
            let mut samples = Vec::new();
            for run in 0..36 {
                let start = std::time::Instant::now();
                let mut accepted = 0;
                for _ in 0..100 {
                    let result = resolve_bindings(&action, std::hint::black_box(&input), None);
                    accepted += usize::from(std::hint::black_box(result).is_ok());
                }
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(accepted, if accepts { 100 } else { 0 });
                if run >= 5 {
                    samples.push((elapsed + 50) / 100);
                }
            }
            samples.sort_unstable();
            eprintln!("bindings case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
    }
}
