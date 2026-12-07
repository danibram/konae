use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use kernel::{functions, modules};
use serde_json::{Value, json};

use super::{SERVER_MANIFEST, tree::Files};
use crate::builds::jobs::Lease;

pub(super) fn static_paths(project: &Value, files: &Files) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for path in files.keys() {
        let Some(path) = path.strip_prefix("dist/") else {
            ensure!(path.starts_with("server/"), "Invalid artifact tree.");
            continue;
        };
        ensure!(
            !kernel::artifact::kernel_path(path)
                && path != "mcp"
                && !["oauth", ".well-known"].iter().any(|prefix| {
                    path == *prefix
                        || path
                            .strip_prefix(prefix)
                            .is_some_and(|tail| tail.starts_with('/'))
                })
                && !(["search.json", "crons.json"].contains(&path)
                    && project["files"].get(path).is_some()),
            "Invalid or reserved artifact path."
        );
        paths.push(path.to_owned());
    }
    ensure!(
        files
            .get("dist/index.html")
            .is_some_and(|html| !html.is_empty()),
        "Invalid Build Artifact."
    );
    ensure!(
        paths.len() <= super::tree::MAX_STATIC_FILES,
        "Artifact has too many files."
    );
    kernel::artifact::check_routing(&project["manifest"]).map_err(anyhow::Error::msg)?;
    Ok(paths)
}

pub(super) fn static_artifact(files: &Files, paths: &[String]) -> Value {
    let mut contents = BTreeMap::new();
    let mut encodings = BTreeMap::new();
    for path in paths {
        let bytes = &files[&format!("dist/{path}")];
        let text = match std::str::from_utf8(bytes) {
            Ok(text) => text.to_owned(),
            Err(_) => {
                encodings.insert(path, "base64");
                STANDARD.encode(bytes)
            }
        };
        contents.insert(path, text);
    }
    json!({"version":1,"entrypoint":"index.html","files":contents,"encodings":encodings})
}

pub(super) fn server_artifact(
    project: &Value,
    frozen_modules: &Value,
    files: &Files,
    paths: &[String],
) -> Result<Option<functions::ServerArtifact>> {
    let source_files: HashMap<String, String> = serde_json::from_value(project["files"].clone())?;
    let manifest = functions::read_sources(
        source_files.get("functions.json").map(String::as_str),
        source_files.get("crons.json").map(String::as_str),
    )?;
    let server_files = files.iter().filter(|(path, _)| path.starts_with("server/"));
    let Some(raw_manifest) = files.get(SERVER_MANIFEST) else {
        ensure!(
            server_files.count() == 0,
            "Server directory contains a missing or undeclared file."
        );
        functions::validate_artifact(manifest.as_ref(), None)?;
        return Ok(None);
    };
    let published: functions::Published = serde_json::from_slice(raw_manifest)?;
    let bundles = server_files
        .filter(|(path, _)| path.as_str() != SERVER_MANIFEST)
        .map(|(path, bytes)| {
            let name = path
                .strip_prefix("server/")
                .and_then(|path| path.strip_suffix(".mjs"))
                .context("Server directory contains a missing or undeclared file.")?;
            let bundle = std::str::from_utf8(bytes)
                .with_context(|| format!("{path} must contain UTF-8 ESM."))?;
            Ok((name.to_owned(), bundle.to_owned()))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let artifact = functions::ServerArtifact {
        version: published.version,
        abi: published.abi.clone(),
        manifest: published.manifest.clone(),
        bundles,
    };
    let verified = functions::validate_artifact(manifest.as_ref(), Some(&artifact))?
        .context("Invalid server manifest file.")?;
    ensure!(
        published.hashes == verified.hashes,
        kernel::refusal::refuse(
            "function.artifact-digest",
            "Server Artifact hashes do not match its bundles.",
        )
    );
    let actions = source_files
        .get("actions.json")
        .map(|text| serde_json::from_str::<Value>(text))
        .transpose()?
        .unwrap_or_else(|| json!({"actions":{}}));
    let mut modules = function_modules(project, frozen_modules, &source_files, files)?;
    functions::enable_cron_modules(&mut modules, Some(&verified.manifest));
    functions::validate_function_sources(&verified.manifest, &source_files)?;
    functions::validate(
        &verified.manifest,
        &source_files.keys().cloned().collect(),
        &modules,
        &actions["actions"],
        paths,
    )?;
    ensure!(
        serde_json::to_vec_pretty(&verified)? == *raw_manifest,
        "Server manifest must use the canonical Functions format."
    );
    Ok(Some(artifact))
}

fn function_modules(
    project: &Value,
    frozen: &Value,
    source_files: &HashMap<String, String>,
    files: &Files,
) -> Result<BTreeMap<String, Value>> {
    let modules: BTreeMap<String, Value> = serde_json::from_value(frozen.clone())?;
    if !modules.is_empty() {
        return Ok(modules);
    }
    let initial: Option<BTreeMap<String, Value>> =
        serde_json::from_value(project["initialSettings"]["modules"].clone())?;
    let static_bytes = || {
        files
            .iter()
            .filter(|(path, _)| path.starts_with("dist/"))
            .map(|(_, bytes)| bytes.as_slice())
    };
    let source_bytes = || source_files.values().map(String::as_bytes);
    let uses_ftps_member = source_files
        .get(kernel::ftps_declaration::DECLARATION_FILE)
        .map(|raw| kernel::ftps_declaration::validate_declaration(raw))
        .transpose()?
        .is_some_and(|declaration| {
            declaration.destinations.values().any(|destination| {
                destination.kind == kernel::ftps_declaration::DestinationKind::Member
            })
        });
    let uses_files = modules::artifact_uses_files(static_bytes())
        || modules::sources_use_files(source_bytes())
        || project["manifest"]["fileAccess"] == "app-users"
        || uses_ftps_member;
    let uses_auth = modules::artifact_uses_auth(static_bytes())
        || modules::sources_use_auth(source_bytes())
        || project["manifest"]["visibility"] != "public"
        || !project["initialSettings"]["signupPolicy"].is_null();
    let mut result =
        modules::initial_for_release(initial.as_ref(), uses_files, uses_auth, false, false);
    let named_sources = source_files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_bytes()));
    if initial
        .as_ref()
        .is_none_or(|modules| !modules.contains_key("actions"))
        && (modules::named_sources_use_actions(named_sources)
            || source_files.contains_key("search.json"))
    {
        result
            .get_mut("actions")
            .context("Actions module is unavailable.")?["on"] = json!(true);
    }
    Ok(result)
}

