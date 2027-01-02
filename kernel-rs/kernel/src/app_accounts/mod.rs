pub mod accounts;
pub mod auth;
pub mod enter;
pub mod google;
pub mod invitations;

mod identity;
pub mod passkeys;
pub(crate) mod policy;
pub(crate) mod screens;
pub(crate) mod session;

pub(crate) use identity::{IdentityFailure, authenticate_session, runtime_identity};
pub use identity::{app_cookie_name, authenticate_deployment, cookie_value, open_auth};
pub use policy::{
    MAX_ALLOWLIST_ENTRIES, PASSWORD_REQUIRED, SIGNUP_REFUSED, SignInMethod, SignupMode, SignupPolicy, check_methods,
    default_sign_in_methods, set_signup_policy, sign_in_methods_from_input, signup_policy_value,
};
pub use session::{
    AuthInput, CookieSameSite, auth_error, auth_request, blocking, cleared_app_cookie, cookie_secure, http_only_cookie,
    login, logout, session, signup, too_many_attempts,
};

pub(crate) const SESSION_AND_LINK_TABLES: [&str; 5] =
    ["passkey_links", "passkey_challenges", "app_sessions", "account_challenges", "entry_links"];
