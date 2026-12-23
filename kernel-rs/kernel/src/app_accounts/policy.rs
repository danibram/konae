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

    #[serde(alias = "closed")]
    Invitation,
    Allowlist,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignupPolicy {
    pub mode: SignupMode,

    #[serde(default)]
    pub allowlist: Vec<String>,

    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub passkeys: bool,
}

pub const PASSKEY_POLICY: &str =
    "Turn on Auth to use passkeys. When passkeys are the only method, set signup to invitation, or to open with passkeys: true.";
pub const PASSKEY_SIGNUP_POLICY: &str =
    "Turn on passkeys and set signup to open before letting people create an account with only a passkey.";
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

pub fn passkey_signup(app: &Deployment) -> bool {
    crate::modules::is_on(&app.modules, "auth")
        && passkeys(app)
        && app.signup_policy.mode == SignupMode::Open
        && app.signup_policy.passkeys
}

pub fn check_passkeys(
    methods: &Value,
    auth: bool,
    policy: &SignupPolicy,
) -> Result<(), crate::refusal::Refusal> {
    let on = methods
        .as_array()
        .is_some_and(|values| values.iter().any(|item| item == "passkey"));
    let signup = policy.mode == SignupMode::Open && policy.passkeys;
    if on
        && !(auth && ((methods == &json!(["passkey"]) && (signup || policy.mode == SignupMode::Invitation))
            || serde_json::from_value::<Vec<SignInMethod>>(methods.clone()).is_ok_and(|m| mixed(&m))))
    {
        return Err(crate::refusal::refuse("module.requires", PASSKEY_POLICY));
    }
    if policy.passkeys && !(on && signup) {
        return Err(crate::refusal::refuse("module.requires", PASSKEY_SIGNUP_POLICY));
    }
    Ok(())
}

pub fn check_methods(
    methods: &[SignInMethod],
    auth: bool,
    policy: &SignupPolicy,
) -> anyhow::Result<()> {
    check_passkeys(
        &json!(methods),
        auth,
        policy,
    )?;
    sign_in_methods_from_input(methods).map_err(anyhow::Error::msg)?;
    Ok(())
}

pub fn validate_app(app: &Deployment) -> anyhow::Result<()> {
    check_methods(
        &app.sign_in_methods,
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
    pub fn initial() -> Self {
        Self { mode: SignupMode::Invitation, ..Self::default() }
    }

    /// The policy of a folder saved before Konae wrote one.
    pub fn unrecorded(visibility: &str) -> Self {
        if visibility == "public" { Self::default() } else { Self::initial() }
    }

    pub fn for_republish(&self, was_private: bool, visibility: &str) -> Self {
        if !was_private && visibility == "private" && self.mode == SignupMode::Open {
            Self {
                mode: SignupMode::Invitation,
                allowlist: self.allowlist.clone(),
                passkeys: false,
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
        Ok(Self { mode, allowlist, passkeys: false })
    }

    pub fn normalized(&self) -> std::result::Result<Self, String> {
        Ok(Self { passkeys: self.passkeys, ..Self::from_input(self.mode, &self.allowlist)? })
    }

    pub fn allows(&self, email: &str) -> bool {
        match self.mode {
            SignupMode::Open => true,
            SignupMode::Invitation => false,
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
    let mut value = json!(deployment.signup_policy);
    value["deploymentId"] = json!(deployment.id);
    value["visibility"] = json!(if is_private(deployment) { "private" } else { "public" });
    value
}

pub async fn set_signup_policy(state: &AppState, id: &str, mode: SignupMode, entries: Option<Vec<String>>, passkeys: bool) -> Result<Value> {
    state.app_recovery.allow_store_change(id, "change the app signup policy")?;
    let served = |deployments: &HashMap<String, Deployment>| {
        find_project_deployment(deployments, id).ok_or_else(|| anyhow::anyhow!("The app {id} is not published."))
    };
    let current = served(&*state.deployments.read().await)?;
    let _publication = AppLock::lock_project_publication(state, &current.project_id, &current.id, true).await;
    let mut updated = served(&*state.deployments.read().await)?;
    let previous = updated.signup_policy.mode;
    let entries = entries.as_deref().unwrap_or(&updated.signup_policy.allowlist);
    updated.signup_policy = SignupPolicy { passkeys, ..SignupPolicy::from_input(mode, entries).map_err(anyhow::Error::msg)? };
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

    #[test]
    fn making_an_open_app_private_ends_passkey_signup() {
        let open = SignupPolicy { passkeys: true, ..SignupPolicy::default() };
        assert_eq!(open.normalized().unwrap(), open);
        assert_eq!(open.for_republish(false, "private"), SignupPolicy::initial());
        assert_eq!(open.for_republish(true, "private"), open);
        assert_eq!(json!(SignupPolicy::default()), json!({"mode":"open","allowlist":[]}));
    }

    #[test]
    fn a_policy_saved_as_closed_reads_as_invitation() {
        let saved: SignupPolicy = serde_json::from_value(json!({"mode":"closed","allowlist":[]})).unwrap();
        assert_eq!(saved, SignupPolicy::initial());
        assert_eq!(json!(saved)["mode"], "invitation");
        assert_eq!(SignupPolicy::unrecorded("public").mode, SignupMode::Open);
        assert_eq!(SignupPolicy::unrecorded("private"), SignupPolicy::initial());
    }

    #[tokio::test]
    async fn changing_only_the_mode_preserves_the_allowlist_read_under_the_project_lock() -> Result<()> {
        let fixture = crate::accounts::tests::fixture(auth::Verification::Local, false);
        let state = &fixture.state;
        let mut deployment = fixture.app(crate::accounts::tests::APP_HOST).await;
        deployment.signup_policy = SignupPolicy::from_input(SignupMode::Allowlist, &["@old.example".into()])
            .map_err(anyhow::Error::msg)?;
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        let project = crate::AppLock::Project.acquire(state, &deployment.project_id, true).await;
        let change = set_signup_policy(state, &deployment.id, SignupMode::Invitation, None, false);
        tokio::pin!(change);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(25), &mut change).await.is_err());

        deployment.signup_policy.allowlist = vec!["@new.example".into()];
        state.deployments.write().await.insert(deployment.hostname.clone(), deployment.clone());
        drop(project);
        let saved = change.await?;
        assert_eq!(saved["previousMode"], "allowlist");
        assert_eq!(saved["mode"], "invitation");
        assert_eq!(saved["allowlist"], json!(["@new.example"]));
        let settings = crate::Settings::read(&state.data_root, &deployment.id)?;
        assert_eq!(settings.signup_policy.mode, SignupMode::Invitation);
        assert_eq!(settings.signup_policy.allowlist, ["@new.example"]);
        Ok(())
    }
}
