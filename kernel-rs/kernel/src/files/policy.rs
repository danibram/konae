use super::*;

pub fn valid_file_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

pub fn file_visibility(file: &Value) -> &'static str {
    if file.get("visibility").and_then(Value::as_str) == Some("public") {
        "public"
    } else {
        "private"
    }
}

pub fn file_owner(file: &Value) -> Option<&str> {
    file.get("ownerId").and_then(Value::as_str)
}

pub fn app_user_files(deployment: &Deployment) -> bool {
    deployment.modules.get("files").is_some_and(|state| state["fileAccess"] == "app-users")
}

#[derive(Clone, Copy)]
pub(crate) enum FileReader<'a> {
    Visitor,
    AppUser(&'a str),
    ApiKey(&'a [String]),
}

impl<'a> FileReader<'a> {
    pub(super) fn session(actor: Option<&'a crate::auth::AuthUser>) -> Self {
        actor.map_or(Self::Visitor, |user| Self::AppUser(&user.user_id))
    }

    pub(super) fn admit(self, deployment: &Deployment) -> Result<(), Response> {
        match self {
            Self::Visitor if is_private(deployment) => {
                Err(error(StatusCode::UNAUTHORIZED, "authentication-required"))
            }
            Self::ApiKey(_) if app_user_files(deployment) => {
                Err(error(StatusCode::NOT_FOUND, "File not found."))
            }
            _ => Ok(()),
        }
    }

    pub(super) fn can_read(self, deployment: &Deployment, file: &Value) -> bool {
        match self {
            Self::Visitor => file_readable(deployment, file, None),
            Self::AppUser(id) => file_readable(deployment, file, Some(id)),
            Self::ApiKey(scopes) => {
                let visibility = file_visibility(file);
                file["ownerOnly"] != true
                    && (file_readable(deployment, file, None)
                        || scopes.iter().any(|scope| scope == visibility))
            }
        }
    }

}

pub fn file_readable(deployment: &Deployment, file: &Value, actor_id: Option<&str>) -> bool {
    if file.get("ownerOnly").and_then(Value::as_bool) == Some(true) {
        return actor_id.is_some() && file_owner(file) == actor_id;
    }
    if app_user_files(deployment) {
        return actor_id.is_some();
    }
    if file_visibility(file) == "public" {
        return !is_private(deployment) || actor_id.is_some();
    }
    actor_id.is_some() && file_owner(file) == actor_id
}

pub fn file_view(deployment: &Deployment, file: &Value, actor_id: Option<&str>) -> Value {
    let mut view = file.clone();
    if let Some(object) = view.as_object_mut() {
        object.remove("url");
        object.remove("sha256");
        object.remove("ftpsUploadId");
        if app_user_files(deployment) && file.get("ownerOnly").and_then(Value::as_bool) != Some(true) {
            object.insert("visibility".into(), json!("app-users"));
        }
        if file_owner(file) != actor_id {
            object.remove("ownerId");
        }
    }
    view
}
