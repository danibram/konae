use crate::{AppState, ArtifactCache, Deployment, own_page::escape as escape_all};
use axum::{
    http::{HeaderMap, HeaderValue},
    response::Response,
};
use sha2::Digest;
use std::path::Path;

#[path = "seo_discovery.rs"]
pub(crate) mod discovery;

pub struct Address {
    pub url: String,
    pub reason: String,
}

pub fn address(state: &AppState, deployment: &Deployment) -> Address {
    let options = &deployment.modules["seo"];
    let selected = options["canonical"].as_str();
    let default = || {
        let url = crate::domain::app_url(state, deployment);
        let reason = if crate::domain::read_record(state, &deployment.id).is_some_and(|record| record.verified) {
            "Verified custom domain is the default."
        } else {
            "Generated hostname is the default."
        };
        Address { url, reason: reason.into() }
    };
    match selected {
        None => default(),
        Some("domain") => {
            if crate::domain::read_record(state, &deployment.id).is_some_and(|record| record.verified) {
                Address {
                    url: crate::domain::app_url(state, deployment),
                    reason: "Verified custom domain was chosen.".into(),
                }
            } else {
                Address {
                    reason: "Custom domain is not verified, so the generated hostname is in use.".into(),
                    ..default()
                }
            }
        }
        Some("hostname") => Address { url: deployment.url.clone(), reason: "Generated hostname was chosen.".into() },
        Some("path") => {
            let Some(origin) = &state.path_origin else {
                return Address {
                    reason: "Path address is unavailable, so the default address is in use.".into(),
                    ..default()
                };
            };
            let Some(record) = crate::path::read_record(state, &deployment.id).filter(|record| record.enabled) else {
                return Address {
                    reason: "Path address is not enabled, so the default address is in use.".into(),
                    ..default()
                };
            };
            if record.name.as_deref() == Some(crate::path::HOME_NAME) {
                Address {
                    url: format!("{}/", origin.trim_end_matches('/')),
                    reason: "Home path address was chosen.".into(),
                }
            } else {
                let segment = record.name.unwrap_or_else(|| deployment.id.clone());
                Address {
                    url: format!("{}/p/{segment}/", origin.trim_end_matches('/')),
                    reason: "Path address was chosen.".into(),
                }
            }
        }
        Some(_) => default(),
    }
}

pub fn enrich_html(html: &[u8], canonical: &str, title: &str, description: &str, image: Option<&str>) -> Vec<u8> {
    enrich_html_with(html, canonical, title, description, image, false)
}

fn enrich_html_with(
    html: &[u8],
    canonical: &str,
    title: &str,
    description: &str,
    image: Option<&str>,
    escape_entities: bool,
) -> Vec<u8> {
    let Ok(mut html) = String::from_utf8(html.to_vec()) else {
        return html.to_vec();
    };
    let head_end = head_end(&html);
    let head = html[..head_end].to_ascii_lowercase();
    let escaped = |value: &str| if escape_entities { escape_all(value) } else { escape(value) };
    let mut tags = String::new();
    if !has_value(&head, "link", "rel", "canonical") {
        tags.push_str(&format!("<link rel=\"canonical\" href=\"{}\">", escaped(canonical)));
    }
    for (key, value, tag) in [
        ("property", "og:url", format!("<meta property=\"og:url\" content=\"{}\">", escaped(canonical))),
        ("property", "og:title", format!("<meta property=\"og:title\" content=\"{}\">", escaped(title))),
        (
            "property",
            "og:description",
            format!("<meta property=\"og:description\" content=\"{}\">", escaped(description)),
        ),
        ("property", "og:type", "<meta property=\"og:type\" content=\"website\">".into()),
    ] {
        if !has_value(&head, "meta", key, value) {
            tags.push_str(&tag);
        }
    }
    if let Some(image) = image {
        if !has_value(&head, "meta", "property", "og:image") {
            let image = if image.starts_with("http://") || image.starts_with("https://") {
                image.to_owned()
            } else {
                format!("{}/{}", canonical.trim_end_matches('/'), image.trim_start_matches('/'))
            };
            tags.push_str(&format!("<meta property=\"og:image\" content=\"{}\">", escaped(&image)));
        }
    }
    if !has_value(&head, "meta", "name", "twitter:card") {
        tags.push_str(&format!(
            "<meta name=\"twitter:card\" content=\"{}\">",
            if image.is_some() { "summary_large_image" } else { "summary" }
        ));
    }
    html.insert_str(head_end, &tags);
    html.into_bytes()
}

