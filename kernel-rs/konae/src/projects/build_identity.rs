use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::sources;

fn write_json(value: &Value, out: &mut Vec<u8>) -> Result<()> {
    match value {
        Value::Array(values) => {
            out.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                write_json(value, out)?;
            }
            out.push(b']');
        }
        Value::Object(object) => {
            out.push(b'{');
            let members: BTreeMap<_, _> = object.iter().collect();
            for (index, (key, value)) in members.into_iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, key)?;
                out.push(b':');
                write_json(value, out)?;
            }
            out.push(b'}');
        }
        Value::Number(number) => {
            let number = number.as_f64().context("Invalid build identity number.")?;
            ensure!(
                number.fract() != 0.0 || number.abs() <= 9_007_199_254_740_991.0,
                "Build identity requires JSON values and exact integers."
            );
            out.extend_from_slice(ryu_js::Buffer::new().format_finite(number).as_bytes());
        }
        _ => serde_json::to_writer(out, value)?,
    }
    Ok(())
}

fn digest_json(value: Value) -> Result<String> {
    let mut bytes = Vec::new();
    write_json(&value, &mut bytes)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(crate) fn candidate_digest(owner_id: &str, project: &Value, modules: &Value) -> Result<String> {
    let project_id = project["id"]
        .as_str()
        .context("Missing candidate project id.")?;
    ensure!(
        !owner_id.is_empty() && !project_id.is_empty() && modules.is_object(),
        "Missing candidate scope."
    );
    super::sources::validate_sources(project, project_id)?;
    let files = sources::decode_document(project)?;
    let source_digest = sources::digest(
        files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice())),
    );
    let directories: BTreeSet<String> = serde_json::from_value(project["directories"].clone())?;
    let mut identity = json!({
        "v": 1, "ownerId": owner_id, "projectId": project_id, "name":project["name"], "slug":project["slug"],
        "sourceDigest": source_digest, "encodings":project.get("encodings").filter(|item| !item.is_null()).cloned().unwrap_or(json!({})),
        "directories": directories, "manifest": project["manifest"], "modules": modules,
    });
    if let Some(settings) = project.get("initialSettings") {
        ensure!(settings.is_object(), "Invalid initial build settings.");
        identity["initialSettings"] = settings.clone();
    }
    digest_json(identity)
}

pub(crate) fn input_digest(
    candidate_digest: &str,
    project: &Value,
    profile: &Value,
) -> Result<String> {
    for name in [
        "mode",
        "installPolicy",
        "recipeVersion",
        "tools",
        "imageDigest",
        "architecture",
        "libc",
    ] {
        ensure!(
            profile.get(name).is_some_and(|value| !value.is_null()),
            "Build profile is missing {name}."
        );
    }
    let files = sources::decode_document(project)?;
    let mut locks = BTreeMap::new();
    for path in ["package-lock.json", "build/package-lock.json"] {
        if path.starts_with("build/") && !files.contains_key("build.json") {
            continue;
        }
        if let Some(bytes) = files.get(path) {
            locks.insert(path, hex::encode(Sha256::digest(bytes)));
        }
    }
    digest_json(
        json!({ "v": 1, "candidateDigest": candidate_digest, "profile": profile, "locks": locks }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_build_identity() {
        let case: Value =
            serde_json::from_str(include_str!("../../../kernel/src/build-identity-case.json"))
                .unwrap();
        let project = &case["project"];
        let scope = &case["scope"];
        let candidate = candidate_digest(
            scope["ownerId"].as_str().unwrap(),
            project,
            &scope["modules"],
        )
        .unwrap();
        assert_eq!(candidate, case["candidateDigest"]);
        assert_eq!(
            input_digest(&candidate, project, &case["profile"]).unwrap(),
            case["inputDigest"]
        );
    }

    #[test]
    fn canonical_json_uses_utf8_key_order_and_json_number_spelling() {
        let mut bytes = vec![];
        write_json(
            &json!({"2":1e-7,"10":0.00001,"😀":1.0,"～":-0.0}),
            &mut bytes,
        )
        .unwrap();
        assert_eq!(
            std::str::from_utf8(&bytes).unwrap(),
            r#"{"10":0.00001,"2":1e-7,"～":0,"😀":1}"#
        );
    }
}
