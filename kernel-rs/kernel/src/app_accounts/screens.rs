//! What an app needs to draw its own access screens. Konae's pages stay in front of a private app.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{SignupMode, accounts, auth, google, passkeys, policy};
use crate::{AppState, Deployment, deployment_for, error, is_private, modules};

pub(crate) const SIGN_IN: &str = "auth/sign-in.html";
pub(crate) const INVITATION: &str = "auth/invitation.html";
pub(crate) const PASSWORD: &str = "auth/password.html";

pub(crate) fn is_screen(file: &str) -> bool {
    [SIGN_IN, INVITATION, PASSWORD].contains(&file)
}

/// Sends a visitor of a public app to the app's own screen. The browser carries an email link's fragment across.
pub(crate) async fn replaced(state: &AppState, deployment: &Deployment, screen: &str, query: &str) -> Option<Response> {
    if is_private(deployment) || crate::read_artifact(state, deployment, screen).await.is_err() {
        return None;
    }
    Some(crate::security::no_store((StatusCode::SEE_OTHER, [(header::LOCATION, format!("/{screen}{query}"))])))
}

pub(crate) fn is_sign_in(page: &str) -> bool {
    let page = page.split(['?', '#']).next().unwrap_or_default();
    page.strip_prefix('/').is_some_and(|page| page.trim_end_matches(".html") == SIGN_IN.trim_end_matches(".html"))
}

pub(crate) async fn options(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(deployment) = deployment_for(&state, &headers).await else {
        return error(StatusCode::NOT_FOUND, "Deployment not found.");
    };
    if !modules::is_on(&deployment.modules, "auth") {
        return error(StatusCode::NOT_FOUND, "Authentication is not enabled for this app.");
    }
    let password = !policy::passkeys_only(&deployment);
    let passkey = passkeys::selected_origin(&state, &deployment, &headers).is_some();
    let signup = match deployment.signup_policy.mode {
        SignupMode::Open => "open",
        SignupMode::Allowlist => "allowlist",
        SignupMode::Invitation => "invitation",
    };
    let verifies = state.accounts.verification == auth::Verification::Required;
    let email_signup = password
        && deployment.signup_policy.mode != SignupMode::Invitation
        && (!verifies || accounts::mail(&state).is_ok());
    crate::security::no_store(
        Json(json!({"result": {
            "password": password,
            "google": google::offered_here(&state, &deployment, &headers),
            "passkey": passkey,
            "signup": signup,
            "emailSignup": email_signup,
            "passkeySignup": passkey && policy::passkey_signup(&deployment),
            "verifiesEmail": verifies,
        }}))
        .into_response(),
    )
}
