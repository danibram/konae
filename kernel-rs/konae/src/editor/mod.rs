use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use axum::{
    body::{Body, HttpBody},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

const PLATFORM_PATHS: [&str; 4] = ["/mcp", "/_konae", "/oauth", "/.well-known"];

pub const EDITOR_POLICY: &str = "frame-ancestors 'none'";

const INDEX: &str = "index.html";

const IMMUTABLE: &str = "public, max-age=31536000, immutable";

pub struct Editor {
    root: PathBuf,
    host: String,
    hsts: Option<&'static str>,
}

impl Editor {
    pub fn from_env(public_origin: &str, https: bool) -> Result<Option<Self>> {
        let Some(dir) = std::env::var("KONAE_EDITOR_DIR")
            .ok()
            .filter(|value| !value.trim().is_empty())
        else {
            return Ok(None);
        };
        Self::new(PathBuf::from(dir), public_origin, https).map(Some)
    }

    pub fn new(root: PathBuf, public_origin: &str, https: bool) -> Result<Self> {
        match root.canonicalize().and_then(|root| open_build_file(&root, Path::new(INDEX))) {
            Ok(Some(_)) => {}
            Err(error) if error.kind() != ErrorKind::NotFound => anyhow::bail!(
                "KONAE_EDITOR_DIR={} cannot open index.html. {error}",
                root.display()
            ),
            _ => anyhow::bail!(
                "KONAE_EDITOR_DIR={} has no index.html. Point it at the folder `bun run build` writes, or unset it to serve no editor.",
                root.display()
            ),
        }
        let host = url::Url::parse(public_origin)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .ok_or_else(|| anyhow::anyhow!("KONAE_PUBLIC_ORIGIN={public_origin} names no host, so Konae cannot tell where the editor answers."))?;
        Ok(Self {
            root,
            host,
            hsts: https.then_some(kernel::security::HSTS),
        })
    }

    pub(crate) fn answers_host(&self, headers: &HeaderMap) -> bool {
        let host = headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .rsplit_once(':')
                    .filter(|(_, port)| port.parse::<u16>().is_ok())
                    .map_or(value, |(name, _)| name)
            })
            .map(str::to_ascii_lowercase);
        host.as_deref() == Some(self.host.as_str())
    }

    fn answers(&self, method: &Method, headers: &HeaderMap, path: &str) -> bool {
        if !matches!(*method, Method::GET | Method::HEAD) || !self.answers_host(headers) {
            return false;
        }
        !PLATFORM_PATHS.iter().any(|prefix| {
            path == *prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    async fn respond(&self, method: &Method, path: &str) -> Response {
        let head = method == Method::HEAD;
        let root = self.root.clone();
        let path = path.to_owned();
        let result =
            tokio::task::spawn_blocking(move || read_editor_response(&root, &path, head)).await;
        let mut response = match result {
            Ok(Ok(response)) => response,
            _ => kernel::error(StatusCode::NOT_FOUND, "Not found."),
        };
        if head {
            if let Some(length) = response.body().size_hint().exact() {
                response
                    .headers_mut()
                    .entry(header::CONTENT_LENGTH)
                    .or_insert(HeaderValue::from(length));
            }
            *response.body_mut() = Body::empty();
        }
        self.headers(response)
    }

    fn headers(&self, mut response: Response) -> Response {
        let headers = response.headers_mut();
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(EDITOR_POLICY));
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        if let Some(hsts) = self.hsts {
            headers.insert(header::STRICT_TRANSPORT_SECURITY, HeaderValue::from_static(hsts));
        }
        response
    }
}

fn open_build_file(root: &Path, relative: &Path) -> io::Result<Option<File>> {
    let resolved = match root.join(relative).canonicalize() {
        Ok(path) => path,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    if !resolved.starts_with(root) {
        return Err(io::Error::new(ErrorKind::PermissionDenied, "The file resolves outside the editor build."));
    }
    if !resolved.metadata()?.is_file() {
        return Ok(None);
    }
    File::open(resolved).map(Some)
}

fn read_editor_response(root: &Path, path: &str, head: bool) -> io::Result<Response> {
    let relative = Path::new(path.trim_start_matches('/'));
    if path.contains('\\')
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(ErrorKind::InvalidInput.into());
    }

    let root = root.canonicalize()?;
    let entry = if relative.as_os_str().is_empty() {
        Path::new(INDEX)
    } else {
        relative
    };
    let (mut file, entry, cache) = match open_build_file(&root, entry)? {
        Some(file) => (
            file,
            entry,
            if path.starts_with("/assets/") {
                IMMUTABLE
            } else {
                "no-cache"
            },
        ),
        None if !path.rsplit('/').next().unwrap_or_default().contains('.') => {
            let file = open_build_file(&root, Path::new(INDEX))?.ok_or(ErrorKind::NotFound)?;
            (file, Path::new(INDEX), "no-cache")
        }
        None => return Err(ErrorKind::NotFound.into()),
    };

    let (body, len) = if head {
        (Body::empty(), file.metadata()?.len())
    } else {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let len = bytes.len() as u64;
        (Body::from(bytes), len)
    };
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(kernel::content_type(&entry.to_string_lossy())),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static(cache)),
            (header::CONTENT_LENGTH, HeaderValue::from(len)),
        ],
        body,
    )
        .into_response())
}

