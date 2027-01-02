use super::*;

mod change;
mod destinations;
mod download;
mod ftps;
mod index;
mod policy;
mod read;
mod save;
#[cfg(test)]
mod tests;
mod upload;

pub use change::{FIXED_VISIBILITY, NOT_UPLOADER, delete_file, update_file};
pub(crate) use destinations::{
    DECLARATION_FILE, FILE_DESTINATION, MANIFEST_KEY, manifest_uses_destinations, pin_destinations,
    require_destination_modules, valid_destination_reference,
};
pub(crate) use ftps::accept_ftps_staged_held;
pub use ftps::{accept_ftps_staged, ftps_upload_file_id, ftps_upload_file_id_locked, reconcile_ftps_uploads};
pub use index::{MAX_FILES, OWNER_FILES_PAGE, TOO_MANY_FILES, list_files, owner_files};
pub(crate) use index::{apply_placement_folders, list_files_in};
pub(crate) use index::{invalidate_file_index, invalidate_file_indexes};
pub(crate) use policy::FileReader;
pub(crate) use policy::{INVALID_FOLDER, valid_folder};
pub use policy::{app_user_files, file_owner, file_readable, file_view, file_visibility, valid_file_id};
pub use read::{FILE_CACHE_CONTROL, RangeNotSatisfiable, requested_range, serve_file, served_type};
pub(crate) use read::{FileReadError, FileReads, OpenFile};
pub(crate) use save::{FileSave, FileSaveOptions, SaveError};
#[cfg(any(test, feature = "testing"))]
pub use upload::upload_file;
pub use upload::{Upload, upload_body, upload_from_path};

#[cfg(test)]
use change::BAD_VISIBILITY;
use index::{check_file_room, find_file_metadata, read_file_index};

fn permissions_unavailable(failure: &anyhow::Error) -> Response {
    eprintln!("File permissions could not be read: {failure:#}");
    error(StatusCode::SERVICE_UNAVAILABLE, "The file permissions could not be read. Try again.")
}

async fn files_deployment(state: &AppState, headers: &HeaderMap) -> Result<Deployment, Response> {
    let deployment =
        deployment_for(state, headers).await.ok_or_else(|| error(StatusCode::NOT_FOUND, "Deployment not found."))?;
    modules::require_on(&deployment.modules, "files").map_err(|refused| refusal_error(&refused))?;
    Ok(deployment)
}

async fn signed_in_file_actor(
    state: &AppState,
    deployment: &Deployment,
    headers: &HeaderMap,
) -> Result<AuthUser, Response> {
    authenticate_deployment(state, deployment, headers)
        .await?
        .ok_or_else(|| error(StatusCode::UNAUTHORIZED, "authentication-required"))
}
