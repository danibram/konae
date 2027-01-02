use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

use anyhow::{Context, Result};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    AppState, DeployInput, SignupPolicy, artifact, database_path, find_project_deployment, initialize_database,
};

pub async fn validate_release(
    state: &AppState,
    input: &DeployInput,
    against: Option<&Path>,
) -> Result<crate::schema_change::Change> {
    Ok(validate_candidate(state, input, against, ReleaseValidation::Publish).await?.change)
}

pub async fn validate_import_release(
    state: &AppState,
    input: &DeployInput,
    against: Option<&Path>,
) -> Result<crate::schema_change::Change> {
    Ok(validate_candidate(state, input, against, ReleaseValidation::HeldImport).await?.change)
}

#[derive(Clone, Copy)]
pub(super) enum ReleaseValidation {
    Publish,
    HeldImport,
}

pub(super) struct ValidatedRelease {
    change: crate::schema_change::Change,
    pub(super) modules: BTreeMap<String, Value>,
    pub(super) artifact_files: HashMap<String, Vec<u8>>,
    pub(super) program: crate::ActionProgram,
    pub(super) search: crate::app_data::search::Search,
    pub(super) server: Option<crate::functions::Published>,
}

pub(super) async fn validate_candidate(
    state: &AppState,
    input: &DeployInput,
    against: Option<&Path>,
    validation: ReleaseValidation,
) -> Result<ValidatedRelease> {
    let _guard = crate::AppLock::ReleaseValidation.acquire(state, &input.project.id, true).await;
    let deployments = state.deployments.read().await;
    if let Some(snapshot) = input.initial_released.as_ref().filter(|_| matches!(validation, ReleaseValidation::Publish))
    {
        anyhow::ensure!(
            !deployments.values().any(|d| d.id == input.project.id),
            "A published snapshot can only enter an existing app through project_import."
        );
        let package = input.initial_package.as_ref().context("A published snapshot requires an initial package.")?;
        anyhow::ensure!(
            package
                .manifest
                .released
                .as_ref()
                .is_some_and(|published| serde_json::to_value(published).ok() == serde_json::to_value(snapshot).ok()),
            "Published snapshot does not match the package."
        );
    }
    let existing = find_project_deployment(&deployments, &input.project.id);
    drop(deployments);
    if existing.is_none()
        && matches!(validation, ReleaseValidation::Publish)
        && let Some(package) = input.initial_package.as_ref()
        && let Some(database) = package.components.get("database")
    {
        let path = crate::transfers::transfer_path(state, database)?;
        crate::notify::validate_imported_intents(&path, &input.project.id)?;
    }
    crate::sources::check_files(&input.project.sources().map_err(anyhow::Error::msg)?)?;
    let restored = input.restored()?;
    validate_against(state, &restored, against, existing.as_ref(), input.initial_released.is_some())
}

pub(crate) async fn lock_and_validate_published_folder(
    state: &AppState,
    input: &DeployInput,
) -> Result<(crate::NamedLockGuard, Option<crate::schema_change::Change>)> {
    let _guard = crate::AppLock::ReleaseValidation.acquire(state, &input.project.id, true).await;
    let database = crate::database_lock(state, &input.project.id).await;
    let existing = find_project_deployment(&*state.deployments.read().await, &input.project.id);
    let validated = validate_against(state, input, None, existing.as_ref(), true)?;
    let same_database = existing.as_ref().is_some_and(|app| app.id == input.project.id);
    let same_target = input.initial_modules.as_ref().is_some_and(|modules| {
        crate::modules::is_on(modules, "actions")
            && crate::modules::is_on(&validated.modules, "actions")
            && crate::modules::is_on(modules, "search") == crate::modules::is_on(&validated.modules, "search")
    });
    Ok((database, (same_database && same_target).then_some(validated.change)))
}

