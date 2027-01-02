mod input;
mod live;
mod lookup;
mod rebuild;
mod release;
mod settings;
mod validation;
pub use live::LiveDeployments;
mod records;
pub(crate) use records::persist_deployment_in_switch;
mod candidate;
mod failure;
mod import_staging;
pub(crate) mod publication;
mod release_files;
pub use publication::ProjectRelease;
pub use release::deploy_project;
pub(crate) use release::{deploy_import_in_switch, staged_assets};

pub use input::{BuildArtifact, DeployInput, ProjectInput};
pub(crate) use lookup::{deployment_at_release, deployment_exists, deployment_ids, register_deployment};
pub use lookup::{deployment_by_id, find_project_deployment};
pub(crate) use rebuild::activate_recovered_build;
pub use rebuild::{rebuild_deployment, rebuild_from_folder, retain_recovered_build};
#[cfg(any(test, feature = "testing"))]
pub use records::write_record_for_test;
pub(crate) use records::{Recorded, persist_settings_and_record};
pub(crate) use records::{load_catalogued_deployments, load_deployments_after_recovery, load_recovered_deployment};
pub use records::{
    load_deployments, persist_deployment, persist_folder_snapshot, persist_folder_snapshot_with_transforms,
    persist_release,
};
#[cfg(test)]
pub(crate) use release::FAILING_RELEASE_STEPS;
pub use release::{
    deploy, deploy_import_held, deploy_input, keep_private, remove_staged_dist, remove_stale_dist,
    stage_local_artifact, staged_dist, staged_server, switch_dist,
};
#[cfg(test)]
pub(crate) use release_files::swap_database_with;
#[cfg(test)]
pub(crate) use settings::released_settings;
pub use settings::{Deployment, Installed, KERNEL_VERSION, ReleasedSettings, Settings, is_private};

pub(crate) use validation::lock_and_validate_published_folder;
pub use validation::{validate_import_release, validate_release};

pub(crate) use import_staging::stage_import_release;
