use std::collections::HashMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppLock, AppState, Deployment, auth, find_project_deployment, is_private,
    persist_deployment,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignInMethod {
    Password,
    Google,
    Passkey,
}

pub fn default_sign_in_methods() -> Vec<SignInMethod> {
    vec![SignInMethod::Password]
}

pub const PASSWORD_REQUIRED: &str = "Password sign-in cannot be turned off, so every account keeps a way back in.";

pub fn sign_in_methods_from_input(methods: &[SignInMethod]) -> std::result::Result<Vec<SignInMethod>, String> {
    if methods == [SignInMethod::Passkey] { return Ok(methods.to_vec()); }
    if methods.contains(&SignInMethod::Passkey) && !mixed(methods) { return Err(PASSKEY_POLICY.into()); }
    if !methods.contains(&SignInMethod::Password) {
        return Err(PASSWORD_REQUIRED.into());
    }
    let mut result = vec![SignInMethod::Password];
    if methods.contains(&SignInMethod::Google) {
        result.push(SignInMethod::Google);
    }
    if methods.contains(&SignInMethod::Passkey) {
        result.push(SignInMethod::Passkey);
    }
    Ok(result)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignupMode {
    #[default]
    Open,

    Invitation,
    Allowlist,
    Closed,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignupPolicy {
    pub mode: SignupMode,

    #[serde(default)]
    pub allowlist: Vec<String>,
}

pub const PASSKEY_POLICY: &str =
    "Use passkeys on a private app with Auth on. Keep signup closed when passkeys are the only method.";
fn mixed(methods: &[SignInMethod]) -> bool {
    use SignInMethod::*;
    matches!(methods, [Password, Passkey] | [Password, Google, Passkey])
}

pub fn passkeys(app: &Deployment) -> bool {
    app.sign_in_methods.contains(&SignInMethod::Passkey)
}

pub fn passkeys_only(app: &Deployment) -> bool {
    app.sign_in_methods == [SignInMethod::Passkey]
}

pub fn check_passkeys(
    methods: &Value,
    private: bool,
    auth: bool,
    closed: bool,
) -> Result<(), crate::refusal::Refusal> {
    if methods
        .as_array()
        .is_some_and(|values| values.iter().any(|item| item == "passkey"))
        && !(private && auth && ((methods == &json!(["passkey"]) && closed)
            || serde_json::from_value::<Vec<SignInMethod>>(methods.clone()).is_ok_and(|m| mixed(&m))))
    {
        return Err(crate::refusal::refuse("module.requires", PASSKEY_POLICY));
    }
    Ok(())
}

pub fn check_methods(
    methods: &[SignInMethod],
    private: bool,
    auth: bool,
    policy: &SignupPolicy,
) -> anyhow::Result<()> {
    check_passkeys(
        &json!(methods),
        private,
        auth,
        policy.mode == SignupMode::Closed,
    )?;
    sign_in_methods_from_input(methods).map_err(anyhow::Error::msg)?;
    Ok(())
}

pub fn validate_app(app: &Deployment) -> anyhow::Result<()> {
    check_methods(
        &app.sign_in_methods,
        is_private(app),
        crate::modules::is_on(&app.modules, "auth"),
        &app.signup_policy,
    )?;
    if passkeys(app) {
        super::passkeys::origin(&app.url)?;
    }
    Ok(())
}

pub const MAX_ALLOWLIST_ENTRIES: usize = 100;
pub const SIGNUP_REFUSED: &str = "This app is not accepting new accounts for this email address.";

impl SignupPolicy {
    pub fn initial(visibility: &str) -> Self {
        Self {
            mode: if visibility == "public" {
                SignupMode::Open
            } else {
                SignupMode::Closed
            },
            allowlist: Vec::new(),
        }
    }

    pub fn for_republish(&self, was_private: bool, visibility: &str) -> Self {
        if !was_private && visibility == "private" && self.mode == SignupMode::Open {
            Self {
                mode: SignupMode::Closed,
                allowlist: self.allowlist.clone(),
            }
        } else {
            self.clone()
        }
    }

    pub fn from_input(mode: SignupMode, entries: &[String]) -> std::result::Result<Self, String> {
        if entries.len() > MAX_ALLOWLIST_ENTRIES {
            return Err(format!("The allowlist holds at most {MAX_ALLOWLIST_ENTRIES} entries."));
        }
        let mut allowlist: Vec<String> = Vec::new();
        for entry in entries {
            let entry = entry.trim().to_lowercase();
            if entry.is_empty() {
                continue;
            }
            let valid = match entry.strip_prefix('@') {
                Some(domain) => {
                    domain.len() <= 253
                        && domain.contains('.')
                        && !domain.starts_with('.')
                        && !domain.ends_with('.')
                        && domain
                            .bytes()
.all(|b| b.is_ascii_alphanumeric() || b"-.".contains(&b)) } None => auth::normalize_email(&entry).is_ok(), };
            if !valid {
                return Err(format!("{entry} is not an email address or an @domain entry."));
            }
            if !allowlist.contains(&entry) {
                allowlist.push(entry);
            }
        }
        Ok(Self { mode, allowlist })
    }

    pub fn allows(&self, email: &str) -> bool {
        match self.mode {
            SignupMode::Open => true,
            SignupMode::Invitation | SignupMode::Closed => false,
            SignupMode::Allowlist => {
                let Ok(email) = auth::normalize_email(email) else {
                    return false;
                };
                let domain = email.rsplit_once('@').map(|(_, domain)| domain);
                self.allowlist.iter().any(|entry| match entry.strip_prefix('@') {
                    Some(allowed) => domain == Some(allowed),
                    None => *entry == email,
                })
            }
        }
    }

    pub fn allows_invitation(&self, email: &str) -> bool {
        self.mode != SignupMode::Allowlist || self.allows(email)
    }
}

pub fn signup_policy_value(deployment: &Deployment) -> Value {
    json!({"deploymentId":deployment.id,"visibility":if is_private(deployment) { "private" } else { "public" },"mode":deployment.signup_policy.mode,"allowlist":deployment.signup_policy.allowlist})
}

pub async fn set_signup_policy(state: &AppState, id: &str, mode: SignupMode, entries: Option<Vec<String>>) -> Result<Value> {
    state.app_recovery.allow_store_change(id, "change the app signup policy")?;
    let served = |deployments: &HashMap<String, Deployment>| {
        find_project_deployment(deployments, id).ok_or_else(|| anyhow::anyhow!("The app {id} is not published."))
    };
    let current = served(&*state.deployments.read().await)?;
    let _publication = AppLock::lock_project_publication(state, &current.project_id, &current.id, true).await;
    let mut updated = served(&*state.deployments.read().await)?;
    let previous = updated.signup_policy.mode;
    let entries = entries.as_deref().unwrap_or(&updated.signup_policy.allowlist);
    updated.signup_policy = SignupPolicy::from_input(mode, entries).map_err(anyhow::Error::msg)?;
    validate_app(&updated)?;
    persist_deployment(state, &updated).await?;
    crate::deployments::register_deployment(state, &updated).await;
    let mut value = signup_policy_value(&updated);
    value["previousMode"] = json!(previous);
    Ok(value)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn changing_only_the_mode_preserves_the_allowlist_read_under_the_project_lock() -> Result<()> {
        let fixture = crate::accounts::tests::fixture(auth::Verification::Local, false);
        let state = &fixture.state;
        let mut deployment = fixture.app(crate::accounts::tests::APP_HOST).await;
        deployment.signup_policy = SignupPolicy::from_input(SignupMode::Allowlist, &["@old.example".into()])
            .map_err(anyhow::Error::msg)?;
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        let project = crate::AppLock::Project.acquire(state, &deployment.project_id, true).await;
        let change = set_signup_policy(state, &deployment.id, SignupMode::Closed, None);
        tokio::pin!(change);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(25), &mut change).await.is_err());

        deployment.signup_policy.allowlist = vec!["@new.example".into()];
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        drop(project);
        let saved = change.await?;
        assert_eq!(saved["previousMode"], "allowlist");
        assert_eq!(saved["mode"], "closed");
        assert_eq!(saved["allowlist"], json!(["@new.example"]));
        let settings = crate::Settings::read(&state.data_root, &deployment.id)?;
        assert_eq!(settings.signup_policy.mode, SignupMode::Closed);
        assert_eq!(settings.signup_policy.allowlist, ["@new.example"]);
        Ok(())
    }
}