fn validate_against(
    state: &AppState,
    input: &DeployInput,
    against: Option<&Path>,
    existing: Option<&crate::Deployment>,
    published: bool,
) -> Result<ValidatedRelease> {
    validate_release_inner(&state.data_root, &crate::domain::Rules::of(state), existing, input, published, |temp| {
        if let Some(database) = against {
            std::fs::copy(database, temp)?;
            Ok(())
        } else if let Some(deployment) = existing {
            copy_database(&database_path(state, &deployment.id), temp)
        } else if let Some(package) = input.initial_package.as_ref() {
            crate::package::copy_database(state, package, temp)
        } else {
            initialize_database(temp)
        }
    })
}

pub(super) fn validate_staged(
    root: &Path,
    rules: &crate::domain::Rules,
    existing: &crate::Deployment,
    input: &DeployInput,
) -> Result<ValidatedRelease> {
    crate::sources::check_files(&input.project.sources().map_err(anyhow::Error::msg)?)?;
    let restored = input.restored()?;
    validate_release_inner(root, rules, Some(existing), &restored, input.initial_released.is_some(), |temp| {
        copy_database(&crate::layout::database(root, &existing.id), temp)
    })
}

fn copy_database(live: &Path, temp: &Path) -> Result<()> {
    if live.try_exists()? { crate::copies::vacuum_into(live, temp) } else { initialize_database(temp) }
}

