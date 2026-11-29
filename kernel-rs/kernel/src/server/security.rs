
use crate::*;
use axum::middleware::Next;
use sha2::{Digest, Sha256};

const MAX_HASHED_HTML: usize = 32 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct PublicationHeaders {
    private: bool,
    seo_off: bool,
    connects: Vec<String>,
}

impl PublicationHeaders {
    pub(crate) fn from_deployment(state: &AppState, deployment: &Deployment) -> Self {
        Self {
            private: crate::is_private(deployment),
            seo_off: !crate::modules::is_on(&deployment.modules, "seo"),
            connects: if state.execution_mode.is_test() {
                Vec::new()
            } else {
                crate::calls::connects(&deployment.manifest)
            },
        }
    }
}

/// The policy for a response from an app host, given the hash sources of its
/// inline scripts.
///
/// Styles allow `'unsafe-inline'` because apps write `style="..."` attributes
/// through `innerHTML` and inline a `<style>` block; a hash cannot cover a
/// generated attribute. The starter templates load their fonts from Google
/// Fonts, so those two hosts are the only foreign origins. Images and media
/// accept `blob:` and `data:` so a page can show bytes it built itself, such
/// as a preview before upload, and apps keep small inline copies of images. `connects` are the
/// origins the manifest's `connects` adds to connect-src (ADR-0013).
pub fn app_policy(script_hashes: &[String], connects: &[String]) -> String {
    let mut script = String::from("'self'");
    for hash in script_hashes {
        script.push(' ');
        script.push_str(hash);
    }
    let mut connect = String::from("'self'");
    for origin in connects {
        connect.push(' ');
        connect.push_str(origin);
    }
    format!(
        "default-src 'self'; script-src {script}; \
         style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
         font-src 'self' data: https://fonts.gstatic.com; \
         img-src 'self' blob: data:; media-src 'self' blob: data:; \
         connect-src {connect}; form-action 'self'; frame-ancestors 'none'; \
         object-src 'none'; base-uri 'none'"
    )
}

/// The policy for an HTML page the Kernel serves on the editor host, such as
/// owner sign-in.
pub fn platform_page_policy(script_hashes: &[String]) -> String {
    let mut script = String::from("'self'");
    for hash in script_hashes {
        script.push(' ');
        script.push_str(hash);
    }
    format!(
        "default-src 'self'; script-src {script}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; connect-src 'self'; form-action 'self'; \
         frame-ancestors 'none'; object-src 'none'; base-uri 'none'"
    )
}

/// The policy for anything else on the editor host: JSON, errors and
/// discovery documents load nothing and may not be framed.
pub const PLATFORM_POLICY: &str = "default-src 'none'; frame-ancestors 'none'; base-uri 'none'";

/// The HSTS value. `includeSubDomains` makes a browser that visited the
/// installation's own host use HTTPS for app hosts under it before their
/// first visit. There is no `preload`, which is the operator's decision.
pub const HSTS: &str = "max-age=31536000; includeSubDomains";

/// The HSTS value on a custom domain. The owner's other names under it are
/// not the installation's to put on HTTPS, so it has no `includeSubDomains`.
pub const HSTS_ALIAS: &str = "max-age=31536000";

/// Whether the installation is served over HTTPS, by the same rule that picks
/// the `__Host-` cookie names.
pub fn https(state: &AppState) -> bool {
    state.public_origin.starts_with("https://")
        || state.own_origins.iter().any(|origin| origin.starts_with("https://"))
}

/// The HSTS value for a request, or none over plain HTTP.
pub fn hsts(state: &AppState, headers: &HeaderMap) -> Option<&'static str> {
    if !https(state) {
        return None;
    }
    Some(if crate::domain::is_alias_request(state, headers) { HSTS_ALIAS } else { HSTS })
}

