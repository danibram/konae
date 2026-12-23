pub mod accounts;
pub mod auth;
pub mod enter;
pub mod google;
pub mod invitations;

pub mod passkeys;
pub(crate) mod policy;
pub(crate) mod screens;
pub(crate) mod session;
mod identity;

pub use policy::{check_methods, SignInMethod, default_sign_in_methods, PASSWORD_REQUIRED, sign_in_methods_from_input, SignupMode, SignupPolicy, MAX_ALLOWLIST_ENTRIES, SIGNUP_REFUSED, signup_policy_value, set_signup_policy};
pub use session::{session, AuthInput, signup, login, auth_request, blocking, too_many_attempts, logout, cleared_app_cookie, cookie_secure, http_only_cookie, CookieSameSite, auth_error};
pub use identity::{open_auth, authenticate_deployment, app_cookie_name, cookie_value};
pub(crate) use identity::{IdentityFailure, authenticate_session, runtime_identity};

pub(crate) const SESSION_AND_LINK_TABLES: [&str; 5] = ["passkey_links", "passkey_challenges", "app_sessions", "account_challenges", "entry_links"];