pub(crate) fn collect_dependencies(lease: &Lease, diff: &Value) -> Result<Value> {
    ensure!(
        lease.operation["kind"] == "dependencies",
        "Expected a dependency edit."
    );
    let prefix = match lease.operation["root"].as_str() {
        Some("app") => "",
        Some("app/build") => "build/",
        _ => anyhow::bail!("Unknown dependency root."),
    };
    let manifest_path = format!("{prefix}package.json");
    let lock_path = format!("{prefix}package-lock.json");
    let files = diff["files"]
        .as_object()
        .context("Invalid dependency edit files.")?;
    ensure!(
        diff.as_object().is_some_and(|object| object.len() == 1)
            && files
                .keys()
                .all(|path| path == &manifest_path || path == &lock_path),
        "Dependency edit includes an unexpected path."
    );
    let mut sources = kernel::sources::decode_document(&lease.snapshot)?;
    let mut changed = BTreeMap::new();
    let mut bytes = 0;
    for (path, value) in files {
        let text = value
            .as_str()
            .context("Dependency edit files must contain JSON text.")?;
        bytes += text.len();
        ensure!(
            bytes <= kernel::sources::MAX_BYTES,
            "Dependency edit exceeds the source size limit."
        );
        if sources
            .get(path)
            .is_none_or(|previous| previous != text.as_bytes())
        {
            sources.insert(path.clone(), text.as_bytes().to_vec());
            changed.insert(path, text);
        }
    }
    kernel::sources::check_files(&sources)?;
    let package = lease.operation["package"]
        .as_str()
        .context("Missing dependency name.")?;
    let version = lease.operation["version"]
        .as_str()
        .context("Missing dependency version.")?;
    let manifest: Value = serde_json::from_slice(
        sources
            .get(&manifest_path)
            .context("Dependency edit requires package.json.")?,
    )?;
    let lock: Value = serde_json::from_slice(
        sources
            .get(&lock_path)
            .context("Dependency edit requires package-lock.json.")?,
    )?;
    ensure!(
        manifest.is_object() && matches!(lock["lockfileVersion"].as_u64(), Some(2 | 3)),
        "Dependency edit files must contain JSON objects."
    );
    let locked_root = &lock["packages"][""];
    let groups = [
        "dependencies",
        "devDependencies",
        "optionalDependencies",
        "peerDependencies",
    ];
    ensure!(
        groups
            .iter()
            .any(|group| manifest[group][package] == version
                && locked_root[group][package] == version)
            && lock["packages"][format!("node_modules/{package}")]["version"] == version,
        "Dependency edit did not lock the requested package version."
    );
    Ok(json!({"dependencyDiff":{"files":changed}}))
}
