use std::sync::LazyLock;

use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use sha2::{Digest, Sha256};

use crate::state::Konae;

pub(crate) const CSS: &str =
    concat!(include_str!("../../../kernel/src/own-page/theme.generated.css"), include_str!("login.css"));

pub(crate) static STYLE_HASH: LazyLock<String> = LazyLock::new(|| {
    use base64::Engine;
    format!("'sha256-{}'", base64::engine::general_purpose::STANDARD.encode(Sha256::digest(CSS.as_bytes())))
});

pub(crate) const ICON: &str = r#"<link rel=icon href="data:image/svg+xml,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%2240%22%20height%3D%2238%22%20viewBox%3D%220%200%2040%2038%22%3E%3Cpath%20d%3D%22M0%203H25L40%2018%2025%2033H14L29%2018%2022%2011H8ZM0%2014H20L24%2018%209%2033H0L14%2018H4Z%22%20fill%3D%22%23ff5326%22%20stroke%3D%22none%22%20stroke-width%3D%221%22%2F%3E%3C%2Fsvg%3E">"#;

pub(crate) const HEADER: &str = r#"<header class=header><a class=brand href=/_konae/owner/login><svg aria-hidden=true width=28 height=27 viewBox="0 0 40 38" fill="currentColor"><path d="M0 3H25L40 18 25 33H14L29 18 22 11H8ZM0 14H20L24 18 9 33H0L14 18H4Z"/></svg>Konae</a></header>"#;

pub(crate) static LOGIN: LazyLock<String> = LazyLock::new(|| {
    include_str!("login.html")
        .replace("/*PASSKEY_SCRIPT*/", include_str!("passkeys.js"))
        .replace("/*OWNER_CSS*/", CSS)
        .replace("<!--OWNER_HEADER-->", HEADER)
        .replace("<!--OWNER_ICON-->", ICON)
});

pub fn routes() -> Router<Konae> {
    Router::new().route("/_konae/owner/fonts/{name}", get(font))
}

async fn font(State(state): State<Konae>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    if !super::oauth::valid_owner_host(&state, &headers).await {
        return StatusCode::FORBIDDEN.into_response();
    }
    kernel::own_page::font_response(&name)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn owner_fonts_use_the_shared_response_after_the_host_check() {
        use axum::{
            body::{Body, to_bytes},
            http::{Request, header},
        };
        use kernel::{accounts::tests::fixture, auth::Verification};
        use tower::ServiceExt;

        let fixture = fixture(Verification::Local, false);
        let router = routes().with_state(Konae::for_test(fixture.state.clone()));
        let get = |host, name| {
            router.clone().oneshot(
                Request::builder()
                    .uri(format!("/_konae/owner/fonts/{name}"))
                    .header(header::HOST, host)
                    .body(Body::empty())
                    .unwrap(),
            )
        };

        let (name, bytes) = kernel::own_page::FONTS[0];
        let response = get("localhost", name).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "font/woff2");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "public, max-age=604800");
        assert_eq!(to_bytes(response.into_body(), bytes.len()).await.unwrap().as_ref(), bytes);
        assert_eq!(get("localhost", "unknown.woff2").await.unwrap().status(), StatusCode::NOT_FOUND);
        assert_eq!(get("other.example.test", name).await.unwrap().status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn the_style_hash_covers_the_stylesheet() {
        use base64::Engine;
        let digest = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(CSS.as_bytes()));
        assert_eq!(*STYLE_HASH, format!("'sha256-{digest}'"));
        for (file, _) in kernel::own_page::FONTS {
            assert!(CSS.contains(&format!("/_konae/owner/fonts/{file}")), "{file} is served but unused");
        }
    }

    #[test]
    fn the_token_form_offers_three_durations_with_one_day_as_default() {
        let page = LOGIN.as_str();
        let select = page
            .split(r#"<select class="select" id="ttl">"#)
            .nth(1)
            .and_then(|rest| rest.split("</select>").next())
            .expect("the token form has a duration select");
        let options: Vec<&str> = select.split("<option").skip(1).collect();
        assert_eq!(options.len(), 3, "{select}");
        for (option, (seconds, label)) in
            options.iter().zip([("86400", "1 day"), ("604800", "7 days"), ("2592000", "30 days")])
        {
            assert!(
                option.contains(&format!(r#"value="{seconds}""#)) && option.contains(&format!(">{label}</option>")),
                "{option}"
            );
        }
        assert!(options[0].contains("selected"), "1 day is the default");
    }
}