pub async fn serve(State(editor): State<Arc<Editor>>, request: Request, next: Next) -> Response {
    if !editor.answers(request.method(), request.headers(), request.uri().path()) {
        return next.run(request).await;
    }
    editor.respond(request.method(), request.uri().path()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::any};
    use tower::ServiceExt;

    fn folder() -> PathBuf {
        let root = std::env::temp_dir().join(format!("konae-editor-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("index.html"), "<!doctype html><div id=root></div>").unwrap();
        std::fs::write(root.join("favicon.svg"), "<svg/>").unwrap();
        std::fs::write(root.join("assets/index-abc.js"), "console.log(1)").unwrap();
        std::fs::write(root.parent().unwrap().join(format!("{}-secret", root.file_name().unwrap().to_string_lossy())), "secret").unwrap();
        root
    }

    fn app(root: PathBuf) -> Router {
        let editor = Arc::new(Editor::new(root, "https://app.example.com", true).unwrap());
        Router::new()
            .fallback(any(|| async { (StatusCode::IM_A_TEAPOT, "kernel") }))
            .layer(axum::middleware::from_fn_with_state(editor, serve))
    }

    async fn get(app: &Router, method: &str, host: &str, path: &str) -> (StatusCode, HeaderMap, String) {
        let request = Request::builder().method(method).uri(path).header(header::HOST, host).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn the_editor_host_answers_its_pages_and_files() {
        let app = app(folder());
        for path in ["/", "/app/proj-1", "/platform-access", "/usage"] {
            let (status, headers, body) = get(&app, "GET", "app.example.com", path).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body.contains("id=root"), "{path}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
            assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
            assert_eq!(headers[header::CONTENT_SECURITY_POLICY], EDITOR_POLICY);
            assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(headers[header::STRICT_TRANSPORT_SECURITY], kernel::security::HSTS);
        }
        let (status, headers, body) = get(&app, "GET", "app.example.com:443", "/assets/index-abc.js").await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "console.log(1)"));
        assert_eq!(headers[header::CONTENT_TYPE], "text/javascript; charset=utf-8");
        assert_eq!(headers[header::CACHE_CONTROL], IMMUTABLE);
        let (status, headers, _) = get(&app, "GET", "APP.example.com", "/favicon.svg").await;
        assert_eq!((status, &headers[header::CONTENT_TYPE]), (StatusCode::OK, &HeaderValue::from_static("image/svg+xml")));
        let (status, _, _) = get(&app, "GET", "app.example.com", "/assets/missing.js").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn konae_paths_other_hosts_and_writes_reach_the_kernel() {
        let app = app(folder());
        for (method, host, path) in [
            ("GET", "app.example.com", "/mcp"),
            ("GET", "app.example.com", "/_konae/health"),
            ("GET", "app.example.com", "/_konae/owner/login"),
            ("GET", "app.example.com", "/oauth/authorize"),
            ("GET", "app.example.com", "/.well-known/oauth-authorization-server"),
            ("POST", "app.example.com", "/"),
            ("GET", "notes.example.com", "/"),
            ("GET", "example.com", "/p/notes"),
        ] {
            let (status, _, body) = get(&app, method, host, path).await;
            assert_eq!((status, body.as_str()), (StatusCode::IM_A_TEAPOT, "kernel"), "{method} {host}{path}");
        }
        let (status, _, body) = get(&app, "GET", "app.example.com", "/mcpanel").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("id=root"));
    }

    #[tokio::test]
    async fn a_path_never_leaves_the_editor_folder() {
        let root = folder();
        let name = root.file_name().unwrap().to_string_lossy().into_owned();
        let app = app(root);
        for path in [format!("/../{name}-secret"), format!("/assets/../../{name}-secret"), "/assets/..%2f..%2fx.js".to_owned()] {
            let (status, _, body) = get(&app, "GET", "app.example.com", &path).await;
            assert_ne!(body, "secret", "{path}");
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn head_names_the_same_representation_as_get_without_a_body() {
        let app = app(folder());
        for path in ["/", "/app/proj-1", "/assets/index-abc.js", "/assets/missing.js"] {
            let (get_status, get_headers, body) = get(&app, "GET", "app.example.com", path).await;
            let (head_status, head_headers, head_body) = get(&app, "HEAD", "app.example.com", path).await;
            assert_eq!(head_status, get_status, "{path}");
            assert!(head_body.is_empty(), "{path}");
            assert_eq!(head_headers[header::CONTENT_LENGTH], body.len().to_string(), "{path}");
            for name in [header::CONTENT_TYPE, header::CACHE_CONTROL, header::CONTENT_SECURITY_POLICY] {
                assert_eq!(head_headers.get(&name), get_headers.get(&name), "{path} {name}");
            }
        }
        let (status, _, _) = get(&app, "HEAD", "app.example.com", "/_konae/health").await;
        assert_eq!(status, StatusCode::IM_A_TEAPOT);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn editor_assets_resolve_inside_the_selected_build() {
        use std::os::unix::fs::symlink;

        let root = folder();
        let outside = root.parent().unwrap().join(format!("{}-outside", root.file_name().unwrap().to_string_lossy()));
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("fixture.txt"), "outside the build").unwrap();
        symlink(outside.join("fixture.txt"), root.join("assets/outside.txt")).unwrap();
        symlink(&outside, root.join("assets/outside")).unwrap();
        symlink(root.join("favicon.svg"), root.join("assets/icon.svg")).unwrap();
        let app = app(root.clone());
        for path in ["/assets/outside.txt", "/assets/outside/fixture.txt", "/assets/outside"] {
            let (status, _, _) = get(&app, "GET", "app.example.com", path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
        let (status, _, body) = get(&app, "GET", "app.example.com", "/assets/icon.svg").await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "<svg/>"));
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn startup_and_page_fallback_use_the_same_build_entry() {
        use std::os::unix::fs::symlink;

        let root = folder();
        let outside = root.with_extension("outside");
        std::fs::write(&outside, "outside the build").unwrap();
        let index = root.join(INDEX);
        std::fs::rename(&index, root.join("entry.html")).unwrap();
        symlink("entry.html", &index).unwrap();
        let app = app(root.clone());
        let (status, _, body) = get(&app, "GET", "app.example.com", "/app/proj-1").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("id=root"));

        std::fs::remove_file(&index).unwrap();
        symlink(&outside, &index).unwrap();
        let refused = Editor::new(root.clone(), "https://app.example.com", true).err().unwrap().to_string();
        assert!(refused.contains("cannot open index.html"), "{refused}");
        assert!(refused.contains("resolves outside the editor build"), "{refused}");
        let (status, _, _) = get(&app, "GET", "app.example.com", "/app/proj-1").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_file(&outside).unwrap();
    }

    #[test]
    fn a_folder_without_index_html_is_refused() {
        let root = std::env::temp_dir().join(format!("konae-editor-empty-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let refused = Editor::new(root, "https://app.example.com", true).err().unwrap().to_string();
        assert!(refused.contains("has no index.html"), "{refused}");
    }
}