pub fn page_html(
    html: &[u8],
    params: &serde_json::Value,
    title: &str,
    description: &str,
    image: Option<&str>,
    canonical: Option<&str>,
) -> Vec<u8> {
    let Ok(mut html) = String::from_utf8(html.to_vec()) else { return html.to_vec() };
    let escaped_title = escape_all(title);
    if let Some((start, end)) = title_span(&html) {
        html.replace_range(start..end, &escaped_title);
    } else {
        let at = head_end(&html);
        html.insert_str(at, &format!("<title>{escaped_title}</title>"));
    }
    let html = page_params_html(html.as_bytes(), params);
    let Ok(mut html) = String::from_utf8(html) else { return Vec::new() };
    if let Some(canonical) = canonical {
        for (element, key, value) in [
            ("link", "rel", "canonical"),
            ("meta", "property", "og:url"),
            ("meta", "property", "og:title"),
            ("meta", "property", "og:description"),
            ("meta", "property", "og:type"),
            ("meta", "property", "og:image"),
            ("meta", "name", "twitter:card"),
        ] {
            remove_head_tag(&mut html, element, key, value);
        }
        enrich_html_with(html.as_bytes(), canonical, title, description, image, true)
    } else {
        html.into_bytes()
    }
}

pub fn page_params_html(html: &[u8], params: &serde_json::Value) -> Vec<u8> {
    let Ok(mut html) = String::from_utf8(html.to_vec()) else { return html.to_vec() };
    let encoded = serde_json::to_string(params).unwrap_or_else(|_| "{}".into());
    let meta = format!("<meta name=\"konae-page-params\" content=\"{}\">", escape_all(&encoded));
    html.insert_str(head_end(&html), &meta);
    html.into_bytes()
}

fn remove_head_tag(html: &mut String, element: &str, key: &str, value: &str) {
    let head = &html[..head_end(html)];
    if let Some(span) = find_head_tag(head, &head.to_ascii_lowercase(), element, key, value) {
        html.replace_range(span, "");
    }
}

pub fn page_canonical(base: &str, file: &str, routing: crate::artifact::Routing) -> String {
    let mut path = file.to_owned();
    if path == "index.html" {
        path.clear();
    } else if routing == crate::artifact::Routing::Pages && path.ends_with("/index.html") {
        path.truncate(path.len() - "/index.html".len());
        path.push('/');
    } else if routing == crate::artifact::Routing::Pages && path.ends_with(".html") {
        let extensionless = path.trim_end_matches(".html");
        if !extensionless.rsplit('/').next().unwrap_or(extensionless).contains('.')
            && crate::artifact::candidates(extensionless, routing).iter().any(|candidate| candidate == file)
        {
            path = extensionless.to_owned();
        }
    }
    format!("{}{}", base.trim_end_matches('/'), if path.is_empty() { "/".into() } else { format!("/{path}") })
}

