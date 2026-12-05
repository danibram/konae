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
        Some(value @ ("private" | "public" | "app-users")) => change(state, headers, id, Change::Visibility(value)).await,
        _ => error(StatusCode::BAD_REQUEST, BAD_VISIBILITY),
    }
}

pub async fn delete_file(state: &AppState, headers: &HeaderMap, id: &str) -> Response {
    change(state, headers, id, Change::Delete).await
}

async fn change(state: &AppState, headers: &HeaderMap, id: &str, change: Change<'_>) -> Response {
    let not_found = || error(StatusCode::NOT_FOUND, "File not found.");
    let Some(deployment) = deployment_for(state, headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if let Err(refused) = modules::require_on(&deployment.modules, "files") { return refusal_error(&refused); }
    let actor = match authenticate_deployment(state, &deployment, headers).await {
        Ok(Some(actor)) => actor,
        Ok(None) => return error(StatusCode::UNAUTHORIZED, "authentication-required"),
        Err(response) => return response,
    };
    if !valid_file_id(id) {
        return not_found();
    }
    let mut index = match super::index::WritableFileIndex::open(state, &deployment).await {
        Ok(index) => index,
        Err(response) => return response,
    };
    let files = &mut index.files;
    let actor_id = actor.user_id.as_str();
    let Some(position) = files.iter().position(|file| file["id"].as_str() == Some(id)) else {
        return not_found();
    };
    if !super::FileReader::AppUser(actor_id).readable(state, &deployment, &files[position]).await {
        return not_found();
    }
    if file_owner(&files[position]) != Some(actor_id) {
        return error(StatusCode::FORBIDDEN, NOT_UPLOADER);
    }
    if files[position]["ownerOnly"] == true && matches!(&change, Change::Visibility(value) if *value != "private") {
        return error(StatusCode::BAD_REQUEST, "This file is restricted to its owner.");
    }
    if let Change::Visibility(visibility) = change {
        if app_user_files(&deployment) {
            if visibility != "app-users" {
                return error(StatusCode::BAD_REQUEST, FIXED_VISIBILITY);
            }
            return Json(json!({"result": file_view(&deployment, &files[position], Some(actor_id))})).into_response();
        }
        if visibility == "app-users" {
            return error(StatusCode::BAD_REQUEST, BAD_VISIBILITY);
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
    if let Err(response) = index.publish().await {
        return response;
    }
    if matches!(change, Change::Delete) {
        if let Err(e) = state.files.store.delete(&deployment.id, id).await {
            eprintln!("konae: could not remove the bytes of deleted file {id}: {e:#}");
        }
    }
    Json(json!({"result": result})).into_response()
}