/// The CSP hash source of every inline `<script>` in an HTML document.
///
/// The scan follows the HTML tokenizer closely enough for documents the
/// Kernel serves: a script element starts at `<script` followed by a space,
/// `/` or `>`, its start tag ends at the first `>` outside a quoted attribute
/// value, and its text ends at the next `</script`. The browser hashes the
/// text after it turns CRLF and lone CR into LF, so the scan does the same.
/// A script with `src` has no text and adds nothing.
pub fn inline_script_hashes(html: &[u8]) -> Vec<String> {
    let mut hashes = Vec::new();
    let mut cursor = 0;
    while let Some(found) = find_tag(&html[cursor..], b"<script") {
        let name_end = cursor + found + b"<script".len();
        let Some(&next) = html.get(name_end) else { break };
        if !matches!(next, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>') {
            cursor = name_end;
            continue;
        }
        let Some(tag_end) = start_tag_end(html, name_end) else { break };
        let text_start = tag_end + 1;
        let text_end = find_tag(&html[text_start..], b"</script").map_or(html.len(), |at| text_start + at);
        let text = &html[text_start..text_end];
        if !text.is_empty() {
            let digest = if memchr::memchr(b'\r', text).is_some() {
                Sha256::digest(normalize_newlines(text))
            } else {
                Sha256::digest(text)
            };
            let hash = format!("'sha256-{}'", encode_base64(&digest));
            if !hashes.contains(&hash) {
                hashes.push(hash);
            }
        }
        cursor = text_end;
    }
    hashes
}

fn find_tag(html: &[u8], tag: &[u8]) -> Option<usize> {
    memchr::memchr_iter(b'<', html).find(|&at| {
        html.get(at..at + tag.len()).is_some_and(|name| name.eq_ignore_ascii_case(tag))
    })
}

fn start_tag_end(html: &[u8], from: usize) -> Option<usize> {
    let mut quote = None;
    for (offset, &byte) in html[from..].iter().enumerate() {
        match quote {
            Some(open) if byte == open => quote = None,
            Some(_) => {}
            None if byte == b'"' || byte == b'\'' => quote = Some(byte),
            None if byte == b'>' => return Some(from + offset),
            None => {}
        }
    }
    None
}

fn normalize_newlines(text: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(text.len());
    let mut bytes = text.iter().peekable();
    while let Some(&byte) = bytes.next() {
        if byte == b'\r' {
            output.push(b'\n');
            if bytes.peek() == Some(&&b'\n') {
                bytes.next();
            }
        } else {
            output.push(byte);
        }
    }
    output
}

/// Whether a request's `Origin` belongs to an app rather than to the editor
/// host. A deployment hostname always counts. Any other host under the app
/// suffix counts too unless it is the installation's public or MCP host, or a
/// local editor name on a local installation, so a deleted app's cached page
/// gains nothing either.
pub async fn from_app_origin(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let Some(host) = url::Url::parse(origin).ok().and_then(|url| url.host_str().map(str::to_ascii_lowercase)) else {
        return false;
    };
    let configured = |value: &str| url::Url::parse(value).ok().and_then(|url| url.host_str().map(str::to_ascii_lowercase));
    let public = configured(&state.public_origin);
    let own = state.own_origins.iter().filter_map(|origin| configured(origin)).any(|own| own == host);
    // A stored record on an installation host does not make that host an app.
    let installation = public.as_deref() == Some(host.as_str()) || own;
    if installation {
        return false;
    }
    if state.deployments.read().await.contains_key(&host) || crate::domain::claimed(state, &host) {
        return true;
    }
    // The path host is `<domain>`, which holds the path addresses and the home.
    // With `KONAE_DOMAIN=localhost` it is the bare `localhost`, so it is
    // an app origin before the local-editor names below are checked.
    if crate::path::path_host(state).as_deref() == Some(host.as_str()) {
        return true;
    }
    let local = public.as_deref().is_some_and(is_local_host);
    if local && ["localhost", "127.0.0.1", "[::1]", "app.localhost"].contains(&host.as_str()) {
        return false;
    }
    let suffix = state.host_suffix.trim_start_matches('.').to_ascii_lowercase();
    !suffix.is_empty() && host.ends_with(&format!(".{suffix}"))
}