pub fn page_path_canonical(base: &str, pattern: &str, params: &serde_json::Map<String, serde_json::Value>) -> String {
    let path = pattern
        .split('/')
        .skip(1)
        .map(|segment| {
            if let Some(key) = segment.strip_prefix(':') {
                params
                    .get(key)
                    .map(|value| {
                        encode_path_value(&match value {
                            serde_json::Value::String(value) => value.clone(),
                            _ => value.to_string(),
                        })
                    })
                    .unwrap_or_default()
            } else {
                segment.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("{}/{}", base.trim_end_matches('/'), path)
}

pub fn html_response(
    deployment: &Deployment,
    candidate: &str,
    bytes: &[u8],
    address: &Address,
    headers: &HeaderMap,
    cache: &ArtifactCache,
) -> Option<Response> {
    html_response_in(None, deployment, candidate, bytes, address, headers, cache)
}

pub(super) fn html_response_in(
    data_root: Option<&Path>,
    deployment: &Deployment,
    candidate: &str,
    bytes: &[u8],
    address: &Address,
    headers: &HeaderMap,
    cache: &ArtifactCache,
) -> Option<Response> {
    if !super::serving::is_html_file(candidate) {
        return None;
    }
    let Some(title) = title(bytes) else {
        let mut response = cache.respond(headers, bytes.to_vec(), candidate);
        response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
        return Some(response);
    };
    let canonical = page_canonical(&address.url, candidate, crate::artifact::routing(&deployment.manifest));
    let description = description(bytes);
    let image = deployment.modules["seo"]["image"]
        .as_str()
        .map(|image| format!("{}/{}", address.url.trim_end_matches('/'), image.trim_start_matches('/')));
    let body = enrich_html(bytes, &canonical, &title, &description, image.as_deref());
    let option_state = serde_json::to_string(&deployment.modules["seo"]).unwrap_or_default();
    let digest = sha2::Sha256::new()
        .chain_update(&body)
        .chain_update(address.url.as_bytes())
        .chain_update(option_state.as_bytes())
        .finalize();
    let tagged = cache.for_document(deployment, digest);
    let mut response = tagged.respond(headers, body, candidate);
    if response.status().is_success() && page_template(data_root, deployment, candidate) {
        response.headers_mut().insert("x-robots-tag", HeaderValue::from_static("noindex"));
    }
    Some(response)
}

fn page_template(data_root: Option<&Path>, deployment: &Deployment, candidate: &str) -> bool {
    let program = match data_root {
        Some(root) => crate::actions::checked_program(root, deployment),
        None => crate::action_shape::read(&deployment.actions).map(std::sync::Arc::new),
    };
    program.is_ok_and(|program| {
        program.actions.values().any(|action| {
            action.page.as_ref().and_then(|page| page.get("file")).and_then(serde_json::Value::as_str)
                == Some(candidate)
        })
    })
}

pub fn robots_response(
    deployment: &Deployment,
    candidate: &str,
    bytes: Option<Vec<u8>>,
    address: &Address,
    headers: &HeaderMap,
    cache: &ArtifactCache,
    navigation: bool,
) -> Option<Response> {
    if candidate != "robots.txt" {
        return None;
    }
    let mut body = bytes.unwrap_or_else(|| b"User-agent: *\nAllow: /\n".to_vec());
    if !String::from_utf8_lossy(&body)
        .lines()
        .any(|line| line.trim_start().to_ascii_lowercase().starts_with("sitemap:"))
    {
        if !body.is_empty() && !body.ends_with(b"\n") {
            body.push(b'\n');
        }
        body.extend_from_slice(format!("Sitemap: {}/sitemap.xml\n", address.url.trim_end_matches('/')).as_bytes());
    }
    let digest = sha2::Sha256::digest([body.as_slice(), address.url.as_bytes()].concat());
    let tagged = cache.for_document(deployment, digest);
    if !navigation && crate::etag_matches(headers, &tagged.version_tag()) {
        return Some(tagged.not_modified(tagged.version_tag()));
    }
    Some(tagged.respond(&HeaderMap::new(), body, candidate))
}

pub fn sitemap_response(
    state: &AppState,
    deployment: &Deployment,
    candidate: &str,
    bytes: Option<Vec<u8>>,
    address: &Address,
    headers: &HeaderMap,
    cache: &ArtifactCache,
) -> impl std::future::Future<Output = Option<Response>> + Send {
    async move {
        if candidate != "sitemap.xml" {
            return None;
        }
        if let Some(bytes) = bytes {
            return Some(cache.respond(headers, bytes, candidate));
        }
        let root = state.data_root.clone();
        let id = deployment.id.clone();
        let db = crate::layout::database(&root, &id);
        let row_version = format!(
            "{}-{}",
            metadata_version(&db).await,
            metadata_version(&konae_backup::sqlite_files::with_suffix(&db, "-wal")).await
        );
        let options = serde_json::to_string(&deployment.modules["seo"]).unwrap_or_default();
        let key = format!("{}|{}|{}|{}|{}", deployment.artifact_version, address.url, options, row_version, candidate);
        let body = if let Some((_, body)) = sitemap_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&deployment.id)
            .filter(|(cached, _)| cached == &key)
            .cloned()
        {
            body
        } else {
            let program = crate::action_shape::read(&deployment.actions).ok();
            let mut lists = std::collections::HashMap::new();
            let mut cacheable = true;
            if let Some(program) = &program {
                let names = program
                    .actions
                    .values()
                    .filter_map(|action| action.page.as_ref()?.get("list")?.as_str())
                    .collect::<std::collections::BTreeSet<_>>();
                for name in names {
                    let Some(list) = program.actions.get(name).cloned() else { continue };
                    if !sitemap_list_cacheable(&list) {
                        cacheable = false;
                    }
                    let Ok(bindings) =
                        crate::resolve_bindings(&list, &serde_json::Value::Object(serde_json::Map::new()), None)
                    else {
                        cacheable = false;
                        continue;
                    };
                    let _database = crate::action_lock(state, &deployment.id, &list.kind).await;
                    let permit = match state.guards.statement_permit(&deployment.id).await {
                        Ok(permit) => permit,
                        Err(_) => {
                            cacheable = false;
                            continue;
                        }
                    };
                    let path = db.clone();
                    if let Ok(Ok(rows)) = tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        crate::run_query(&path, &list, bindings)
                    })
                    .await
                    {
                        lists.insert(name.to_owned(), rows);
                    } else {
                        cacheable = false;
                    }
                }
            }
            let installed = match crate::app_recovery::build::InstalledDist::open(state, deployment).await {
                Ok(installed) => installed,
                Err(failure) => {
                    eprintln!("The sitemap of {id} could not read the published build: {failure:#}");
                    return Some(crate::error(
                        axum::http::StatusCode::SERVICE_UNAVAILABLE,
                        "Published asset unavailable.",
                    ));
                }
            };
            let dist = installed.path();
            let routing = crate::artifact::routing(&deployment.manifest);
            let base = address.url.clone();
            let built =
                tokio::task::spawn_blocking(move || render_sitemap(&dist, routing, &base, program.as_ref(), lists))
                    .await
                    .ok()?;
            drop(installed);
            if cacheable {
                sitemap_cache()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(id, (key, built.clone()));
            }
            built
        };
        let digest = sha2::Sha256::digest([body.as_slice(), address.url.as_bytes()].concat());
        let tagged = cache.for_document(deployment, digest);
        Some(tagged.respond(headers, body, candidate))
    }
}