fn validate_release_inner(
    root: &Path,
    rules: &crate::domain::Rules,
    existing: Option<&crate::Deployment>,
    input: &DeployInput,
    published: bool,
    prepare_database: impl FnOnce(&Path) -> Result<()>,
) -> Result<ValidatedRelease> {
    if let Some(initial_modules) = input.initial_modules.as_ref() {
        crate::modules::validate_state(initial_modules).map_err(anyhow::Error::new)?;
    }
    if let Some(initial_package) = input.initial_package.as_ref() {
        crate::modules::validate_state(&initial_package.manifest.modules).map_err(anyhow::Error::new)?;
    }
    artifact::check_entry(&input.artifact)?;
    anyhow::ensure!(["public", "private"].contains(&input.visibility.as_str()), "Invalid visibility.");
    artifact::check_paths(&input.artifact, &input.project.files, |path| {
        path.starts_with("_konae/") || matches!(path.split('/').next(), Some("server" | "functions"))
    })?;
    let artifact_files = artifact::decode(&input.artifact).map_err(anyhow::Error::msg)?;
    let assets = crate::layout::assets(root, existing.map_or(input.project.id.as_str(), |d| &d.id));
    crate::app_folders::assets::validate_references(
        artifact_files.iter().map(|(key, bytes)| (key.as_str(), bytes.as_slice())),
        &assets,
        input.assets.as_ref(),
    )?;
    let destinations = input.project.files.get(crate::files::DECLARATION_FILE).map(String::as_str);
    let uses_files = destinations.is_some()
        || crate::modules::artifact_uses_files(artifact_files.values().map(Vec::as_slice))
        || crate::modules::sources_use_files(input.project.files.values().map(String::as_bytes))
        || input.project.manifest["fileAccess"] == "app-users";
    let uses_auth = destinations.is_some()
        || crate::modules::sources_use_auth(input.project.files.values().map(String::as_bytes))
        || crate::modules::artifact_uses_auth(artifact_files.values().map(Vec::as_slice));
    let action_files =
        input.project.files.iter().map(|(name, text)| (name.as_str(), text.as_bytes())).collect::<Vec<_>>();
    let uses_actions = destinations.is_some()
        || crate::modules::named_sources_use_actions(action_files.iter().copied())
        || input.project.files.contains_key(crate::app_data::search::FILE);
    let uses_http = crate::modules::sources_use_http(action_files.iter().copied());
    let uses_calls = crate::modules::sources_use_calls(action_files.iter().copied());
    let intake_source = input.project.files.get(crate::file_intake::DECLARATION_FILE);
    let search_source = input.project.files.get(crate::app_data::search::FILE).map(String::as_str);
    let search = crate::app_data::search::Search::parse(search_source, true)?;
    let ftps_source = input.project.files.get(crate::ftps_declaration::DECLARATION_FILE);
    let ftps_declaration =
        ftps_source.map(|source| crate::ftps_declaration::validate_declaration(source)).transpose()?;
    let uses_ftps_member =
        ftps_declaration.as_ref().is_some_and(crate::ftps_declaration::Declaration::has_member_destinations);
    let uses_files = uses_files || uses_ftps_member;
    let uses_documents = crate::modules::sources_use_documents(action_files.iter().copied());
    crate::artifact::check_routing(&input.project.manifest).map_err(anyhow::Error::msg)?;
    crate::calls::check_connects(&input.project.manifest)?;
    crate::size::check_decoded_artifact(&artifact_files).map_err(anyhow::Error::msg)?;
    crate::sources::check_files(&input.project.sources().map_err(anyhow::Error::msg)?)?;
    let empty_actions = r#"{"version":1,"actions":{}}"#;
    let actions_source = input.project.files.get("actions.json").map(String::as_str).unwrap_or(empty_actions);
    let functions = crate::functions::read_sources(
        input.project.files.get("functions.json").map(String::as_str),
        input.project.files.get("crons.json").map(String::as_str),
    )?;
    let package_modules = input.initial_package.as_ref().map(|package| &package.manifest.modules);
    let initial_modules = input.initial_modules.as_ref().or(package_modules);
    let existing_modules = existing.map(|deployment| deployment.modules.clone());
    let first_release = existing_modules.is_none();
    let needs_auth = uses_auth || input.visibility != "public" || input.initial_signup_policy.is_some();
    let mut candidate_modules = existing_modules.unwrap_or_else(|| {
        crate::modules::initial_for_release(initial_modules, uses_files, needs_auth, uses_http, uses_calls)
    });
    let package = input.initial_package.as_ref().map(|p| &p.manifest);
    let methods = existing
        .map(|d| &d.sign_in_methods)
        .or(input.initial_sign_in_methods.as_ref())
        .or_else(|| package.and_then(|m| m.sign_in_methods.as_ref()));
    let policy = existing
        .map(|d| &d.signup_policy)
        .or(input.initial_signup_policy.as_ref())
        .or_else(|| package.and_then(|m| m.signup_policy.as_ref()));
    if let Some(nested) = initial_modules.and_then(|m| m.get("auth")).and_then(|auth| auth["signInMethods"].as_array())
        && nested.iter().any(|method| method == "passkey")
    {
        anyhow::ensure!(
            methods.is_some_and(|m| json!(m) == json!(nested)),
            "Set initialSignInMethods to match the passkey methods on first publish."
        );
    }
    if let Some(methods) = methods {
        crate::app_accounts::policy::check_methods(
            methods,
            crate::modules::is_on(&candidate_modules, "auth"),
            &policy.cloned().unwrap_or_else(SignupPolicy::initial),
        )?;
        if let Some(package) = package {
            let imported = package.sign_in_methods.as_deref().unwrap_or(&[crate::SignInMethod::Password]);
            anyhow::ensure!(
                [crate::SignInMethod::Passkey, crate::SignInMethod::Password]
                    .iter()
                    .all(|m| methods.contains(m) == imported.contains(m)),
                "Imported accounts require the same sign-in method."
            );
        }
    }
    crate::functions::enable_cron_modules(&mut candidate_modules, functions.as_ref());
    if first_release {
        crate::modules::enable_inferred_modules(
            &mut candidate_modules,
            initial_modules,
            [("search", search.active()), ("actions", uses_actions)],
        );
    }
    if input.project.manifest["fileAccess"] == "app-users" {
        let files = candidate_modules.get_mut("files").expect("files is switchable");
        files["on"] = serde_json::json!(true);
        files["fileAccess"] = serde_json::json!("app-users");
    }
    if let Some(manifest) = functions.as_ref().filter(|manifest| !manifest.crons.is_empty()) {
        manifest.check_modules(&candidate_modules)?;
    }
    let uses_mcp = crate::modules::action_source_uses_mcp(actions_source.as_bytes());
    if first_release {
        crate::modules::enable_inferred_modules(&mut candidate_modules, initial_modules, [("mcp", uses_mcp)]);
    }
    for module in crate::modules::release_use_order() {
        let used = match module.as_str() {
            "files" => uses_files,
            "actions" => uses_actions,
            "http" => uses_http,
            "calls" => uses_calls,
            "mcp" => uses_mcp,
            "documents" => uses_documents,
            "file-intake" => intake_source.is_some(),
            _ => false,
        };
        if used {
            crate::modules::require_on(&candidate_modules, &module).map_err(anyhow::Error::new)?;
        }
    }
    let program = crate::action_shape::read(actions_source)?;
    let mut pinned_files = json!({});
    if let Some(source) = destinations {
        crate::files::require_destination_modules(&candidate_modules)?;
        crate::files::pin_destinations(&mut pinned_files, Some(source), &program)?;
    }
    let search = search.with_enabled(crate::modules::is_on(&candidate_modules, "search"));
    search.check_actions(&program)?;
    if let Some(raw) = intake_source {
        let declaration = crate::file_intake::validate_declaration(raw)?;
        for consumer in &declaration.consumers {
            if let Some(id) = consumer.source.strip_prefix("files:") {
                anyhow::ensure!(
                    pinned_files[crate::files::MANIFEST_KEY]["destinations"][id]["retain"] == true,
                    "File intake consumer {} requires a retained Files destination.",
                    consumer.id
                );
            }
        }
        crate::file_intake::validate_consumers(&declaration, &program)?;
        crate::file_intake::validate_function_consumers(&declaration, functions.as_ref(), ftps_declaration.as_ref())?;
    }
    if input.visibility != "public" && !crate::modules::is_on(&candidate_modules, "auth") {
        return Err(anyhow::Error::new(crate::modules::check_private_auth(false).unwrap_err()));
    }
    crate::modules::check_requirements(&candidate_modules).map_err(anyhow::Error::new)?;
    if uses_auth && !crate::modules::is_on(&candidate_modules, "auth") {
        return Err(anyhow::Error::new(crate::modules::require_on(&candidate_modules, "auth").unwrap_err()));
    }
    if uses_actions {
        crate::modules::require_on(&candidate_modules, "actions").map_err(anyhow::Error::new)?;
    }
    if let Some(manifest) = &functions {
        crate::functions::validate_function_sources(manifest, &input.project.files).map_err(anyhow::Error::new)?;
        let files = input.project.files.keys().cloned().collect();
        let actions: Value = serde_json::from_str(actions_source)?;
        let paths = input.artifact.files.keys().cloned().collect::<Vec<_>>();
        if published {
            crate::functions::validate_published(manifest, &candidate_modules, &actions["actions"], &paths)?;
        } else {
            crate::functions::validate(manifest, &files, &candidate_modules, &actions["actions"], &paths)?;
        }
    }
    let server = crate::functions::validate_artifact(functions.as_ref(), input.server_artifact.as_ref())?;
    crate::calls::check_release(rules, &*crate::http::read_secrets(root, &input.project.id)?, &program)?;
    anyhow::ensure!(
        existing.is_none() || (input.initial_signup_policy.is_none() && input.initial_package.is_none()),
        "Portable state can only be imported on the first deployment."
    );
    if let Some(policy) = input.initial_signup_policy.as_ref() {
        policy.normalized().map_err(anyhow::Error::msg)?;
    }
    let result = if crate::modules::is_on(&candidate_modules, "actions") {
        let temp = root.join(format!("validate-{}.sqlite", Uuid::new_v4()));
        crate::schema_change::plan_copy(
            &temp,
            crate::schema_change::TargetSchema {
                definition: input.project.files.get("schema.sql").map(String::as_str).unwrap_or(""),
                actions: &program,
                transforms: input.project.files.get("schema-transforms.json").map(String::as_str),
                search: &search,
            },
            |path| {
                std::fs::create_dir_all(root)?;
                prepare_database(path)
            },
        )
    } else {
        Ok(crate::schema_change::Change::default())
    };
    crate::modules::complete(&mut candidate_modules);
    Ok(ValidatedRelease { change: result?, modules: candidate_modules, artifact_files, program, search, server })
}