/// Adds the isolation headers to every response.
pub async fn headers(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let deployment = deployment_for_request(&state, request.headers(), request.uri().path()).await;
    let mut app = deployment.is_some();
    let mut private = deployment.as_ref().is_some_and(crate::is_private);
    let mut seo_off = deployment.as_ref().is_some_and(|deployment| !crate::modules::is_on(&deployment.modules, "seo"));
    if state.execution_mode.is_test() && app {
        request.headers_mut().remove(header::IF_NONE_MATCH);
    }
    let mut connects = if state.execution_mode.is_test() { Vec::new() } else { deployment.map(|deployment| crate::calls::connects(&deployment.manifest)).unwrap_or_default() };
    let hsts = hsts(&state, request.headers());
    let response = next.run(request).await;
    let (mut parts, body) = response.into_parts();
    if let Some(snapshot) = parts.extensions.remove::<PublicationHeaders>() {
        app = true;
        private = snapshot.private;
        seo_off = snapshot.seo_off;
        connects = snapshot.connects;
    }
    let html = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("text/html"));
    // A 304 has no body to hash, and a browser replaces the stored headers
    // with the ones a 304 sends, so a policy here would drop the page's
    // inline-script hashes. The page keeps the policy it arrived with.
    let body = if parts.headers.contains_key(header::CONTENT_SECURITY_POLICY) || parts.status == StatusCode::NOT_MODIFIED {
        body
    } else if html {
        let (hashes, body) = match axum::body::to_bytes(body, MAX_HASHED_HTML).await {
            Ok(bytes) => (inline_script_hashes(&bytes), Body::from(bytes)),
            Err(_) => {
                let mut response = error(StatusCode::INTERNAL_SERVER_ERROR, "Page is too large to serve.");
                response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
                return response;
            }
        };
        let policy = if app { app_policy(&hashes, &connects) } else { platform_page_policy(&hashes) };
        parts.headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_str(&policy).unwrap());
        body
    } else {
        let policy = if app { app_policy(&[], &connects) } else { PLATFORM_POLICY.to_owned() };
        parts.headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_str(&policy).unwrap());
        body
    };
    parts.headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    parts.headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if !app || private || (app && seo_off) {
        parts.headers.insert("x-robots-tag", HeaderValue::from_static("noindex"));
    }
    if let Some(hsts) = hsts {
        parts.headers.insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static(hsts));
    }
    Response::from_parts(parts, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_oversized_html_error_is_not_indexed_for_a_public_response() {
        let root = std::env::temp_dir().join(format!("konae-security-large-{}", uuid::Uuid::new_v4()));
        let state = AppState::for_test(&root);
        let app = axum::Router::new().route("/large", axum::routing::get(|| async {
            ([(header::CONTENT_TYPE, "text/html")], Body::from(vec![b'x'; MAX_HASHED_HTML + 1]))
        })).layer(axum::middleware::from_fn_with_state(state.clone(), headers)).with_state(state);
        use tower::ServiceExt;
        let request = Request::builder().uri("/large").header(header::HOST, "public.example").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(response.headers()["x-robots-tag"], "noindex");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    fn sha(text: &str) -> String {
        format!("'sha256-{}'", encode_base64(&Sha256::digest(text.as_bytes())))
    }

    /// A browser keeps the headers a 304 sends in place of the stored ones,
    /// so a 304 that carried a policy without the page's inline-script hashes
    /// broke every published page on its second visit.
    #[tokio::test]
    async fn a_not_modified_answer_carries_no_policy() {
        let root = std::env::temp_dir().join(format!("konae-security-304-{}", uuid::Uuid::new_v4()));
        let (state, visitor) = crate::tests::login_test_state(&root, "public").await;
        let app = axum::Router::new()
            .route("/fresh", axum::routing::get(|| async { ([(header::CONTENT_TYPE, "text/html")], "<script>window.a=1</script>") }))
            .route("/same", axum::routing::get(|| async { StatusCode::NOT_MODIFIED }))
            .layer(axum::middleware::from_fn_with_state(state.clone(), headers))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let host = visitor[header::HOST].to_str().unwrap().to_owned();
        let client = reqwest::Client::new();
        let fresh = client.get(format!("http://{address}/fresh")).header("host", &host).send().await.unwrap();
        let policy = fresh.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_owned();
        assert!(policy.contains(&sha("window.a=1")), "{policy}");
        let same = client.get(format!("http://{address}/same")).header("host", &host).send().await.unwrap();
        assert_eq!(same.status(), StatusCode::NOT_MODIFIED);
        assert!(same.headers().get(header::CONTENT_SECURITY_POLICY).is_none());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn test_mode_removes_manifest_connects_from_the_browser_policy() {
        let root = std::env::temp_dir().join(format!("konae-security-test-csp-{}", uuid::Uuid::new_v4()));
        let (mut state, visitor) = crate::tests::login_test_state(&root, "public").await;
        state.execution_mode = crate::execution::ExecutionMode::Test;
        for deployment in state.deployments.write().await.values_mut() {
            deployment.manifest["connects"] = json!(["https://outside.example"]);
        }
        let app = axum::Router::new().route("/probe", axum::routing::get(|headers: HeaderMap| async move {
            if headers.contains_key(header::IF_NONE_MATCH) { StatusCode::NOT_MODIFIED.into_response() }
            else { ([(header::CONTENT_TYPE, "text/html")], "<script>window.testMode=1</script>").into_response() }
        }))
            .layer(axum::middleware::from_fn_with_state(state.clone(), headers)).with_state(state);
        use tower::ServiceExt;
        let request = Request::builder().uri("/probe").header(header::HOST, visitor[header::HOST].clone())
            .header(header::IF_NONE_MATCH, "\"cached\"").body(Body::empty()).unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.contains("connect-src 'self';"), "{policy}");
        assert!(!policy.contains("outside.example"), "{policy}");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_stored_alias_on_an_installation_host_is_not_an_app_origin() {
        let root = std::env::temp_dir().join(format!(
            "konae-security-installation-alias-{}",
            uuid::Uuid::new_v4()
        ));
        let (base, _) = crate::tests::login_test_state(&root, "public").await;
        let state = AppState {
            public_origin: "https://editor.apps.example.com".into(),
            own_origins: vec!["https://mcp.apps.example.com".into()],
            host_suffix: "apps.example.com".into(),
            ..base
        };
        let id = "legacy";
        tokio::fs::create_dir_all(crate::layout::private(&root, id))
            .await
            .unwrap();
        tokio::fs::write(
            crate::layout::private(&root, id).join(crate::domain::RECORD_FILE),
            serde_json::to_vec(&crate::domain::Record {
                hostname: "editor.apps.example.com".into(),
                token: "legacy-token".into(),
                verified: true,
                verified_at: Some(1),
                created_at: 1,
            })
            .unwrap(),
        )
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://editor.apps.example.com"),
        );
        assert!(!from_app_origin(&state, &headers).await);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn hashes_each_inline_script_and_skips_external_ones() {
        let html = br#"<!doctype html><head><style>p{}</style></head><body><p>hi</p><script data-konae-runtime>window.a=1</script><script type="module">import x from './x.js'</script><script src="/runtime.js"></script></body>"#;
        assert_eq!(
            inline_script_hashes(html),
            vec![sha("window.a=1"), sha("import x from './x.js'")]
        );
    }

    #[test]
    fn a_document_without_inline_scripts_gets_no_hash() {
        let html = br#"<!doctype html><script src="/runtime.js"></script><script type="module" src="shell.js"></script><main>Docs</main>"#;
        assert!(inline_script_hashes(html).is_empty());
        assert!(app_policy(&[], &[]).contains("script-src 'self';"));
    }

    #[test]
    fn the_scan_matches_the_browser_on_case_quotes_and_newlines() {
        let html = b"<SCRIPT title=\"a>b\">one\r\ntwo\rthree</SCRIPT><scripts>no</scripts><script\n>four</script >";
        assert_eq!(inline_script_hashes(html), vec![sha("one\ntwo\nthree"), sha("four")]);
    }

    #[test]
    fn a_script_string_inside_a_script_does_not_open_a_second_script() {
        let html = br#"<script>const tag = "<script>"; run(tag)</script>"#;
        assert_eq!(inline_script_hashes(html), vec![sha(r#"const tag = "<script>"; run(tag)"#)]);
    }

    #[test]
    fn an_unterminated_script_hashes_to_the_end_of_the_document() {
        assert_eq!(inline_script_hashes(b"<script>tail"), vec![sha("tail")]);
        assert!(inline_script_hashes(b"<script").is_empty());
        assert!(inline_script_hashes(b"<script type='x").is_empty());
    }

    #[test]
    fn app_policy_blocks_inline_handlers_framing_and_foreign_connections() {
        let policy = app_policy(&[sha("x")], &[]);
        assert!(policy.starts_with("default-src 'self'; script-src 'self' 'sha256-"));
        assert!(!policy.contains("'unsafe-inline' 'sha256"), "script-src must not allow inline script");
        assert!(!policy.contains("unsafe-eval"));
        for directive in ["connect-src 'self';", "frame-ancestors 'none';", "object-src 'none';", "base-uri 'none'", "img-src 'self' blob: data:;"] {
            assert!(policy.contains(directive), "{directive} missing from {policy}");
        }
        assert!(platform_page_policy(&[]).contains("frame-ancestors 'none'"));
        assert!(PLATFORM_POLICY.contains("frame-ancestors 'none'"));
    }

    #[test]
    fn connects_adds_its_origins_to_connect_src_and_nothing_else() {
        let policy = app_policy(&[], &["https://api.example.com".into(), "https://inbox-1.apps.example.org".into()]);
        assert!(policy.contains("connect-src 'self' https://api.example.com https://inbox-1.apps.example.org;"), "{policy}");
        assert!(policy.contains("default-src 'self';") && policy.contains("form-action 'self';"));
    }
}