async fn metadata_version(path: &Path) -> String {
    tokio::fs::metadata(path)
        .await
        .ok()
        .map(|metadata| format!("{}:{:?}", metadata.len(), metadata.modified().ok()))
        .unwrap_or_default()
}

fn sitemap_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, Vec<u8>)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, (String, Vec<u8>)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn sitemap_list_cacheable(action: &crate::ActionDefinition) -> bool {
    !action.bindings.iter().any(|binding| binding.source == "kernel")
}

pub fn title(html: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(html);
    let (start, end) = title_span(&text)?;
    let value = text[start..end].trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn title_span(html: &str) -> Option<(usize, usize)> {
    let (start, end) = head_range(html);
    let tag = document_tags(html, start, end).find(|tag| !tag.closing && tag.name == "title")?;
    let close = html[tag.end..].to_ascii_lowercase().find("</title")?;
    Some((tag.end, tag.end + close))
}

pub fn description(html: &[u8]) -> String {
    let text = String::from_utf8_lossy(html);
    let head = head_content(&text);
    find_head_tag(head, &head.to_ascii_lowercase(), "meta", "name", "description")
        .and_then(|span| attribute(&head[span], "content"))
        .unwrap_or_default()
}

fn head_content(html: &str) -> &str {
    let (start, end) = head_range(html);
    &html[start..end]
}

fn head_end(html: &str) -> usize {
    head_range(html).1
}

struct HtmlTag {
    start: usize,
    end: usize,
    name: String,
    closing: bool,
    comment: bool,
}

fn next_tag(html: &str, from: usize) -> Option<HtmlTag> {
    let start = from + html.get(from..)?.find('<')?;
    let rest = &html[start..];
    if rest.starts_with("<!--") {
        return Some(HtmlTag {
            start,
            end: start + rest.find("-->").map_or(rest.len(), |end| end + 3),
            name: String::new(),
            closing: false,
            comment: true,
        });
    }
    let end = start + rest.find('>')? + 1;
    let body = html[start + 1..end - 1].trim_start();
    let closing = body.starts_with('/');
    let body = body.trim_start_matches('/').trim_start();
    let name = body
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric() || *character == ':' || *character == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    Some(HtmlTag { start, end, name, closing, comment: false })
}

fn raw_text_end(html: &str, from: usize, name: &str) -> Option<usize> {
    let lower = html[from..].to_ascii_lowercase();
    let start = from + lower.find(&format!("</{name}"))?;
    Some(start + html[start..].find('>')? + 1)
}

fn document_tags(html: &str, mut cursor: usize, end: usize) -> impl Iterator<Item = HtmlTag> + '_ {
    std::iter::from_fn(move || {
        while let Some(tag) = next_tag(html, cursor).filter(|tag| tag.start < end) {
            cursor = tag.end;
            if tag.comment {
                continue;
            }
            if !tag.closing && matches!(tag.name.as_str(), "script" | "style") {
                cursor = raw_text_end(html, cursor, &tag.name).unwrap_or(end).min(end);
                continue;
            }
            return Some(tag);
        }
        None
    })
}

fn head_range(html: &str) -> (usize, usize) {
    let mut start = 0;
    let mut found = false;
    for tag in document_tags(html, 0, html.len()) {
        if !found && !tag.closing && tag.name == "head" {
            start = tag.end;
            found = true;
        } else if found && tag.closing && tag.name == "head" {
            return (start, tag.start);
        } else if !found && !tag.closing && tag.name == "body" {
            return (0, tag.start);
        }
    }
    (start, html.len())
}

pub fn sitemap(
    root: &Path,
    deployment: &Deployment,
    base: &str,
    lists: std::collections::HashMap<String, Vec<serde_json::Value>>,
) -> Vec<u8> {
    let program = crate::action_shape::read(&deployment.actions).ok();
    let dist = crate::layout::dist(root, &deployment.id);
    let routing = crate::artifact::routing(&deployment.manifest);
    render_sitemap(&dist, routing, base, program.as_ref(), lists)
}

