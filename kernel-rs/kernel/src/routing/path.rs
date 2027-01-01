use super::records;
use crate::path_name::check_name;
use crate::refusal::{Refusal, refuse};
use crate::*;
use anyhow::{Context, bail};
use axum::http::Uri;
use axum::middleware::Next;

pub const RESOLVED_HEADER: &str = "x-konae-path-deployment";
pub const PREFIX_HEADER: &str = "x-konae-path-prefix";

pub(super) fn resolved_deployment_id(headers: &HeaderMap) -> Option<&str> {
    headers.get(RESOLVED_HEADER)?.to_str().ok()
}

pub fn prefix(headers: &HeaderMap) -> Option<&str> {
    headers.get(PREFIX_HEADER)?.to_str().ok()
}

pub const RECORD_FILE: &str = "path.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub accept_shared_origin: bool,
}

impl Record {
    fn needs_shared_origin_acceptance(&self, deployment: &Deployment) -> bool {
        self.enabled && !self.accept_shared_origin && has_accounts(deployment)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Carried {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub accept_shared_origin: bool,
}

type Index = HashMap<String, String>;
static RECORDS: records::Store<Record, Index> = records::Store::new(RECORD_FILE, load_index, update_index);

pub fn load(state: &AppState) {
    RECORDS.with_index(state, |_| ());
}

pub(super) fn reload(state: &AppState) {
    RECORDS.reload(state);
}

fn load_index(root: &Path) -> Index {
    let mut index = Index::new();
    for (id, record) in RECORDS.installed(root) {
        if record.enabled {
            index.entry(id.clone()).or_insert_with(|| id.clone());
            if let Some(name) = record.name {
                index.entry(name).or_insert_with(|| id.clone());
            }
        }
    }
    index
}

pub fn deployment_for_segment(state: &AppState, segment: &str) -> Option<String> {
    RECORDS.with_index(state, |index| index.get(segment).cloned())
}

pub const HOME_NAME: &str = "konae-home";

pub fn path_host(state: &AppState) -> Option<String> {
    url::Url::parse(state.path_origin.as_deref()?).ok()?.host_str().map(str::to_ascii_lowercase)
}

fn request_host(headers: &HeaderMap) -> Option<String> {
    let host = headers.get(header::HOST)?.to_str().ok()?;
    url::Url::parse(&format!("http://{host}")).ok()?.host_str().map(str::to_ascii_lowercase)
}

pub fn on_path_host(state: &AppState, headers: &HeaderMap) -> bool {
    match (request_host(headers), path_host(state)) {
        (Some(requested), Some(path)) => requested == path,
        _ => false,
    }
}

pub struct Resolution {
    pub deployment_id: Option<String>,
    pub prefix: Option<String>,
}

pub async fn resolve(state: &AppState, headers: &HeaderMap, path: &str) -> anyhow::Result<Option<Resolution>> {
    if !on_path_host(state, headers) {
        return Ok(None);
    }
    let segment = path_segment(path);
    let name = segment.unwrap_or(HOME_NAME).to_ascii_lowercase();
    let deployment_id = if crate::installation::app_catalog::enabled(state) {
        crate::installation::app_catalog::route(state, "path", &name).await?
    } else {
        deployment_for_segment(state, &name)
    };
    Ok(Some(Resolution { deployment_id, prefix: segment.map(|segment| format!("/p/{segment}")) }))
}

fn path_segment(path: &str) -> Option<&str> {
    path.strip_prefix("/p/")?.split('/').next()
}

pub async fn route(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let headers = request.headers_mut();
    headers.remove(RESOLVED_HEADER);
    headers.remove(PREFIX_HEADER);

    let resolution = match resolve(&state, request.headers(), request.uri().path()).await {
        Ok(resolution) => resolution,
        Err(failure) => return crate::security::address_unavailable(&failure),
    };
    let Some(Resolution { deployment_id: Some(id), prefix }) = resolution else { return next.run(request).await };
    if let Some(prefix) = prefix.as_deref() {
        let rest = &request.uri().path()[prefix.len()..];
        let query = request.uri().query().map(|query| format!("?{query}")).unwrap_or_default();
        if rest.is_empty() {
            return (StatusCode::PERMANENT_REDIRECT, [(header::LOCATION, format!("{prefix}/{query}"))]).into_response();
        }
        let uri = match format!("{rest}{query}").parse::<Uri>() {
            Ok(uri) => uri,
            Err(_) => return error(StatusCode::BAD_REQUEST, "The request path is not valid."),
        };
        *request.uri_mut() = uri;
        if let Ok(value) = HeaderValue::from_str(prefix) {
            request.headers_mut().insert(PREFIX_HEADER, value);
        }
    }

    request.headers_mut().insert(RESOLVED_HEADER, HeaderValue::from_str(&id).unwrap());
    let mut response = next.run(request).await;
    if let (Some(prefix), Some(location)) =
        (prefix, response.headers().get(header::LOCATION).and_then(|value| value.to_str().ok()))
    {
        if location.starts_with('/') && !location.starts_with("//") {
            let located = format!("{prefix}{location}");
            response.headers_mut().insert(header::LOCATION, HeaderValue::from_str(&located).unwrap());
        }
    }
    response
}

pub fn foreign_referer(state: &AppState, headers: &HeaderMap, deployment_id: &str) -> bool {
    if !on_path_host(state, headers) {
        return false;
    }
    let Some(referer) = headers
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| url::Url::parse(value).ok())
    else {
        return false;
    };
    if referer.host_str().map(str::to_ascii_lowercase) != path_host(state) {
        return false;
    }
    path_segment(referer.path())
        .and_then(|segment| deployment_for_segment(state, &segment.to_ascii_lowercase()))
        .is_some_and(|holder| holder != deployment_id)
}

pub fn read_record(state: &AppState, id: &str) -> Option<Record> {
    RECORDS.read(&state.data_root, id)
}

async fn write_record(state: &AppState, id: &str, record: Option<&Record>) -> Result<()> {
    RECORDS.write(state, id, record).await
}

fn update_index(index: &mut Index, id: &str, previous: Option<Record>, record: Option<&Record>) {
    let previous_name = previous.and_then(|record| record.name);
    for key in std::iter::once(id).chain(previous_name.as_deref()) {
        if index.get(key).is_some_and(|holder| holder == id) {
            index.remove(key);
        }
    }
    if let Some(record) = record.filter(|record| record.enabled) {
        index.insert(id.to_owned(), id.to_owned());
        if let Some(name) = &record.name {
            index.insert(name.clone(), id.to_owned());
        }
    }
}

#[cfg(any(test, feature = "testing"))]
pub async fn turn_on_for_test(state: &AppState, id: &str, name: Option<&str>) {
    let record = Record { enabled: true, name: name.map(str::to_owned), accept_shared_origin: true };
    write_record(state, id, Some(&record)).await.unwrap();
}

pub async fn forget(state: &AppState, id: &str) -> Result<()> {
    let _paths = database_lock(state, "paths").await;
    write_record(state, id, None).await
}

/// Refuses to add accounts, privacy or open signup to an app whose path shares its origin, unless the owner accepted that.
pub fn check_shared_sessions(
    state: &AppState,
    before: &Deployment,
    after: &Deployment,
) -> std::result::Result<(), Refusal> {
    let shares = read_record(state, &after.id).is_some_and(|record| record.needs_shared_origin_acceptance(after));
    let opens = |app: &Deployment| app.signup_policy.mode == crate::SignupMode::Open;
    let adds = !has_accounts(before) || (is_private(after) && !is_private(before)) || (opens(after) && !opens(before));
    if !shares || !adds {
        return Ok(());
    }
    Err(refuse(
        "path.shared-origin",
        "This app has a path address, which shares its origin with other apps, and this change lets people keep sessions there. Turn the path off, or call path_set with acceptSharedOrigin true, then try again.".to_owned(),
    ))
}

pub fn has_accounts(deployment: &Deployment) -> bool {
    is_private(deployment)
        || crate::files::app_user_files(deployment)
        || crate::modules::is_on(&deployment.modules, "auth")
        || actions_need_accounts(&deployment.actions)
}

fn actions_need_accounts(actions: &str) -> bool {
    match serde_json::from_str::<ActionProgram>(actions) {
        Ok(program) => program.actions.values().any(|action| action.access == "authenticated"),
        Err(_) => true,
    }
}

fn taken(name: &str) -> Refusal {
    refuse("path.taken", format!("{name} is taken on this installation. Choose another name, such as spring-menu."))
}

fn shared_origin(domain: &str) -> Refusal {
    refuse(
        "path.shared-origin",
        format!(
            "This app has accounts or is private, so a path address on {domain} shares its origin with the home and every other app there. Any other app on {domain}, including other owners' apps, can use the sessions of this app's users. The app's own hostname keeps its sessions on its own origin. Set acceptSharedOrigin to true to accept this, or turn App accounts off, keep every action anonymous and use per-file visibility so the app has no sessions to share."
        ),
    )
}

fn domain_of(origin: &str) -> String {
    url::Url::parse(origin).ok().and_then(|url| url.host_str().map(str::to_owned)).unwrap_or_else(|| origin.to_owned())
}

async fn ensure_free(state: &AppState, id: &str, name: &str) -> std::result::Result<(), Refusal> {
    let holder = RECORDS.with_index(state, |index| index.get(name).filter(|holder| holder.as_str() != id).cloned());
    match holder {
        Some(holder) if crate::deployments::deployment_exists(state, &holder).await => Err(taken(name)),
        _ => Ok(()),
    }
}

fn view(state: &AppState, id: &str, record: Option<Record>) -> Value {
    let record = record.unwrap_or_default();
    let mut addresses = Vec::new();
    if let (true, Some(origin)) = (record.enabled, state.path_origin.as_deref()) {
        addresses.push(format!("{origin}/p/{id}"));
        if let Some(name) = &record.name {
            addresses.push(format!("{origin}/p/{name}"));
        }
    }
    let mut value = json!({
        "deploymentId": id,
        "enabled": record.enabled,
        "name": record.name,
        "acceptSharedOrigin": record.accept_shared_origin,
        "addresses": addresses,
        "domainConfigured": state.path_origin.is_some(),
    });
    if state.path_origin.is_none() {
        value["next"] =
            json!("Path addresses need KONAE_DOMAIN on this installation. Set it, then call path_set again.");
    } else if !record.enabled {
        value["next"] = json!("The path is off. Call path_set with enabled true to get its addresses.");
    } else {
        value["next"] = json!("Read the addresses back with path_read after a change.");
    }
    value
}

pub async fn admin_call(state: &AppState, deployment: &Deployment, name: &str, a: &Value) -> Result<Value> {
    RECORDS.with_recovery(state, &deployment.id, name, admin_call_inner(state, deployment, name, a)).await
}

async fn admin_call_inner(state: &AppState, deployment: &Deployment, name: &str, a: &Value) -> Result<Value> {
    match name {
        "path_read" => Ok(view(state, &deployment.id, read_record(state, &deployment.id))),
        "path_clear" => {
            let _paths = database_lock(state, "paths").await;
            write_record(state, &deployment.id, None).await?;
            Ok(view(state, &deployment.id, None))
        }
        "path_set" => set(state, deployment, a).await,
        _ => bail!("Unknown tool."),
    }
}

async fn set(state: &AppState, deployment: &Deployment, a: &Value) -> Result<Value> {
    let enabled = a["enabled"].as_bool().context("enabled must be true or false.")?;
    let _paths = database_lock(state, "paths").await;
    let previous = read_record(state, &deployment.id).unwrap_or_default();
    let name = match a.get("name") {
        Some(Value::String(raw)) => Some(check_name(raw)?),
        Some(Value::Null) => None,
        _ => previous.name.clone(),
    };
    let record = Record {
        enabled,
        name,
        accept_shared_origin: a["acceptSharedOrigin"].as_bool().unwrap_or(previous.accept_shared_origin),
    };
    if record.enabled {
        anyhow::ensure!(
            !crate::app_accounts::policy::passkeys(deployment),
            "Passkeys require an isolated app hostname."
        );
        if let Some(name) = &record.name {
            ensure_free(state, &deployment.id, name).await?;
        }
        let origin = state
            .path_origin
            .as_deref()
            .context("Path addresses need KONAE_DOMAIN on this installation. Set it, then turn the path on again.")?;
        if record.needs_shared_origin_acceptance(deployment) {
            return Err(shared_origin(&domain_of(origin)).into());
        }
    }
    write_record(state, &deployment.id, Some(&record)).await?;
    Ok(view(state, &deployment.id, Some(record)))
}

pub fn for_package(state: &AppState, id: &str) -> Option<Carried> {
    read_record(state, id).map(|record| Carried {
        enabled: record.enabled,
        name: record.name,
        accept_shared_origin: record.accept_shared_origin,
    })
}

pub async fn arrive(state: &AppState, deployment: &Deployment, carried: Option<&Carried>) -> Result<Vec<String>> {
    let Some(carried) = carried else { return Ok(Vec::new()) };
    anyhow::ensure!(
        !carried.enabled || !crate::app_accounts::policy::passkeys(deployment),
        "Passkeys require an isolated app hostname."
    );
    let _paths = database_lock(state, "paths").await;
    let mut notices = Vec::new();
    let name = match carried.name.as_deref() {
        None => None,
        Some(raw) => match check_name(raw) {
            Ok(checked) => match ensure_free(state, &deployment.id, &checked).await {
                Ok(()) => Some(checked),
                Err(_) => {
                    notices.push(format!("The export's path name {checked} is taken on this installation, so the import dropped it. Set another with path_set."));
                    None
                }
            },
            Err(refusal) => {
                notices.push(format!(
                    "The export's path name {raw} is not valid here, so the import dropped it. {refusal}"
                ));
                None
            }
        },
    };
    let mut record = Record { enabled: carried.enabled, name, accept_shared_origin: carried.accept_shared_origin };
    if record.needs_shared_origin_acceptance(deployment) {
        record.enabled = false;
        notices.push("The path stays off: the app has accounts or is private, and the export does not accept the shared origin. Call path_set with acceptSharedOrigin true to turn it on.".to_owned());
    }
    if record.enabled && state.path_origin.is_none() {
        notices.push(
            "This installation has no KONAE_DOMAIN, so the path address does not answer until it is set.".to_owned(),
        );
    }
    write_record(state, &deployment.id, Some(&record)).await?;
    Ok(notices)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_are_given_with_the_words_and_codes_the_case_file_names() {
        let file: Value = serde_json::from_str(include_str!("../path-state-cases.json")).unwrap();
        let cases = file["cases"].as_array().unwrap();
        assert!(cases.len() >= 2);
        for case in cases {
            let outcome: std::result::Result<(), Refusal> = match case["code"].as_str().unwrap() {
                "path.taken" => Err(taken(case["name"].as_str().unwrap())),
                "path.shared-origin" => Err(shared_origin(case["domain"].as_str().unwrap())),
                other => panic!("{other} has no builder in path.rs"),
            };
            crate::refusal::assert_case(case, outcome);
        }
    }

    fn test_state(root: &Path, origin: Option<&str>) -> AppState {
        AppState {
            public_origin: "https://app.konae.es".into(),
            host_suffix: "konae.es".into(),
            path_origin: origin.map(str::to_owned),
            ..AppState::for_test(root)
        }
    }

    async fn folder(state: &AppState, id: &str) {
        tokio::fs::create_dir_all(crate::layout::data(&state.data_root, id)).await.unwrap();
    }

    async fn publish(state: &AppState, project: &str) -> Deployment {
        let actions = json!({"version": 1, "actions": {"items.count": {"kind": "query", "access": "anonymous",
            "statement": "SELECT 1 AS n LIMIT 1", "bindings": [], "http": {"method": "GET", "path": "/api/count"}}}});
        let body = json!({
            "initialModules": {"auth":{"on":true}},
            "project": {"id": project, "name": project, "slug": project, "manifest": {},
                "files": {"actions.json": actions.to_string(), "schema.sql": ""}},
            "visibility": "public",
            "artifact": {"version": 1, "entrypoint": "index.html", "files": {"index.html": "<p>shell</p>"}}
        });
        assert_eq!(deploy(state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        state.deployments.read().await.values().find(|d| d.project_id == project).cloned().unwrap()
    }

    async fn tool(state: &AppState, id: &str, name: &str, a: Value) -> Result<Value> {
        let deployment = deployment_by_id(state, id).await.unwrap();
        admin_call(state, &deployment, name, &a).await
    }

    async fn set(state: &AppState, id: &str, args: Value) -> Result<Value> {
        tool(state, id, "path_set", args).await
    }

    #[tokio::test]
    async fn a_segment_answers_only_while_its_path_is_on() {
        let root = std::env::temp_dir().join(format!("konae-path-segment-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root, Some("https://konae.es"));
        folder(&state, "d1").await;
        folder(&state, "d2").await;
        write_record(
            &state,
            "d1",
            Some(&Record { enabled: true, name: Some("spring-menu".into()), accept_shared_origin: true }),
        )
        .await
        .unwrap();
        write_record(
            &state,
            "d2",
            Some(&Record { enabled: false, name: Some("winter-menu".into()), accept_shared_origin: false }),
        )
        .await
        .unwrap();

        assert_eq!(deployment_for_segment(&state, "d1").as_deref(), Some("d1"));
        assert_eq!(deployment_for_segment(&state, "spring-menu").as_deref(), Some("d1"));
        assert_eq!(deployment_for_segment(&state, "d2"), None);
        assert_eq!(deployment_for_segment(&state, "winter-menu"), None);
        assert_eq!(deployment_for_segment(&state, "missing"), None);

        write_record(
            &state,
            "d1",
            Some(&Record { enabled: false, name: Some("spring-menu".into()), accept_shared_origin: true }),
        )
        .await
        .unwrap();
        assert_eq!(deployment_for_segment(&state, "d1"), None);
        assert_eq!(deployment_for_segment(&state, "spring-menu"), None);
        write_record(
            &state,
            "d2",
            Some(&Record { enabled: true, name: Some("spring-menu".into()), accept_shared_origin: false }),
        )
        .await
        .unwrap();
        assert_eq!(deployment_for_segment(&state, "spring-menu").as_deref(), Some("d2"));

        assert_eq!(load_index(&root).get("spring-menu").map(String::as_str), Some("d2"));
        assert_eq!(load_index(&root).get("d1"), None);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn an_app_has_accounts_when_it_is_private_open_or_calls_a_non_anonymous_action() {
        let root = std::env::temp_dir().join(format!("konae-path-accounts-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root, Some("https://konae.es"));
        let app = publish(&state, "plain").await;
        assert_eq!(app.signup_policy.mode, SignupMode::Invitation);

        let mut closed = app.clone();
        closed.manifest["visibility"] = json!("public");
        closed.modules.get_mut("auth").unwrap()["on"] = json!(false);
        assert!(!has_accounts(&closed), "public, accounts off and only anonymous actions");

        let mut shared_files = closed.clone();
        shared_files.modules.get_mut("files").unwrap()["fileAccess"] = json!("app-users");
        assert!(has_accounts(&shared_files));

        let mut invitation = closed.clone();
        invitation.modules.get_mut("auth").unwrap()["on"] = json!(true);
        invitation.signup_policy.mode = SignupMode::Invitation;
        assert!(has_accounts(&invitation), "signup by invitation is an account");

        let path = |accept_shared_origin| Record { enabled: true, name: None, accept_shared_origin };
        assert!(check_shared_sessions(&state, &closed, &invitation).is_ok(), "no path, nothing shared");
        write_record(&state, &app.id, Some(&path(false))).await.unwrap();
        assert_eq!(check_shared_sessions(&state, &closed, &invitation).unwrap_err().code, "path.shared-origin");
        assert!(
            check_shared_sessions(&state, &invitation, &invitation).is_ok(),
            "an app that already had accounts keeps changing its options"
        );
        let mut closing = invitation.clone();
        closing.manifest["visibility"] = json!("private");
        assert!(
            check_shared_sessions(&state, &invitation, &closing).is_err(),
            "going private needs the acceptance too"
        );
        let mut opening = invitation.clone();
        opening.signup_policy.mode = SignupMode::Open;
        assert!(check_shared_sessions(&state, &invitation, &opening).is_err(), "so does open signup");
        write_record(&state, &app.id, Some(&path(true))).await.unwrap();
        assert!(check_shared_sessions(&state, &closed, &invitation).is_ok());

        let mut private = closed.clone();
        private.manifest["visibility"] = json!("private");
        assert!(has_accounts(&private), "a private app has accounts");

        let mut authenticated = closed.clone();
        let mut actions: Value = serde_json::from_str(&closed.actions).unwrap();
        actions["actions"]["items.count"]["access"] = json!("authenticated");
        authenticated.actions = actions.to_string();
        assert!(has_accounts(&authenticated), "an authenticated action needs an account");

        let mut unreadable = closed.clone();
        unreadable.actions = "not json".into();
        assert!(has_accounts(&unreadable), "an actions file the Kernel cannot read counts as accounts");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn path_set_checks_the_name_the_domain_and_the_shared_origin_before_it_writes() {
        let root = std::env::temp_dir().join(format!("konae-path-set-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root, Some("https://konae.es"));
        let notes = publish(&state, "notes").await;
        let other = publish(&state, "other").await;

        let refused = set(&state, &notes.id, json!({"enabled": true})).await.unwrap_err();
        let refusal = crate::refusal::of(&refused).expect("path_set refuses with a code");
        assert_eq!(refusal.code, "path.shared-origin");
        assert!(refusal.message.contains("konae.es"));
        assert!(read_record(&state, &notes.id).is_none(), "a refused call writes nothing");
        assert_eq!(deployment_for_segment(&state, &notes.id), None);

        let on = set(&state, &notes.id, json!({"enabled": true, "name": "Spring-Menu", "acceptSharedOrigin": true}))
            .await
            .unwrap();
        assert_eq!(on["name"], "spring-menu");
        assert_eq!(
            on["addresses"],
            json!([format!("https://konae.es/p/{}", notes.id), "https://konae.es/p/spring-menu"])
        );
        assert_eq!(deployment_for_segment(&state, "spring-menu").as_deref(), Some(notes.id.as_str()));

        let taken = set(&state, &other.id, json!({"enabled": true, "name": "spring-menu", "acceptSharedOrigin": true}))
            .await
            .unwrap_err();
        let refusal = crate::refusal::of(&taken).expect("path_set refuses with a code");
        assert_eq!(refusal.code, "path.taken");
        assert_eq!(
            refusal.message,
            "spring-menu is taken on this installation. Choose another name, such as spring-menu."
        );
        assert!(!refusal.message.contains(&notes.id));

        let bad = set(&state, &other.id, json!({"enabled": false, "name": "app"})).await.unwrap_err();
        assert_eq!(crate::refusal::of(&bad).map(|r| r.code), Some("path.reserved"));

        let off = set(&state, &notes.id, json!({"enabled": false})).await.unwrap();
        assert_eq!(off["name"], "spring-menu", "the name stays on the record");
        assert_eq!(off["addresses"], json!([]));
        assert_eq!(deployment_for_segment(&state, "spring-menu"), None);
        let other_on =
            set(&state, &other.id, json!({"enabled": true, "name": "spring-menu", "acceptSharedOrigin": true}))
                .await
                .unwrap();
        assert_eq!(other_on["addresses"].as_array().unwrap().len(), 2);

        let back = set(&state, &notes.id, json!({"enabled": true})).await.unwrap_err();
        assert_eq!(crate::refusal::of(&back).map(|r| r.code), Some("path.taken"));

        let unnamed = set(&state, &other.id, json!({"enabled": true, "name": null})).await.unwrap();
        assert_eq!((unnamed["enabled"].clone(), unnamed["name"].clone()), (json!(true), Value::Null));
        assert_eq!(unnamed["addresses"], json!([format!("https://konae.es/p/{}", other.id)]));
        assert_eq!(unnamed["domainConfigured"], json!(true));
        assert_eq!(deployment_for_segment(&state, "spring-menu"), None);

        let read = tool(&state, &other.id, "path_read", json!({})).await.unwrap();
        assert_eq!((read["enabled"].clone(), read["acceptSharedOrigin"].clone()), (json!(true), json!(true)));
        let cleared = tool(&state, &other.id, "path_clear", json!({})).await.unwrap();
        assert_eq!((cleared["enabled"].clone(), cleared["name"].clone()), (json!(false), Value::Null));
        assert_eq!(deployment_for_segment(&state, "spring-menu"), None);
        forget(&state, &notes.id).await.unwrap();
        assert!(read_record(&state, &notes.id).is_none());
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn an_installation_without_a_domain_reads_the_path_but_does_not_turn_it_on() {
        let root = std::env::temp_dir().join(format!("konae-path-nodomain-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root, None);
        let app = publish(&state, "solo").await;
        let read = tool(&state, &app.id, "path_read", json!({})).await.unwrap();
        assert_eq!(read["addresses"], json!([]));
        assert_eq!(
            read["next"],
            "Path addresses need KONAE_DOMAIN on this installation. Set it, then call path_set again."
        );
        let refused = set(&state, &app.id, json!({"enabled": true, "acceptSharedOrigin": true})).await.unwrap_err();
        assert_eq!(
            refused.to_string(),
            "Path addresses need KONAE_DOMAIN on this installation. Set it, then turn the path on again."
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_package_keeps_a_free_name_and_says_what_it_dropped() {
        let root = std::env::temp_dir().join(format!("konae-path-arrive-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root, Some("https://konae.es"));
        let notes = publish(&state, "notes").await;
        set(&state, &notes.id, json!({"enabled": true, "acceptSharedOrigin": true, "name": "spring-menu"}))
            .await
            .unwrap();

        let carried = for_package(&state, &notes.id).unwrap();
        let wire = serde_json::to_value(&carried).unwrap();
        assert_eq!(wire, json!({"enabled": true, "name": "spring-menu", "acceptSharedOrigin": true}), "no id travels");

        let mut arriving = notes.clone();
        arriving.id = "arriving".into();
        folder(&state, "arriving").await;
        let notices = arrive(&state, &arriving, Some(&carried)).await.unwrap();
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0].starts_with("The export's path name spring-menu is taken on this installation"),
            "{notices:?}"
        );
        assert!(!notices[0].contains(&notes.id), "the notice does not name the holder");
        assert_eq!(
            read_record(&state, "arriving"),
            Some(Record { enabled: true, name: None, accept_shared_origin: true })
        );
        assert_eq!(deployment_for_segment(&state, "arriving").as_deref(), Some("arriving"));

        let mut invalid = carried.clone();
        invalid.name = Some("app".into());
        let notices = arrive(&state, &arriving, Some(&invalid)).await.unwrap();
        assert!(notices[0].contains("is not valid here"), "{notices:?}");
        assert!(notices[0].contains("app is reserved"), "{notices:?}");

        let mut unaccepted = carried.clone();
        unaccepted.name = Some("fresh-menu".into());
        unaccepted.accept_shared_origin = false;
        let notices = arrive(&state, &arriving, Some(&unaccepted)).await.unwrap();
        assert_eq!(notices.len(), 1);
        assert!(notices[0].starts_with("The path stays off"), "{notices:?}");
        assert_eq!(
            read_record(&state, "arriving"),
            Some(Record { enabled: false, name: Some("fresh-menu".into()), accept_shared_origin: false })
        );
        assert_eq!(deployment_for_segment(&state, "arriving"), None);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    const PATH_HOST: &str = "konae.es";

    async fn call(
        state: &AppState,
        method: &str,
        host: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Response {
        use tower::ServiceExt;
        let mut builder = Request::builder().method(method).uri(path).header(header::HOST, host);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let request = builder.body(Body::from(body.to_owned())).unwrap();
        crate::stack(state.clone(), Router::new()).oneshot(request).await.unwrap()
    }

    async fn get(state: &AppState, path: &str) -> Response {
        call(state, "GET", PATH_HOST, path, &[], "").await
    }

    async fn text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    async fn two_path_apps(root: &Path) -> (AppState, Deployment, Deployment) {
        let state = test_state(root, Some("https://konae.es"));
        let first = publish(&state, "spring").await;
        let second = publish(&state, "winter").await;
        set(&state, &first.id, json!({"enabled": true, "name": "spring-menu", "acceptSharedOrigin": true}))
            .await
            .unwrap();
        set(&state, &second.id, json!({"enabled": true, "name": "winter-menu", "acceptSharedOrigin": true}))
            .await
            .unwrap();
        (state, first, second)
    }

    async fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("konae-path-{label}-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        root
    }

    #[tokio::test]
    async fn a_path_address_serves_the_app_and_its_routes_under_the_prefix() {
        let root = scratch("serve").await;
        let (state, first, second) = two_path_apps(&root).await;

        for path in
            [format!("/p/{}/", first.id), "/p/spring-menu/".to_owned(), format!("/p/{}/", first.id.to_uppercase())]
        {
            let response = get(&state, &path).await;
            assert_eq!(response.status(), 200, "{path}");
            assert!(text(response).await.contains("shell"), "{path}");
        }
        let counted = get(&state, &format!("/p/{}/api/count", first.id)).await;
        assert_eq!(counted.status(), 200);
        let answer: Value = serde_json::from_str(&text(counted).await).unwrap();
        assert_eq!(answer["result"][0]["n"], 1, "{answer}");
        assert_eq!(get(&state, &format!("/p/{}/api/count", second.id)).await.status(), 200);

        let runtime = call(
            &state,
            "POST",
            PATH_HOST,
            &format!("/p/{}/_konae/mcp", first.id),
            &[("content-type", "application/json"), ("accept", "application/json, text/event-stream")],
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string(),
        )
        .await;
        assert_eq!(runtime.status(), 200);
        assert!(text(runtime).await.contains("result"));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn an_unknown_segment_answers_not_found() {
        let root = scratch("unknown").await;
        let (state, first, _) = two_path_apps(&root).await;
        for path in ["/p/missing/", "/p/missing", "/p/", "/p/missing/_konae/mcp"] {
            let response = call(
                &state,
                "GET",
                PATH_HOST,
                path,
                &[(RESOLVED_HEADER, &first.id), (PREFIX_HEADER, "/p/spring-menu")],
                "",
            )
            .await;
            assert_eq!(response.status(), 404, "{path}");
            let body: Value = serde_json::from_str(&text(response).await).unwrap();
            assert_eq!(body["error"], "Konae deployment not found.", "{path}");
        }
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_bare_address_redirects_to_its_slash_form_and_keeps_the_query() {
        let root = scratch("redirect").await;
        let (state, first, _) = two_path_apps(&root).await;
        let response = get(&state, &format!("/p/{}", first.id)).await;
        assert_eq!(response.status(), 308);
        assert_eq!(response.headers()[header::LOCATION], format!("/p/{}/", first.id).as_str());
        let response = get(&state, "/p/spring-menu?a=1").await;
        assert_eq!(response.status(), 308);
        assert_eq!(response.headers()[header::LOCATION], "/p/spring-menu/?a=1");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn the_app_named_konae_home_answers_the_root_of_the_path_host() {
        let root = scratch("home").await;
        let (state, first, _) = two_path_apps(&root).await;
        assert_eq!(get(&state, "/").await.status(), 404, "no home answers nothing");
        assert_eq!(get(&state, "/api/count").await.status(), 404);

        set(&state, &first.id, json!({"enabled": true, "name": "konae-home"})).await.unwrap();
        let home = get(&state, "/").await;
        assert_eq!(home.status(), 200);
        assert!(text(home).await.contains("shell"));
        assert_eq!(get(&state, "/api/count").await.status(), 200, "a non-prefix path belongs to the home");
        assert_eq!(get(&state, "/p/konae-home/").await.status(), 200, "the home keeps its path address");

        set(&state, &first.id, json!({"enabled": false})).await.unwrap();
        assert_eq!(get(&state, "/").await.status(), 404);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_path_address_gets_the_app_policy() {
        let root = scratch("policy").await;
        let (state, first, _) = two_path_apps(&root).await;
        let response = get(&state, &format!("/p/{}/", first.id)).await;
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY].to_str().unwrap().to_owned();
        assert!(policy.starts_with("default-src 'self'; script-src 'self';"), "{policy}");
        assert!(policy.contains("frame-ancestors 'none'") && policy.contains("base-uri 'none'"));
        assert_eq!(response.headers()[header::STRICT_TRANSPORT_SECURITY], "max-age=31536000; includeSubDomains");
        assert_eq!(response.headers()[header::X_FRAME_OPTIONS], "DENY");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn the_runtime_refuses_a_referer_from_another_apps_path() {
        let root = scratch("referer").await;
        let (state, first, second) = two_path_apps(&root).await;
        let call_with = |referer: &str| {
            let path = format!("/p/{}/_konae/mcp", first.id);
            let state = state.clone();
            let referer = referer.to_owned();
            async move {
                call(
                    &state,
                    "POST",
                    PATH_HOST,
                    &path,
                    &[
                        ("content-type", "application/json"),
                        ("accept", "application/json, text/event-stream"),
                        ("referer", referer.as_str()),
                    ],
                    &json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}).to_string(),
                )
                .await
                .status()
            }
        };
        assert_eq!(call_with(&format!("https://konae.es/p/{}/", first.id)).await, 200);
        assert_eq!(call_with("https://konae.es/p/spring-menu/").await, 200);
        assert_eq!(call_with(&format!("https://konae.es/p/{}/", second.id)).await, 403);
        assert_eq!(call_with("https://konae.es/p/winter-menu/x").await, 403);
        assert_eq!(
            call_with("https://example.org/p/winter-menu/").await,
            200,
            "a Referer on another host is not this rule's"
        );
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn the_session_cookie_on_a_path_address_names_its_deployment() {
        let root = scratch("cookie").await;
        let (state, first, second) = two_path_apps(&root).await;
        crate::app_accounts::policy::set_signup_policy(&state, &first.id, SignupMode::Open, None, false).await.unwrap();
        let signup = call(
            &state,
            "POST",
            PATH_HOST,
            &format!("/p/{}/_konae/auth/signup", first.id),
            &[("content-type", "application/json")],
            &json!({"email": "reader@example.com", "password": "correct horse battery"}).to_string(),
        )
        .await;
        assert_eq!(signup.status(), 200);
        let cookie = signup.headers()[header::SET_COOKIE].to_str().unwrap().to_owned();
        let name = format!("__Secure-konae_app_session_{}", first.id);
        assert!(cookie.starts_with(&format!("{name}=")), "{cookie}");
        assert!(cookie.contains("; Path=/;") && cookie.contains("; Secure"), "{cookie}");

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, PATH_HOST.parse().unwrap());
        assert_eq!(crate::app_cookie_name(&state, &first.id, &headers), name);
        assert_eq!(
            crate::app_cookie_name(&state, &second.id, &headers),
            format!("__Secure-konae_app_session_{}", second.id)
        );
        let session = cookie.split(';').next().unwrap().split_once('=').unwrap().1.to_owned();

        let signed_in = call(
            &state,
            "GET",
            PATH_HOST,
            &format!("/p/{}/_konae/login", first.id),
            &[
                ("cookie", &format!("{name}={session}")),
                (RESOLVED_HEADER, &second.id),
                (PREFIX_HEADER, "/p/winter-menu"),
            ],
            "",
        )
        .await;
        assert_eq!(signed_in.status(), 303);
        assert_eq!(signed_in.headers()[header::LOCATION], format!("/p/{}/", first.id).as_str());
        let other_app = call(
            &state,
            "GET",
            PATH_HOST,
            &format!("/p/{}/_konae/login", second.id),
            &[("cookie", &format!("{name}={session}"))],
            "",
        )
        .await;
        assert_eq!(other_app.status(), 200, "the first app's session does not sign in the second");
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_generated_hostname_behaves_as_before() {
        let root = scratch("generated").await;
        let (state, first, second) = two_path_apps(&root).await;
        let hostname = first.hostname.clone();
        let host = format!("{hostname}:8080");
        let response = call(&state, "GET", &host, "/", &[(RESOLVED_HEADER, second.id.as_str())], "").await;
        assert_eq!(response.status(), 200);
        assert!(text(response).await.contains("shell"));
        let response = call(&state, "GET", &host, "/", &[], "").await;
        assert!(
            response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .starts_with("default-src 'self'; script-src 'self';")
        );

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, host.parse().unwrap());
        assert_eq!(crate::app_cookie_name(&state, &first.id, &headers), "__Host-konae_app_session");
        assert_ne!(call(&state, "GET", &host, "/p/spring-menu/", &[], "").await.status(), 200);
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
