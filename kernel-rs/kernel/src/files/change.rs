use super::*;

pub const NOT_UPLOADER: &str = "Only the person who uploaded this file may change or delete it.";
pub const FIXED_VISIBILITY: &str = "File visibility is fixed to app-users by this app.";
pub(super) const BAD_VISIBILITY: &str = "File visibility must be private or public.";

enum Change<'a> {
    Visibility(&'a str),
    Delete,
}

pub async fn update_file(state: &AppState, headers: &HeaderMap, id: &str, visibility: Option<&str>) -> Response {
    match visibility {
        Some(value @ ("private" | "public" | "app-users")) => {
            change(state, headers, id, Change::Visibility(value)).await.into_response()
        }
        _ => error(StatusCode::BAD_REQUEST, BAD_VISIBILITY),
    }
}

pub async fn delete_file(state: &AppState, headers: &HeaderMap, id: &str) -> Response {
    change(state, headers, id, Change::Delete).await.into_response()
}

async fn change(state: &AppState, headers: &HeaderMap, id: &str, change: Change<'_>) -> Result<Json<Value>, Response> {
    let not_found = || error(StatusCode::NOT_FOUND, "File not found.");
    let deployment = files_deployment(state, headers).await?;
    let actor = signed_in_file_actor(state, &deployment, headers).await?;
    if !valid_file_id(id) {
        return Err(not_found());
    }
    let mut index = super::index::WritableFileIndex::open(state, &deployment).await?;
    let files = index.entries_mut();
    let actor_id = actor.user_id.as_str();
    let position = files.iter().position(|file| file["id"].as_str() == Some(id)).ok_or_else(not_found)?;
    if !super::FileReader::AppUser(actor_id)
        .readable(state, &deployment, &files[position])
        .await
        .map_err(|failure| super::permissions_unavailable(&failure))?
    {
        return Err(not_found());
    }
    if file_owner(&files[position]) != Some(actor_id) {
        return Err(error(StatusCode::FORBIDDEN, NOT_UPLOADER));
    }
    if super::destinations::retained(&deployment, &files[position]) {
        return Err(error(StatusCode::FORBIDDEN, "This file is retained. It cannot be deleted or change visibility."));
    }
    if files[position]["ownerOnly"] == true && matches!(&change, Change::Visibility(value) if *value != "private") {
        return Err(error(StatusCode::BAD_REQUEST, "This file is restricted to its owner."));
    }
    if let Change::Visibility(visibility) = change {
        if app_user_files(&deployment) {
            if visibility != "app-users" {
                return Err(error(StatusCode::BAD_REQUEST, FIXED_VISIBILITY));
            }
            return Ok(Json(json!({"result": file_view(&deployment, &files[position], Some(actor_id))})));
        }
        if visibility == "app-users" {
            return Err(error(StatusCode::BAD_REQUEST, BAD_VISIBILITY));
        }
    }
    let result = match change {
        Change::Visibility(visibility) => {
            files[position]["visibility"] = json!(visibility);
            file_view(&deployment, &files[position], Some(actor_id))
        }
        Change::Delete => {
            files.remove(position);
            json!({"id": id, "deleted": true})
        }
    };
    index.publish().await?;
    if matches!(change, Change::Delete)
        && let Err(e) = state.files.store.delete(&deployment.id, id).await
    {
        eprintln!("konae: could not remove the bytes of deleted file {id}: {e:#}");
    }
    Ok(Json(json!({"result": result})))
}