fn render_sitemap(
    dist: &Path,
    routing: crate::artifact::Routing,
    base: &str,
    program: Option<&crate::ActionProgram>,
    lists: std::collections::HashMap<String, Vec<serde_json::Value>>,
) -> Vec<u8> {
    let page_files = program
        .map(|program| {
            program
                .actions
                .values()
                .filter_map(|action| action.page.as_ref()?.get("file")?.as_str())
                .collect::<std::collections::HashSet<_>>()
        })
        .unwrap_or_default();
    let mut files = Vec::new();
    if routing == crate::artifact::Routing::Spa {
        files.push("index.html".to_owned());
    } else {
        visit_html(dist, |_, relative| files.push(relative));
    }
    files.sort();
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">",
    );
    for file in files {
        if file.eq_ignore_ascii_case("404.html")
            || crate::app_accounts::screens::is_screen(&file)
            || page_files.contains(file.as_str())
        {
            continue;
        }
        if let Ok(bytes) = std::fs::read(dist.join(&file)) {
            if title(&bytes).is_some() {
                xml.push_str(&format!("<url><loc>{}</loc></url>", escape(&page_canonical(base, &file, routing))));
            }
        }
    }
    if let Some(program) = program {
        for action in program.actions.values() {
            let Some(page) = action.page.as_ref() else { continue };
            let Some(template) = page.get("path").and_then(serde_json::Value::as_str) else { continue };
            let Some(list_name) = page.get("list").and_then(serde_json::Value::as_str) else { continue };
            let Some(_list) = program.actions.get(list_name) else { continue };
            let Some(rows) = lists.get(list_name) else { continue };
            let segments = template.trim_start_matches('/').split('/').collect::<Vec<_>>();
            for row in rows {
                let Some(row) = row.as_object() else { continue };
                let mut path = String::new();
                let mut complete = true;
                for segment in &segments {
                    path.push('/');
                    if let Some(key) = segment.strip_prefix(':') {
                        let Some(value) = row.get(key) else {
                            complete = false;
                            break;
                        };
                        path.push_str(&encode_path_value(&match value {
                            serde_json::Value::String(value) => value.clone(),
                            _ => value.to_string(),
                        }));
                    } else {
                        path.push_str(segment);
                    }
                }
                if complete {
                    xml.push_str(&format!(
                        "<url><loc>{}</loc></url>",
                        escape(&format!("{}{}", base.trim_end_matches('/'), path))
                    ));
                }
            }
        }
    }
    xml.push_str("</urlset>");
    xml.into_bytes()
}

