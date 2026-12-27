mod settings;
mod validation;
mod input;
mod release;
mod rebuild;
mod lookup;
mod live;
pub use live::LiveDeployments;
mod records;
pub(crate) use records::persist_deployment_in_switch;
mod candidate;
mod failure;
mod release_files;
mod import_staging;
pub(crate) mod publication;
pub use publication::ProjectRelease;
pub use release::deploy_project;
pub(crate) use release::{deploy_import_in_switch, staged_assets};

pub use settings::{Deployment, Settings, Installed, ReleasedSettings, KERNEL_VERSION, is_private};
pub use input::{DeployInput, ProjectInput, BuildArtifact};
pub(crate) use rebuild::activate_recovered_build;
pub use rebuild::{rebuild_deployment, rebuild_from_folder, retain_recovered_build};
pub use release::{keep_private, deploy, deploy_input, deploy_import_held, stage_local_artifact, staged_dist, staged_server, switch_dist, remove_staged_dist, remove_stale_dist};
pub use lookup::{find_project_deployment, deployment_by_id};
pub(crate) use lookup::{deployment_at_release, deployment_exists, deployment_ids, register_deployment};
pub(crate) use records::{load_catalogued_deployments, load_deployments_after_recovery, load_recovered_deployment};
pub use records::{persist_deployment, persist_folder_snapshot, persist_folder_snapshot_with_transforms, persist_release, load_deployments};
#[cfg(test)]
pub(crate) use release::FAILING_RELEASE_STEPS;
#[cfg(test)]
pub(crate) use release_files::swap_database_with;
#[cfg(any(test, feature = "testing"))]
pub use records::write_record_for_test;
#[cfg(test)]
pub(crate) use settings::released_settings;
pub(crate) use records::{Recorded, persist_settings_and_record};

pub use validation::{validate_import_release, validate_release};
pub(crate) use validation::lock_and_validate_published_folder;

pub(crate) use import_staging::stage_import_release;
