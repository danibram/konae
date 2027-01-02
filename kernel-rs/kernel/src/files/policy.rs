use super::*;

pub fn valid_file_id(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
}

pub fn file_visibility(file: &Value) -> &'static str {
    if file.get("visibility").and_then(Value::as_str) == Some("public") { "public" } else { "private" }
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

#[derive(Debug)]
pub(super) enum ReadAccess {
    AuthenticationRequired,
    NotFound,
}

impl ReadAccess {
    pub(super) fn into_response(self) -> Response {
        match self {
            Self::AuthenticationRequired => error(StatusCode::UNAUTHORIZED, "authentication-required"),
            Self::NotFound => error(StatusCode::NOT_FOUND, "File not found."),
        }
    }
}

impl<'a> FileReader<'a> {
    pub(super) fn session(actor: Option<&'a crate::auth::AuthUser>) -> Self {
        Self::from_actor_id(actor.map(|user| user.user_id.as_str()))
    }

    pub(super) fn from_actor_id(actor: Option<&'a str>) -> Self {
        actor.map_or(Self::Visitor, Self::AppUser)
    }

    pub(super) fn admit(self, deployment: &Deployment) -> Result<(), ReadAccess> {
        match self {
            Self::Visitor if is_private(deployment) => Err(ReadAccess::AuthenticationRequired),
            Self::ApiKey(_) if app_user_files(deployment) => Err(ReadAccess::NotFound),
            _ => Ok(()),
        }
    }

    pub(super) fn can_read(self, deployment: &Deployment, file: &Value) -> bool {
        if file.get(super::FILE_DESTINATION).is_some() {
            return false;
        }
        match self {
            Self::Visitor => file_readable(deployment, file, None),
            Self::AppUser(id) => file_readable(deployment, file, Some(id)),
            Self::ApiKey(scopes) => {
                let visibility = file_visibility(file);
                file["ownerOnly"] != true
                    && (file_readable(deployment, file, None) || scopes.iter().any(|scope| scope == visibility))
            }
        }
    }

    pub(super) async fn readable(
        self,
        state: &AppState,
        deployment: &Deployment,
        file: &Value,
    ) -> anyhow::Result<bool> {
        match file.get(super::FILE_DESTINATION) {
            None => Ok(self.can_read(deployment, file)),
            Some(destination) => match self {
                Self::AppUser(actor) => super::destinations::readable(state, deployment, actor, destination).await,
                _ => Ok(false),
            },
        }
    }
}

pub fn file_readable(deployment: &Deployment, file: &Value, actor_id: Option<&str>) -> bool {
    if file.get(super::FILE_DESTINATION).is_some() {
        return false;
    }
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
    redact_file_view(deployment, &mut view, actor_id);
    view
}

pub(super) fn redact_file_view(deployment: &Deployment, view: &mut Value, actor_id: Option<&str>) {
    let hide_owner = file_owner(view) != actor_id;
    if super::destinations::retained(deployment, view) {
        view["retained"] = json!(true);
    }
    if let Some(object) = view.as_object_mut() {
        object.remove("url");
        object.remove("sha256");
        object.remove("ftpsUploadId");
        object.remove(crate::file_intake::retained::MARKER);
        object.remove(super::save::SAVE_KEY);
        object.remove(super::save::SAVE_FINGERPRINT);
        if let Some(binding) = object.remove(super::FILE_DESTINATION)
            && let Some(id) = binding["id"].as_str()
        {
            object.insert("destination".into(), json!(id));
        }
        if app_user_files(deployment) && object.get("ownerOnly").and_then(Value::as_bool) != Some(true) {
            object.insert("visibility".into(), json!("app-users"));
        }
        if hide_owner {
            object.remove("ownerId");
        }
    }
}

pub(crate) const INVALID_FOLDER: &str =
    "A file folder must be a relative path of up to 256 ASCII letters, digits, dots, underscores, hyphens and slashes.";

pub(crate) fn valid_folder(folder: &str) -> bool {
    folder.is_empty()
        || (folder.len() <= 256
            && crate::safe_relative_path(folder)
            && folder.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/')))
}