pub(crate) fn encode_path_value(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

pub(crate) fn visit_html(root: &Path, mut visit: impl FnMut(&Path, String)) {
    fn walk(root: &Path, dir: &Path, visit: &mut impl FnMut(&Path, String)) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(root, &path, visit);
            } else if path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
                extension.eq_ignore_ascii_case("html") || extension.eq_ignore_ascii_case("htm")
            }) {
                if let Ok(relative) = path.strip_prefix(root) {
                    visit(&path, relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    walk(root, root, &mut visit);
}

fn escape(value: &str) -> String {
    let mut output = String::new();
    let mut cursor = 0;
    while cursor < value.len() {
        let rest = &value[cursor..];
        let character = rest.chars().next().unwrap();
        if character == '&' {
            let entity_end = rest.find(';').filter(|end| {
                *end > 1 && rest[1..*end].bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'#')
            });
            if let Some(end) = entity_end {
                output.push_str(&rest[..=end]);
                cursor += end + 1;
            } else {
                output.push_str("&amp;");
                cursor += 1;
            }
        } else {
            output.push_str(match character {
                '"' => "&quot;",
                '<' => "&lt;",
                '>' => "&gt;",
                '\'' => "&#39;",
                _ => {
                    output.push(character);
                    cursor += character.len_utf8();
                    continue;
                }
            });
            cursor += character.len_utf8();
        }
    }
    output
}
fn attribute(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let at = lower.find(&format!("{name}="))? + name.len() + 1;
    let quote = *tag.as_bytes().get(at)?;
    if quote != b'\'' && quote != b'"' {
        return None;
    }
    let end = tag[at + 1..].find(quote as char)? + at + 1;
    Some(tag[at + 1..end].to_owned())
}

fn has_value(head: &str, element: &str, name: &str, value: &str) -> bool {
    find_head_tag(head, head, element, name, value).is_some()
}

fn find_head_tag(
    html: &str,
    lowercase: &str,
    element: &str,
    name: &str,
    value: &str,
) -> Option<std::ops::Range<usize>> {
    let marker = format!("<{element}");
    let mut cursor = 0;
    while let Some(offset) = lowercase[cursor..].find(&marker) {
        let start = cursor + offset;
        cursor = start + lowercase[start..].find('>')? + 1;
        if attribute(&html[start..cursor], name).is_some_and(|actual| actual.eq_ignore_ascii_case(value)) {
            return Some(start..cursor);
        }
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::tests::{APP_HOST, Fixture, fixture};
    use axum::{
        body::Body,
        extract::Request,
        http::{StatusCode, header},
    };
    use tower::ServiceExt;

    async fn seo_app(actions: &str, html: &[u8]) -> Fixture {
        let app = fixture(crate::auth::Verification::Local, false);
        let mut deployment = app.app(APP_HOST).await;
        deployment.actions = actions.to_owned();
        deployment.modules.insert("seo".into(), serde_json::json!({"on": true}));
        let dist = crate::layout::dist(&app.root, &deployment.id);
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("post.html"), html).unwrap();
        crate::deployments::register_deployment(&app.state, &deployment).await;
        app
    }

    fn request(tag: Option<&HeaderValue>) -> Request {
        let mut request = Request::get("/post.html").header(header::HOST, APP_HOST);
        if let Some(tag) = tag {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        request.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn seo_html_keeps_template_policy_and_revalidates_the_rendered_document() {
        let actions = include_str!("../../../../examples/product-fit/blog/actions.json");
        let html = b"<head><title>Post</title><script>window.ready=true</script></head>";
        let app = seo_app(actions, html).await;
        let service = crate::stack(app.state.clone(), axum::Router::new());
        let first = service.clone().oneshot(request(None)).await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(first.headers()["x-robots-tag"], "noindex");
        let hash = &crate::security::inline_script_hashes(html)[0];
        assert!(first.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().contains(hash));
        let tag = first.headers()[header::ETAG].clone();
        let control = first.headers()[header::CACHE_CONTROL].clone();
        let body = axum::body::to_bytes(first.into_body(), 4096).await.unwrap();
        let mut deployment = app.app(APP_HOST).await;
        let digest = crate::digest(&[&body[..], deployment.url.as_bytes(), br#"{"on":true}"#].concat());
        assert_eq!(tag, format!("\"{}-{digest}\"", deployment.artifact_version));
        let cached = service.clone().oneshot(request(Some(&tag))).await.unwrap();
        assert_eq!(cached.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(cached.headers()[header::ETAG], tag);
        assert_eq!(cached.headers()[header::CACHE_CONTROL], control);
        assert!(axum::body::to_bytes(cached.into_body(), 0).await.unwrap().is_empty());

        deployment.actions = actions.replace("post.html", "other.html");
        deployment.modules.get_mut("seo").unwrap()["image"] = serde_json::json!("cover.jpg");
        crate::deployments::register_deployment(&app.state, &deployment).await;
        let changed = service.oneshot(request(Some(&tag))).await.unwrap();
        assert_eq!(changed.status(), StatusCode::OK);
        assert_ne!(changed.headers()[header::ETAG], tag);
        assert!(!changed.headers().contains_key("x-robots-tag"));
    }

    #[tokio::test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    async fn bench_seo_html() {
        let actions = include_str!("../../../../examples/showcase/starter/actions.json");
        let html = include_bytes!("../../../../examples/showcase/starter/index.html");
        crate::action_shape::read(actions).unwrap();
        let app = seo_app(actions, html).await;
        let service = crate::stack(app.state.clone(), axum::Router::new());
        let first = service.clone().oneshot(request(None)).await.unwrap();
        let tag = &first.headers()[header::ETAG];
        for (validator, status) in [(None, StatusCode::OK), (Some(tag), StatusCode::NOT_MODIFIED)] {
            let mut times = Vec::new();
            for iteration in 0..1100 {
                let start = std::time::Instant::now();
                let response = service.clone().oneshot(request(validator)).await.unwrap();
                assert_eq!(response.status(), status);
                if iteration >= 100 {
                    times.push(start.elapsed().as_nanos());
                }
            }
            times.sort_unstable();
            eprintln!("SEO {status} n=1000 p50={} ns p95={} ns", times[499], times[949]);
        }
    }

    #[test]
    fn adds_canonical_and_card_tags_with_escaped_app_text() {
        let html = br#"<!doctype html><html><head><title>A "small" <app> & more</title><meta name="description" content="A &amp; B"></head><body><a href="/x">x</a></body></html>"#;
        let output = String::from_utf8(enrich_html(
            html,
            "https://app.example/about",
            "A \"small\" <app> & more",
            "A & B",
            Some("https://app.example/card.png"),
        ))
        .unwrap();
        for expected in [
            r#"<link rel="canonical" href="https://app.example/about">"#,
            r#"<meta property="og:url" content="https://app.example/about">"#,
            r#"<meta property="og:title" content="A &quot;small&quot; &lt;app&gt; &amp; more">"#,
            r#"<meta property="og:description" content="A &amp; B">"#,
            r#"<meta property="og:image" content="https://app.example/card.png">"#,
            r#"<meta property="og:type" content="website">"#,
            r#"<meta name="twitter:card" content="summary_large_image">"#,
        ] {
            assert!(output.contains(expected), "missing {expected} in {output}");
        }
        assert!(output.contains("<a href=\"/x\">x</a>"));
    }

    #[test]
    fn leaves_existing_card_tags_untouched() {
        let html = br#"<html><head><title>Title</title><meta property="og:title" content="Owner title"></head><body></body></html>"#;
        let output = String::from_utf8(enrich_html(html, "https://app.example/", "Title", "", None)).unwrap();
        assert_eq!(output.matches("og:title").count(), 1);
        assert!(output.contains("content=\"Owner title\""));
    }

    #[test]
    fn canonical_pages_drop_html_suffix_and_index_names() {
        assert_eq!(
            page_canonical("https://app.example/", "index.html", crate::artifact::Routing::Pages),
            "https://app.example/"
        );
        assert_eq!(
            page_canonical("https://app.example/", "about.html", crate::artifact::Routing::Pages),
            "https://app.example/about"
        );
        assert_eq!(
            page_canonical("https://app.example/", "guide/index.html", crate::artifact::Routing::Pages),
            "https://app.example/guide/"
        );
    }

    #[test]
    fn file_canonicals_resolve_to_the_same_artifact_in_each_routing_mode() {
        for routing in [crate::artifact::Routing::Pages, crate::artifact::Routing::Spa] {
            for file in ["v1.2.html", "page.htm", "about.html", "index.html", "guide/index.html"] {
                let canonical = page_canonical("https://app.example", file, routing);
                let path = canonical.strip_prefix("https://app.example/").unwrap_or("");
                let answer = crate::artifact::candidates(path, routing);
                assert!(
                    answer.iter().any(|candidate| candidate == file),
                    "{routing:?} {file} canonicalized to {canonical}, candidates were {answer:?}"
                );
            }
        }
    }

    #[test]
    fn page_path_canonical_uses_the_sitemap_segment_encoder() {
        let params = serde_json::from_value(serde_json::json!({"slug": "c# 100%"})).unwrap();
        assert_eq!(
            page_path_canonical("https://app.example/", "/posts/:slug", &params),
            "https://app.example/posts/c%23%20100%25"
        );
    }

    #[test]
    fn sitemap_lists_bound_to_kernel_time_are_not_cached() {
        let program = crate::action_shape::read(r#"{"version":1,"actions":{"posts.page":{"kind":"query","access":"anonymous","statement":"SELECT title FROM posts WHERE publish_at <= ?1 LIMIT 1","bindings":[{"source":"kernel","field":"now"}],"page":{"path":"/posts","file":"post.html","list":"posts.published"}},"posts.published":{"kind":"query","access":"anonymous","statement":"SELECT updated FROM posts WHERE publish_at <= ?1 LIMIT 1000","bindings":[{"source":"kernel","field":"now"}]}}}"#).unwrap();
        let list = &program.actions["posts.published"];
        assert!(!sitemap_list_cacheable(list));
    }

    #[test]
    fn page_title_search_ignores_svg_titles_and_head_end_strings_in_scripts() {
        let html = br#"<html><head><script>const marker = "</head>"; window.value = "${value}";</script></head><body><svg><title>Icon</title></svg></body></html>"#;
        let output = String::from_utf8(page_html(html, &serde_json::json!({}), "Row", "", None, None)).unwrap();
        assert!(output.contains("const marker = \"</head>\"; window.value = \"${value}\";"));
        assert!(output.contains("<title>Icon</title>"));
        assert!(output.contains(
            "<head><script>const marker = \"</head>\"; window.value = \"${value}\";</script><title>Row</title>"
        ));
    }

    #[test]
    fn title_in_svg_does_not_count_as_a_document_title() {
        assert_eq!(title(br#"<html><head></head><body><svg><title>Icon</title></svg></body></html>"#), None);
    }

    #[test]
    fn untitled_page_templates_still_receive_row_parameters() {
        let output = String::from_utf8(page_params_html(
            br#"<html><head></head><body></body></html>"#,
            &serde_json::json!({"slug": "hello"}),
        ))
        .unwrap();
        assert!(output.contains("name=\"konae-page-params\""));
        assert!(output.contains("&quot;slug&quot;:&quot;hello&quot;"));
    }

    #[test]
    fn description_skips_other_metadata_and_reads_an_escaped_value() {
        let html = br#"<head><meta charset="utf-8"><meta content="Tea &amp; toast" name="description"></head>"#;
        assert_eq!(description(html), "Tea &amp; toast");
    }

    #[test]
    fn card_text_preserves_entities_and_escapes_bare_ampersands_and_quotes() {
        let html = br#"<html><head><title>Notes &mdash; Caf&#233; &nbsp; fish & chips "today"</title><meta name="description" content="Notes &mdash; Caf&#233; &nbsp; fish &amp; chips &quot;today&quot;"></head><body></body></html>"#;
        let title = title(html).unwrap();
        let description = description(html);
        let output = String::from_utf8(enrich_html(html, "https://app.example/", &title, &description, None)).unwrap();
        assert!(output.contains(
            "property=\"og:title\" content=\"Notes &mdash; Caf&#233; &nbsp; fish &amp; chips &quot;today&quot;\""
        ));
        assert!(output.contains(
            "property=\"og:description\" content=\"Notes &mdash; Caf&#233; &nbsp; fish &amp; chips &quot;today&quot;\""
        ));
    }
}

#[cfg(test)]
mod generated_sitemap {
    use super::*;
    use crate::accounts::tests::{APP_HOST, Fixture, fixture};
    use crate::tests::body_text;
    use axum::http::{StatusCode, header};
    use serde_json::json;

    async fn blog() -> (Fixture, Deployment, Address) {
        let app = fixture(crate::auth::Verification::Local, false);
        let mut deployment = app.app(APP_HOST).await;
        deployment.modules.insert("seo".into(), json!({"on": true}));
        deployment.actions = json!({"version": 1, "actions": {
            "posts.head": {
                "kind": "query", "access": "anonymous",
                "page": {"path": "/posts/:slug", "file": "post.html", "list": "posts.list"},
                "statement": "SELECT title FROM posts WHERE slug = ?1 LIMIT 1",
                "bindings": [{"source": "input", "key": "slug", "type": "string", "maxLength": 120}]
            },
            "posts.list": {
                "kind": "query", "access": "anonymous",
                "statement": "SELECT slug FROM posts WHERE published = 1 ORDER BY slug LIMIT 100",
                "bindings": []
            }
        }})
        .to_string();
        let dist = crate::layout::dist(&app.root, &deployment.id);
        std::fs::create_dir_all(&dist).unwrap();
        for file in ["index.html", "post.html"] {
            std::fs::write(dist.join(file), "<head><title>Blog</title></head>").unwrap();
        }
        let db = rusqlite::Connection::open(crate::layout::database(&app.root, &deployment.id)).unwrap();
        db.execute_batch(
            "CREATE TABLE posts(slug TEXT, title TEXT, published INTEGER);
            INSERT INTO posts VALUES ('z', 'Last', 1), ('a b', 'First', 1), ('hidden', 'Draft', 0);",
        )
        .unwrap();
        let address = address(&app.state, &deployment);
        (app, deployment, address)
    }

    async fn generate(app: &Fixture, deployment: &Deployment, address: &Address, headers: &HeaderMap) -> Response {
        sitemap_response(&app.state, deployment, "sitemap.xml", None, address, headers, &ArtifactCache::of(deployment))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn sitemap_uses_the_current_page_program_and_keeps_list_order() {
        let (app, mut deployment, address) = blog().await;
        let mut headers = HeaderMap::new();
        let first = generate(&app, &deployment, &address, &headers).await;
        assert_eq!(first.status(), StatusCode::OK);
        headers.insert(header::IF_NONE_MATCH, first.headers()[header::ETAG].clone());
        let body = body_text(first).await;
        assert_eq!(body.matches("<url>").count(), 3);
        assert!(body.contains(&format!("<loc>{}/</loc>", address.url)));
        assert!(body.find("/posts/a%20b<").unwrap() < body.find("/posts/z<").unwrap());
        assert_eq!(generate(&app, &deployment, &address, &headers).await.status(), StatusCode::NOT_MODIFIED);

        deployment.artifact_version = "v2".into();
        deployment.actions = deployment.actions.replace("/posts/:slug", "/news/:slug");
        let changed = body_text(generate(&app, &deployment, &address, &headers).await).await;
        assert_eq!(changed, body.replace("/posts/", "/news/"));

        deployment.artifact_version = "v3".into();
        deployment.actions = "invalid".into();
        let fallback = body_text(generate(&app, &deployment, &address, &headers).await).await;
        assert_eq!(fallback.matches("<url>").count(), 2);
        assert!(fallback.contains("/post</loc>"));
    }

    #[tokio::test]
    async fn sitemap_skips_caching_when_a_list_fails() {
        let (app, mut deployment, address) = blog().await;
        deployment.actions = deployment.actions.replace("FROM posts WHERE published", "FROM missing WHERE published");
        let body = body_text(generate(&app, &deployment, &address, &HeaderMap::new()).await).await;
        assert_eq!(body.matches("<url>").count(), 1);
        assert!(!sitemap_cache().lock().unwrap().contains_key(&deployment.id));
    }

    #[tokio::test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    async fn bench_round3_sitemap() {
        let (app, mut deployment, address) = blog().await;
        let headers = HeaderMap::new();
        let mut program: serde_json::Value = serde_json::from_str(&deployment.actions).unwrap();
        for count in [2, 100] {
            for i in 2..count {
                program["actions"][format!("posts.query{i}")] = json!({
                    "kind": "query", "access": "anonymous", "bindings": [],
                    "statement": format!("SELECT title FROM posts WHERE published = 1 LIMIT {i}")
                });
            }
            deployment.actions = program.to_string();
            assert_eq!(crate::action_shape::read(&deployment.actions).unwrap().actions.len(), count);
            let mut samples = Vec::new();
            for run in 0..110 {
                deployment.artifact_version = format!("v{count}-{run}");
                let start = std::time::Instant::now();
                let response = generate(&app, &deployment, &address, &headers).await;
                let elapsed = start.elapsed().as_nanos();
                assert_eq!(response.status(), StatusCode::OK);
                let body = body_text(response).await;
                assert_eq!(body.matches("<url>").count(), 3);
                assert!(body.contains("/posts/a%20b<") && body.contains("/posts/z<"));
                if run >= 10 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("sitemap case=actions_{count} n=100 p50={} p95={} ns", samples[49], samples[94]);
        }
    }
}
