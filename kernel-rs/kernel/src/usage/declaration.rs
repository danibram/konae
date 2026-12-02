use serde_json::Value;

use super::{MAX_SIGNAL_PROPERTIES, SIGNAL_ACTOR};
use crate::{
    ActionDefinition,
    refusal::{Refusal, refuse},
};

#[derive(Debug, PartialEq, Eq)]
pub struct Signal {
    pub name: String,
    pub properties: Vec<String>,
}

pub fn check_signal_action(name: &str, action: &ActionDefinition) -> Result<(), Refusal> {
    if action.kind == "signal" && !action.statement.trim().is_empty() {
        return Err(refuse(
            "signal.statement",
            format!(
                "Action {name} is a signal action, so it runs no SQL and cannot declare a statement."
            ),
        ));
    }
    Ok(())
}

pub fn declaration(name: &str, action: &ActionDefinition) -> Result<Option<Signal>, Refusal> {
    let Some(value) = action.signal.as_ref() else {
        if action.kind == "signal" {
            return Err(refuse(
                "signal.missing",
                format!("Action {name} is a signal action, so it must declare a signal."),
            ));
        }
        return Ok(None);
    };
    if action.kind == "query" {
        return Err(refuse(
            "signal.on-query",
            format!(
                r#"Action {name} is a query, so it cannot declare a signal. Declare it on a mutation or on a "kind": "signal" action."#
            ),
        ));
    }
    let invalid = || {
        refuse(
            "signal.invalid",
            format!("Action {name} has an invalid signal declaration."),
        )
    };
    let record = value.as_object().ok_or_else(invalid)?;
    if record
        .keys()
        .any(|key| key != "name" && key != "properties")
    {
        return Err(invalid());
    }
    let signal_name = record
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if !valid_name(signal_name) {
        return Err(refuse(
            "signal.name-invalid",
            format!(
                r#"Action {name} names an invalid signal. Use dot-separated lowercase words, such as "order.placed", up to 64 characters."#
            ),
        ));
    }
    let properties = match record.get("properties") {
        None => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or_else(invalid))
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(invalid()),
    };
    if properties.len() > MAX_SIGNAL_PROPERTIES {
        return Err(refuse(
            "signal.properties-too-many",
            format!("Action {name} names more than 8 signal properties."),
        ));
    }
    let inputs: Vec<&str> = action
        .bindings
        .iter()
        .filter(|binding| binding.source == "input")
        .filter_map(|binding| binding.key.as_deref())
        .collect();
    let mut seen = std::collections::HashSet::new();
    for key in &properties {
        if !seen.insert(key.as_str()) {
            return Err(refuse(
                "signal.property-twice",
                format!("Action {name} names signal property {key} twice."),
            ));
        }
        if key == SIGNAL_ACTOR && inputs.contains(&SIGNAL_ACTOR) {
            return Err(refuse(
                "signal.property-actor-input",
                format!(
                    "Action {name} names signal property actor, which records the caller's ID, and also has an input named actor. Rename the input."
                ),
            ));
        }
        if key != SIGNAL_ACTOR && !inputs.contains(&key.as_str()) {
            return Err(refuse(
                "signal.property-unbound",
                format!(
                    "Action {name} names signal property {key}, which is not one of its input bindings."
                ),
            ));
        }
    }
    Ok(Some(Signal {
        name: signal_name.to_owned(),
        properties,
    }))
}

fn valid_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    name.len() <= 64
        && parts.len() >= 2
        && parts.iter().all(|part| {
            let mut bytes = part.bytes();
            bytes.next().is_some_and(|c| c.is_ascii_lowercase())
                && bytes.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}
