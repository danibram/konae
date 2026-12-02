use std::path::Path;

use anyhow::{Result, ensure};

use crate::{
    DeployInput, Deployment, auth, domain, functions, initialize_database, layout, modules,
};

use super::{
    candidate::prepare_candidate,
    failure::ReleaseFailure,
    release_files::{remove_database_files, stage_database, swap_database, write_artifact},
    validation::validate_staged,
};

pub(crate) async fn stage_import_release(
    root: &Path,
    current: &Deployment,
    rules: &domain::Rules,
    runtime: &functions::runtime::Runtime,
    verification: auth::Verification,
    input: DeployInput,
) -> Result<()> {
    let id = &current.id;
    ensure!(
        input.project.id == *id,
        "The imported release belongs to another app."
    );
    let validated = validate_staged(root, rules, current, &input)?;
    let candidate = prepare_candidate(
        input,
        validated,
        Some(current),
        current.hostname.clone(),
        current.url.clone(),
        true,
    )
    .map_err(ReleaseFailure::into_error)?;
    let artifact = candidate.input.server_artifact.as_ref();
    let _prepared = functions::prepare_artifact_for(runtime, artifact).await?;

    let deployment = &candidate.deployment;
    tokio::fs::create_dir_all(layout::data(root, id)).await?;
    let identity = layout::identity(root, id);
    if modules::is_on(&deployment.modules, "auth") && !identity.exists() {
        auth::AuthService::open_in(&identity, &auth::deployment_scope(id), verification)?;
    }

    if modules::is_on(&deployment.modules, "actions") {
        let database = layout::database(root, id);
        if !database.exists() {
            initialize_database(&database)?;
        }
        let private = layout::private(root, id);
        let staged = private.join(format!("release-{}.sqlite", deployment.artifact_version));
        let change = stage_database(
            &database,
            &staged,
            &deployment.released_schema,
            &candidate.program,
            candidate.transforms(),
            candidate.input.schema_confirmation.as_deref(),
        )?;
        if !change.statements.is_empty()
            || change
                .transformations
                .as_ref()
                .is_some_and(|items| !items.is_empty())
        {
            let replaced = private.join(format!(
                "release-{}-replaced.sqlite",
                deployment.artifact_version
            ));
            swap_database(&database, &staged, &replaced)?;
            remove_database_files(&replaced);
        }
        remove_database_files(&staged);
    }

    write_artifact(&layout::dist(root, id), &candidate.artifact_files).await?;
    functions::stage(&layout::server(root, id), artifact).await?;
    let sources = candidate.stage_sources(root).await?;
    candidate.record(root).await?;
    sources.swap().await?;
    sources.finish().await;
    Ok(())
}
