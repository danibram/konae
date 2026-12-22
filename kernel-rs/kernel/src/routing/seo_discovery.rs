use crate::{AppState, ArtifactCache, Deployment, artifact, layout, read_artifact};
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

struct Catalog {
    path: &'static str,
    file: &'static str,
    media: &'static str,
    relation: Option<&'static str>,
}

const CATALOGS: &[Catalog] = &[
    Catalog {
        path: ".well-known/api-catalog",
        file: "discovery/api-catalog.json",
        media: "application/linkset+json",
        relation: Some("api-catalog"),
    },
    Catalog {
        path: ".well-known/ai-catalog.json",
        file: "discovery/ai-catalog.json",
        media: "application/ai-catalog+json",
        relation: Some("ai-catalog"),
    },
    Catalog {
        path: ".well-known/agent-skills/index.json",
        file: "discovery/agent-skills/index.json",
        media: "application/json",
        relation: None,
    },
];

pub(crate) async fn links(state: &AppState, deployment: &Deployment) -> Option<HeaderValue> {
    let root = layout::dist(&state.data_root, &deployment.id);
    let mut links = Vec::new();
    for catalog in CATALOGS {
        if let Some(rel) = catalog.relation
            && tokio::fs::metadata(root.join(catalog.file))
                .await
                .is_ok_and(|entry| entry.is_file())
        {
            links.push(format!(r#"</{}>; rel="{rel}""#, catalog.path));
        }
    }
    if links.is_empty() {
        return None;
    }
    HeaderValue::from_str(&links.join(", ")).ok()
}

pub(crate) async fn catalog(
    state: &AppState,
    deployment: &Deployment,
    path: &str,
    headers: &HeaderMap,
    cache: &ArtifactCache,
) -> Option<Response> {
    let catalog = CATALOGS.iter().find(|catalog| catalog.path == path)?;
    let Ok(bytes) = read_artifact(state, deployment, catalog.file).await else {
        return Some(artifact::not_found_page());
    };
    let mut response = cache.respond(headers, bytes, catalog.file);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(catalog.media),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    Some(response)
}

#[derive(PartialEq)]
pub(crate) enum Format {
    Html,
    Markdown,
    Unacceptable,
}

pub(crate) fn preferred_format(headers: &HeaderMap) -> Format {
    if !headers.contains_key(header::ACCEPT) {
        return Format::Html;
    }
    let mut html = None;
    let mut markdown = None;
    let mut text = None;
    let mut any = None;
    for range in headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
    {
        let mut parts = range.split(';').map(str::trim);
        let slot = match parts
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "text/markdown" => &mut markdown,
            "text/html" => &mut html,
            "text/*" => &mut text,
            "*/*" => &mut any,
            _ => continue,
        };
        let mut quality = 1.0_f32;
        for param in parts {
            let Some((key, value)) = param.split_once('=') else {
                continue;
            };
            if key.trim().eq_ignore_ascii_case("q") {
                quality = value
                    .trim()
                    .parse()
                    .ok()
                    .filter(|q| (0.0..=1.0).contains(q))
                    .unwrap_or(0.0);
            } else if !key.trim().eq_ignore_ascii_case("charset")
                || !value.trim().trim_matches('"').eq_ignore_ascii_case("utf-8")
            {
                quality = 0.0;
                break;
            }
        }
        *slot = Some(quality.max(slot.unwrap_or(0.0)));
    }
    let fallback = text.or(any).unwrap_or(0.0);
    let html_q = html.unwrap_or(fallback);
    let md_q = markdown.unwrap_or(fallback);
    if md_q == 0.0 && html_q == 0.0 {
        Format::Unacceptable
    } else if md_q > html_q || (md_q == html_q && markdown.is_some()) {
        Format::Markdown
    } else {
        Format::Html
    }
}

fn markdown_file(page: &str, bytes: &[u8]) -> Option<String> {
    let head = super::head_content(std::str::from_utf8(bytes).ok()?);
    let href = super::document_tags(head, 0, head.len()).find_map(|tag| {
        if tag.closing || tag.name != "link" {
            return None;
        }
        let link = &head[tag.start..tag.end];
        if !super::attribute(link, "rel")?.eq_ignore_ascii_case("alternate")
            || !super::attribute(link, "type")?.eq_ignore_ascii_case("text/markdown")
        {
            return None;
        }
        super::attribute(link, "href")
    })?;
    if !href.ends_with(".md")
        || !href
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~/".contains(&b))
    {
        return None;
    }
    let base = url::Url::parse("https://app.invalid/")
        .ok()?
        .join(page)
        .ok()?;
    let target = base.join(&href).ok()?;
    let file = target.path().strip_prefix('/')?;
    (target.origin() == base.origin()
        && !artifact::kernel_path(file)
        && crate::safe_relative_path(file))
    .then(|| file.to_owned())
}

pub(crate) async fn document(
    state: &AppState,
    deployment: &Deployment,
    page: &str,
    bytes: &[u8],
    headers: &HeaderMap,
    cache: &ArtifactCache,
    html: impl FnOnce() -> Response,
) -> Response {
    use sha2::Digest;
    let Some(file) = markdown_file(page, bytes) else {
        return html();
    };
    let mut response = match preferred_format(headers) {
        Format::Markdown => match read_artifact(state, deployment, &file).await {
            Ok(body) => cache
                .for_document(deployment, sha2::Sha256::digest(&body))
                .respond(headers, body, &file),
            Err(_) => html(),
        },
        Format::Html => html(),
        Format::Unacceptable => StatusCode::NOT_ACCEPTABLE.into_response(),
    };
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Accept"));
    response
}
