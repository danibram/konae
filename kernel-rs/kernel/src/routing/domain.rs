use super::records;
use crate::refusal::{Refusal, refuse};
use crate::*;
use anyhow::{Context, bail, ensure};
use std::net::{IpAddr, SocketAddr};

pub const RECORD_FILE: &str = "domain.json";
pub const TXT_LABEL: &str = "_konae";
const LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
const LOOKUP_ATTEMPTS: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub hostname: String,
    pub token: String,
    pub verified: bool,
    #[serde(default)]
    pub passkeys_on_generated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_at: Option<u64>,
    pub created_at: u64,
}

impl Record {
    fn pending(hostname: String, token: String) -> Self {
        Self { hostname, token, verified: false, passkeys_on_generated: true, verified_at: None, created_at: now_ms() }
    }

    fn txt_name(&self) -> String {
        format!("{TXT_LABEL}.{}", self.hostname)
    }
}

pub struct Rules {
    pub suffix: String,
    pub installation_hosts: Vec<String>,
    pub reserved_namespace: Option<String>,
}

impl Rules {
    pub fn of(state: &AppState) -> Self {
        let installation_hosts = installation_hosts(state).map(|host| host.to_string()).collect();
        Self {
            suffix: state.host_suffix.trim_start_matches('.').to_ascii_lowercase(),
            installation_hosts,
            reserved_namespace: state.reserved_host_namespace.clone(),
        }
    }

    pub fn installation_host(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.installation_hosts.contains(&host)
            || self.reserved_namespace.as_ref().is_some_and(|suffix| in_namespace(suffix, &host))
    }
}

pub(super) fn origin_host(origin: &str) -> Option<Arc<str>> {
    static HOSTS: std::sync::RwLock<std::collections::BTreeMap<String, Option<Arc<str>>>> =
        std::sync::RwLock::new(std::collections::BTreeMap::new());
    if let Some(host) = HOSTS.read().unwrap_or_else(|poisoned| poisoned.into_inner()).get(origin) {
        return host.clone();
    }
    let host = url::Url::parse(origin).ok().and_then(|url| url.host_str().map(|host| host.to_ascii_lowercase().into()));
    HOSTS.write().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(origin.to_owned(), host.clone());
    host
}

fn installation_hosts(state: &AppState) -> impl Iterator<Item = Arc<str>> {
    std::iter::once(&state.public_origin).chain(&state.own_origins).filter_map(|origin| origin_host(origin))
}

pub(super) fn belongs_to_installation(state: &AppState, host: &str) -> bool {
    let host = host.trim_end_matches('.');
    installation_hosts(state).any(|own| own.eq_ignore_ascii_case(host))
}

pub fn in_namespace(suffix: &str, host: &str) -> bool {
    host == suffix || host.strip_suffix(suffix).is_some_and(|stem| stem.ends_with('.'))
}

pub async fn reserve_host_namespace(state: &mut AppState, suffix: String) -> Result<()> {
    let active = state.deployments.read().await.keys().any(|host| in_namespace(&suffix, host));
    let domains = RECORDS.with_index(state, |index| index.keys().any(|host| in_namespace(&suffix, host)));
    if active || domains || crate::hostname::has_alias_in(state, &suffix) {
        anyhow::bail!("The review namespace {suffix} overlaps an assigned app address.");
    }
    state.reserved_host_namespace = Some(suffix);
    Ok(())
}

pub fn check_hostname(raw: &str, rules: &Rules) -> std::result::Result<String, Refusal> {
    let trimmed = raw.trim();
    let hostname = trimmed.strip_suffix('.').unwrap_or(trimmed).to_lowercase();
    if hostname.is_empty() {
        return Err(refuse("domain.missing", "Name a hostname, such as notes.example.org."));
    }
    if hostname.len() > 253 {
        return Err(refuse("domain.too-long", "A hostname has at most 253 characters."));
    }
    let labels: Vec<&str> = hostname.split('.').collect();
    if !labels.iter().all(|label| super::address::is_dns_label(label)) {
        return Err(refuse(
            "domain.name-invalid",
            format!(
                "{hostname} is not a valid DNS name. Use labels of letters, digits and hyphens, 1 to 63 characters each, that do not start or end with a hyphen."
            ),
        ));
    }
    if labels.len() < 2 {
        return Err(refuse(
            "domain.one-label",
            format!("{hostname} needs at least two labels, such as notes.example.org."),
        ));
    }
    if labels.last().is_some_and(|label| label.bytes().all(|b| b.is_ascii_digit())) {
        return Err(refuse(
            "domain.ip",
            format!("{hostname} is an IP address. Name a hostname under a domain you control."),
        ));
    }
    if !rules.suffix.is_empty() && (hostname == rules.suffix || hostname.ends_with(&format!(".{}", rules.suffix))) {
        return Err(refuse(
            "domain.app-suffix",
            format!(
                "{hostname} is under this installation's app suffix {}, where Konae names apps itself. Move the app's generated hostname there with hostname_set, or name a hostname outside the suffix.",
                rules.suffix
            ),
        ));
    }
    if hostname == "localhost" || hostname.ends_with(".localhost") {
        return Err(refuse(
            "domain.local",
            format!("{hostname} is a local name. Name a hostname under a domain you control."),
        ));
    }
    if rules.installation_host(&hostname) {
        return Err(refuse(
            "domain.installation-host",
            format!("{hostname} is this installation's own host. Name a hostname no Konae host uses."),
        ));
    }
    Ok(hostname)
}

type Index = HashMap<String, (String, bool)>;
static RECORDS: records::Store<Record, Index> = records::Store::new(RECORD_FILE, load_index, update_index);

pub(super) fn reload(state: &AppState) {
    RECORDS.reload(state);
}

fn load_index(root: &Path) -> Index {
    let mut index = Index::new();
    for (id, record) in RECORDS.installed(root) {
        if index.get(&record.hostname).is_none_or(|(_, verified)| !verified && record.verified) {
            index.insert(record.hostname, (id, record.verified));
        }
    }
    index
}

pub async fn forget(state: &AppState, id: &str) -> Result<()> {
    let _domains = database_lock(state, "domains").await;
    RECORDS.write(state, id, None).await
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_DOMAIN_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub fn read_record(state: &AppState, id: &str) -> Option<Record> {
    #[cfg(test)]
    TEST_DOMAIN_READS.with(|count| count.set(count.get() + 1));
    RECORDS.read(&state.data_root, id)
}

fn update_index(index: &mut Index, id: &str, previous: Option<Record>, record: Option<&Record>) {
    if let Some(previous) = previous
        && index.get(&previous.hostname).is_some_and(|(holder, _)| holder == id)
    {
        index.remove(&previous.hostname);
    }
    if let Some(record) = record {
        index.insert(record.hostname.clone(), (id.to_owned(), record.verified));
    }
}

pub fn serving(state: &AppState, host: &str) -> Option<String> {
    RECORDS.with_index(state, |index| verified_holder(index, host))
}

pub(super) fn serving_if_loaded(state: &AppState, host: &str) -> Option<String> {
    RECORDS.loaded_index(state, |index| verified_holder(index, host)).flatten()
}

fn verified_holder(index: &Index, host: &str) -> Option<String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    index.get(&host).filter(|(_, verified)| *verified).map(|(id, _)| id.clone())
}

pub fn claimed(state: &AppState, host: &str) -> bool {
    RECORDS.with_index(state, |index| index.contains_key(host))
}

pub fn is_alias_request(state: &AppState, headers: &HeaderMap) -> bool {
    super::address::request_dns_host(headers).is_some_and(|host| serving(state, &host).is_some())
}

pub fn app_url(state: &AppState, deployment: &Deployment) -> String {
    match read_record(state, &deployment.id).filter(|record| record.verified) {
        Some(record) => deployment_url(&state.public_origin, &record.hostname),
        None => deployment.url.clone(),
    }
}

pub fn passkey_url(state: &AppState, deployment: &Deployment) -> String {
    match read_record(state, &deployment.id).filter(|r| r.verified && !r.passkeys_on_generated) {
        Some(record) => deployment_url(&state.public_origin, &record.hostname),
        None => deployment.url.clone(),
    }
}

fn routes_passkeys(deployment: &Deployment, record: &Record) -> bool {
    record.verified && !record.passkeys_on_generated && deployment.sign_in_methods.contains(&SignInMethod::Passkey)
}

const MOVE_FIRST: &str =
    "This domain handles passkey sign-in. Switch passkeys to the generated address before removing or replacing it.";

async fn ensure_free(state: &AppState, id: &str, hostname: &str) -> Result<()> {
    let holder = RECORDS.with_index(state, |index| {
        index.get(hostname).filter(|(holder, verified)| *verified && holder != id).map(|(holder, _)| holder.clone())
    });
    if let Some(holder) = holder
        && crate::deployments::deployment_exists(state, &holder).await
    {
        bail!(
            "{hostname} already serves another Deployment on this installation. Clear it there with domain_clear first."
        );
    }
    Ok(())
}

fn new_token() -> String {
    format!("konae-verify-{}", Uuid::new_v4().simple())
}

pub fn resolver() -> Result<SocketAddr> {
    if let Ok(value) = std::env::var("KONAE_DNS_RESOLVER") {
        let value = value.trim();
        return value
            .parse::<SocketAddr>()
            .or_else(|_| value.parse::<IpAddr>().map(|ip| SocketAddr::new(ip, 53)))
            .map_err(|_| {
                anyhow::anyhow!(
                    "KONAE_DNS_RESOLVER must be an IP address with an optional port, such as 1.1.1.1 or 127.0.0.1:5353."
                )
            });
    }
    let conf = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    conf.lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|rest| rest.trim().split('%').next()?.parse::<IpAddr>().ok())
        .map(|ip| SocketAddr::new(ip, 53))
        .next()
        .context("No DNS resolver: set KONAE_DNS_RESOLVER or list a nameserver in /etc/resolv.conf.")
}

fn query(id: u16, name: &str) -> Vec<u8> {
    let mut packet = Vec::with_capacity(name.len() + 18);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        packet.push(label.len() as u8);
        packet.extend_from_slice(label.as_bytes());
    }
    packet.extend_from_slice(&[0, 0, 16, 0, 1]);
    packet
}

fn skip_name(packet: &[u8], mut at: usize) -> Result<usize> {
    loop {
        let length = *packet.get(at).context("The DNS answer ends inside a name.")? as usize;
        if length == 0 {
            return Ok(at + 1);
        }
        if length & 0xc0 == 0xc0 {
            return Ok(at + 2);
        }
        ensure!(length & 0xc0 == 0, "The DNS answer has a malformed name.");
        at += length + 1;
    }
}

fn parse_answer(packet: &[u8], id: u16) -> Result<Option<Vec<String>>> {
    ensure!(packet.len() >= 12, "The DNS answer is too short.");
    ensure!(u16::from_be_bytes([packet[0], packet[1]]) == id, "The DNS answer has another ID.");
    ensure!(packet[2] & 0x80 != 0, "The DNS server sent a query, not an answer.");
    ensure!(packet[2] & 0x02 == 0, "The DNS answer was truncated.");
    match packet[3] & 0x0f {
        0 => {}
        3 => return Ok(None),
        code => bail!("The DNS server answered with code {code}."),
    }
    let questions = u16::from_be_bytes([packet[4], packet[5]]);
    let answers = u16::from_be_bytes([packet[6], packet[7]]);
    let mut at = 12;
    for _ in 0..questions {
        at = skip_name(packet, at)? + 4;
    }
    let mut texts = Vec::new();
    for _ in 0..answers {
        at = skip_name(packet, at)?;
        let header = packet.get(at..at + 10).context("The DNS answer ends inside a record.")?;
        let kind = u16::from_be_bytes([header[0], header[1]]);
        let length = u16::from_be_bytes([header[8], header[9]]) as usize;
        at += 10;
        let data = packet.get(at..at + length).context("The DNS answer ends inside a record.")?;
        at += length;
        if kind != 16 {
            continue;
        }
        let mut text = Vec::new();
        let mut cursor = 0;
        while cursor < data.len() {
            let size = data[cursor] as usize;
            text.extend_from_slice(data.get(cursor + 1..cursor + 1 + size).context("The TXT record is malformed.")?);
            cursor += 1 + size;
        }
        texts.push(String::from_utf8_lossy(&text).into_owned());
    }
    Ok((!texts.is_empty()).then_some(texts))
}

pub async fn lookup_txt(server: SocketAddr, name: &str) -> Result<Option<Vec<String>>> {
    let bind: SocketAddr = if server.is_ipv4() { "0.0.0.0:0".parse()? } else { "[::]:0".parse()? };
    let socket = tokio::net::UdpSocket::bind(bind).await?;
    socket.connect(server).await?;
    let mut buffer = vec![0u8; 4096];
    for _ in 0..LOOKUP_ATTEMPTS {
        let id: u16 = rand_u16();
        socket.send(&query(id, name)).await?;
        let deadline = tokio::time::Instant::now() + LOOKUP_TIMEOUT;
        loop {
            match tokio::time::timeout_at(deadline, socket.recv(&mut buffer)).await {
                Err(_) => break,
                Ok(Err(error_value)) => return Err(error_value.into()),
                Ok(Ok(size)) if size >= 2 && u16::from_be_bytes([buffer[0], buffer[1]]) != id => continue,
                Ok(Ok(size)) => return parse_answer(&buffer[..size], id),
            }
        }
    }
    bail!("{server} did not answer within {} seconds.", LOOKUP_TIMEOUT.as_secs() * LOOKUP_ATTEMPTS as u64)
}

fn rand_u16() -> u16 {
    let bytes = Uuid::new_v4().into_bytes();
    u16::from_be_bytes([bytes[0], bytes[1]])
}

fn view(state: &AppState, deployment: &Deployment, record: Option<&Record>, dns: Option<String>) -> Value {
    let Some(record) = record else {
        return json!({"deploymentId": deployment.id, "hostname": null, "status": "none", "generatedUrl": deployment.url});
    };
    let name = record.txt_name();
    let mut value = json!({
        "deploymentId": deployment.id,
        "hostname": record.hostname,
        "status": if record.verified { "active" } else { "pending" },
        "url": deployment_url(&state.public_origin, &record.hostname),
        "generatedUrl": deployment.url,
        "record": {"type": "TXT", "name": name, "value": record.token},
        "verifiedAt": record.verified_at,
    });
    if deployment.sign_in_methods.contains(&SignInMethod::Passkey) {
        value["passkeyHost"] = json!(if routes_passkeys(deployment, record) { "custom" } else { "generated" });
        value["passkeyOrigin"] = json!(passkey_url(state, deployment));
    }
    if record.verified {
        value["next"] = json!("The alias serves. Your proxy must terminate TLS for it and forward Host unchanged.");
    } else {
        value["next"] = json!(format!(
            "Add a TXT record {name} holding {}, then call domain_set again with {}.",
            record.token, record.hostname
        ));
    }
    if let Some(dns) = dns {
        value["dns"] = json!(dns);
    }
    value
}

pub async fn admin_call(state: &AppState, deployment: &Deployment, name: &str, a: &Value) -> Result<Value> {
    RECORDS.with_recovery(state, &deployment.id, name, admin_call_inner(state, deployment, name, a)).await
}

async fn admin_call_inner(state: &AppState, deployment: &Deployment, name: &str, a: &Value) -> Result<Value> {
    match name {
        "domain_read" => {
            let mut value = view(state, deployment, read_record(state, &deployment.id).as_ref(), None);
            let rules = Rules::of(state);
            value["rules"] = json!({"suffix": rules.suffix, "installationHosts": rules.installation_hosts});
            Ok(value)
        }
        "domain_clear" => {
            let _domains = database_lock(state, "domains").await;
            let previous = read_record(state, &deployment.id);
            ensure!(!previous.as_ref().is_some_and(|r| routes_passkeys(deployment, r)), MOVE_FIRST);
            RECORDS.write(state, &deployment.id, None).await?;
            Ok(
                json!({"deploymentId": deployment.id, "cleared": previous.map(|record| record.hostname), "status": "none", "generatedUrl": deployment.url}),
            )
        }
        "domain_set" if a.get("passkeyHost").is_some() => {
            ensure!(
                deployment.sign_in_methods.contains(&SignInMethod::Passkey),
                "Enable passkeys before choosing their address."
            );
            let generated = match a["passkeyHost"].as_str() {
                Some("generated") => true,
                Some("custom") => false,
                _ => bail!("Choose generated or custom for passkeyHost."),
            };
            let _identity = AppLock::Identity.acquire(state, &deployment.id, true).await;
            let _domains = database_lock(state, "domains").await;
            let mut record = read_record(state, &deployment.id)
                .filter(|r| r.verified && Some(r.hostname.as_str()) == a["hostname"].as_str())
                .context("Verify the custom domain first. Check traffic and HTTPS before moving sign-in.")?;
            let url =
                if generated { deployment.url.clone() } else { deployment_url(&state.public_origin, &record.hostname) };
            ensure!(
                crate::app_accounts::passkeys::origin(&url).is_ok(),
                "Passkeys require the app's own HTTPS address or a localhost subdomain."
            );
            record.passkeys_on_generated = generated;
            RECORDS.write(state, &deployment.id, Some(&record)).await?;
            Ok(view(state, deployment, Some(&record), None))
        }
        "domain_set" => set(state, deployment, a["hostname"].as_str().unwrap_or_default(), resolver()).await,
        _ => bail!("Unknown tool."),
    }
}

async fn set(state: &AppState, deployment: &Deployment, raw: &str, server: Result<SocketAddr>) -> Result<Value> {
    let hostname = check_hostname(raw, &Rules::of(state))?;
    let (record, fresh) = {
        let _domains = database_lock(state, "domains").await;
        ensure_free(state, &deployment.id, &hostname).await?;
        let existing = read_record(state, &deployment.id);
        if let Some(record) = existing.as_ref().filter(|record| record.hostname == hostname && record.verified) {
            return Ok(view(state, deployment, Some(record), None));
        }
        ensure!(!existing.as_ref().is_some_and(|r| routes_passkeys(deployment, r)), MOVE_FIRST);
        let token = existing.as_ref().map(|record| record.token.clone()).unwrap_or_else(new_token);
        let (record, fresh) = match existing {
            Some(record) if record.hostname == hostname => (record, false),
            _ => (Record::pending(hostname, token), true),
        };
        RECORDS.write(state, &deployment.id, Some(&record)).await?;
        (record, fresh)
    };
    let name = record.txt_name();
    let found = match server {
        Ok(server) => lookup_txt(server, &name).await,
        Err(error_value) => Err(error_value),
    };
    let values = match found {
        Ok(Some(values)) => values,
        Ok(None) => return Ok(view(state, deployment, Some(&record), Some(format!("No TXT record at {name} yet.")))),
        Err(error_value) => {
            return Ok(view(
                state,
                deployment,
                Some(&record),
                Some(format!("The DNS lookup of {name} failed: {error_value:#}")),
            ));
        }
    };
    let Some(proof) = TxtProof::from_answer(&deployment.id, &record, &values) else {
        let shown = values
            .iter()
            .map(|value| format!("\"{}\"", value.chars().take(80).collect::<String>()))
            .collect::<Vec<_>>()
            .join(", ");
        if fresh {
            return Ok(view(
                state,
                deployment,
                Some(&record),
                Some(format!("The TXT record at {name} holds {shown}, not this token yet.")),
            ));
        }
        bail!(
            "The TXT record at {name} holds {shown}, not this Deployment's token. Set it to {} and call domain_set again.",
            record.token
        );
    };
    let current = proof.activate(state).await?;
    Ok(view(state, deployment, Some(&current), Some(format!("{name} holds the token."))))
}

struct TxtProof<'a> {
    deployment_id: &'a str,
    claim: &'a Record,
}

impl<'a> TxtProof<'a> {
    fn from_answer(deployment_id: &'a str, claim: &'a Record, values: &[String]) -> Option<Self> {
        values.iter().any(|value| value.trim() == claim.token).then_some(Self { deployment_id, claim })
    }

    async fn activate(self, state: &AppState) -> Result<Record> {
        let Self { deployment_id: id, claim: proved } = self;
        let _domains = database_lock(state, "domains").await;
        ensure_free(state, id, &proved.hostname).await?;
        let Some(mut current) = read_record(state, id)
            .filter(|current| current.hostname == proved.hostname && current.token == proved.token)
        else {
            bail!("The custom domain of this Deployment changed during the check. Call domain_set again.");
        };
        if !current.verified {
            current.passkeys_on_generated = deployment_by_id(state, id)
                .await
                .is_none_or(|app| app.sign_in_methods.contains(&SignInMethod::Passkey));
            current.verified = true;
            current.verified_at = Some(now_ms());
            RECORDS.write(state, id, Some(&current)).await?;
        }
        Ok(current)
    }
}

pub fn for_package(state: &AppState, id: &str) -> Option<String> {
    read_record(state, id).map(|record| record.hostname)
}

pub async fn arrive(state: &AppState, id: &str, hostname: Option<&str>) -> Result<()> {
    let Some(raw) = hostname else { return Ok(()) };
    let hostname = check_hostname(raw, &Rules::of(state))
        .map_err(|message| anyhow::anyhow!("The export's custom domain: {message}"))?;
    let _domains = database_lock(state, "domains").await;
    ensure_free(state, id, &hostname).await?;
    let record = Record::pending(hostname, new_token());
    RECORDS.write(state, id, Some(&record)).await
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_belongs_to_the_installation_that_configured_its_origin() {
        let root = std::env::temp_dir().join(format!("konae-own-hosts-{}", Uuid::new_v4()));
        let mut state = AppState {
            public_origin: "https://Editor.example:8443".into(),
            own_origins: vec!["not an origin".into(), "https://ops.example".into()],
            ..AppState::for_test(&root)
        };
        for host in ["editor.example", "EDITOR.example.", "ops.example"] {
            assert!(belongs_to_installation(&state, host), "{host}");
        }
        assert!(!belongs_to_installation(&state, "notes.example"));
        assert_eq!(Rules::of(&state).installation_hosts, ["editor.example", "ops.example"]);
        state.public_origin = "https://notes.example".into();
        assert!(belongs_to_installation(&state, "notes.example"));
        assert!(!belongs_to_installation(&state, "editor.example"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn hostnames_are_refused_with_the_words_the_cli_uses() {
        let file: Value = serde_json::from_str(include_str!("../domain-cases.json")).unwrap();
        let rules = Rules {
            suffix: file["context"]["suffix"].as_str().unwrap().into(),
            installation_hosts: serde_json::from_value(file["context"]["installationHosts"].clone()).unwrap(),
            reserved_namespace: None,
        };
        let cases = file["cases"].as_array().unwrap();
        assert!(cases.len() >= 20);
        for case in cases {
            let outcome = check_hostname(case["hostname"].as_str().unwrap(), &rules);
            if case["error"].is_null() {
                assert_eq!(outcome, Ok(case["hostnameOut"].as_str().unwrap().to_owned()), "{}", case["case"]);
            } else {
                crate::refusal::assert_case(case, outcome);
            }
        }
    }

    type Zone = Arc<std::sync::Mutex<HashMap<String, Vec<String>>>>;

    async fn fake_resolver(zone: Zone) -> SocketAddr {
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = vec![0u8; 512];
            loop {
                let Ok((size, peer)) = socket.recv_from(&mut buffer).await else { return };
                let end = skip_name(&buffer[..size], 12).unwrap();
                let mut labels = Vec::new();
                let mut at = 12;
                while buffer[at] != 0 {
                    let length = buffer[at] as usize;
                    labels.push(String::from_utf8_lossy(&buffer[at + 1..at + 1 + length]).into_owned());
                    at += length + 1;
                }
                let answers = zone.lock().unwrap().get(&labels.join(".")).cloned();
                let mut reply = buffer[..2].to_vec();
                reply.extend_from_slice(&[0x81, if answers.is_some() { 0x80 } else { 0x83 }, 0, 1]);
                let answers = answers.unwrap_or_default();
                reply.extend_from_slice(&(answers.len() as u16).to_be_bytes());
                reply.extend_from_slice(&[0, 0, 0, 0]);
                reply.extend_from_slice(&buffer[12..end + 4]);
                for value in answers {
                    let (first, second) = value.split_at(value.len() / 2);
                    reply.extend_from_slice(&[0xc0, 0x0c, 0, 16, 0, 1, 0, 0, 0, 60]);
                    reply.extend_from_slice(&((first.len() + second.len() + 2) as u16).to_be_bytes());
                    reply.push(first.len() as u8);
                    reply.extend_from_slice(first.as_bytes());
                    reply.push(second.len() as u8);
                    reply.extend_from_slice(second.as_bytes());
                }
                let _ = socket.send_to(&reply, peer).await;
            }
        });
        address
    }

    fn zone(records: &[(&str, &[&str])]) -> Zone {
        Arc::new(std::sync::Mutex::new(
            records
                .iter()
                .map(|(name, values)| (name.to_string(), values.iter().map(|v| v.to_string()).collect()))
                .collect(),
        ))
    }

    #[tokio::test]
    async fn the_lookup_reads_txt_records_and_tells_a_missing_name_apart() {
        let server = fake_resolver(zone(&[("_konae.notes.example.org", &["konae-verify-abc", "v=spf1 -all"])])).await;
        assert_eq!(
            lookup_txt(server, "_konae.notes.example.org").await.unwrap(),
            Some(vec!["konae-verify-abc".to_owned(), "v=spf1 -all".to_owned()])
        );
        assert_eq!(lookup_txt(server, "_konae.other.example.org").await.unwrap(), None);
    }

    fn test_state(root: &Path) -> AppState {
        AppState {
            public_origin: "https://konae.example.com".into(),
            host_suffix: "apps.example.com".into(),
            ..AppState::for_test(root)
        }
    }

    async fn publish(state: &AppState, project: &str) -> Deployment {
        let actions = json!({"version": 1, "actions": {"items.count": {"kind": "query", "access": "anonymous",
            "statement": "SELECT 1 AS n LIMIT 1", "bindings": [], "http": {"method": "GET", "path": "/api/count"}}}});
        let body = json!({
            "project": {"id": project, "name": project, "slug": project, "manifest": {},
                "files": {"actions.json": actions.to_string(), "schema.sql": ""}},
            "visibility": "public",
            "artifact": {"version": 1, "entrypoint": "index.html", "files": {"index.html": "<p>shell</p>"}}
        });
        assert_eq!(deploy(state, body.to_string().as_bytes()).await.status(), StatusCode::OK);
        state.deployments.read().await.values().find(|d| d.project_id == project).cloned().unwrap()
    }

    fn host(name: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_str(name).unwrap());
        headers
    }

    #[tokio::test]
    async fn passkey_origin_moves_only_after_the_owner_selects_a_verified_host() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-passkey-host-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await?;
        let state = test_state(&root);
        let mut app = publish(&state, "family").await;
        app.sign_in_methods = vec![SignInMethod::Passkey];
        state.deployments.write().await.insert(app.hostname.clone(), app.clone());
        let records = zone(&[]);
        let server = fake_resolver(records.clone()).await;
        let host = "family.example.org";
        let pending = set(&state, &app, host, Ok(server)).await?;
        let choose = json!({"hostname":host,"passkeyHost":"custom"});
        assert!(admin_call(&state, &app, "domain_set", &choose).await.is_err());
        records
            .lock()
            .unwrap()
            .insert("_konae.family.example.org".into(), vec![pending["record"]["value"].as_str().unwrap().to_owned()]);
        let active = set(&state, &app, host, Ok(server)).await?;
        assert_eq!(active["status"], "active");
        assert_eq!(active["passkeyOrigin"], app.url);
        assert_eq!(passkey_url(&state, &app), app.url);
        let selected = admin_call(&state, &app, "domain_set", &choose).await?;
        assert_eq!(selected["passkeyOrigin"], "https://family.example.org");
        assert!(admin_call(&state, &app, "domain_clear", &json!({})).await.is_err());
        assert!(set(&state, &app, "different.example.org", Ok(server)).await.is_err());
        admin_call(&state, &app, "domain_set", &json!({"hostname":host,"passkeyHost":"generated"})).await?;
        admin_call(&state, &app, "domain_clear", &json!({})).await?;
        assert_eq!(passkey_url(&state, &app), app.url);
        tokio::fs::remove_dir_all(root).await?;
        Ok(())
    }

    #[tokio::test]
    async fn an_alias_serves_after_its_txt_record_and_only_for_one_deployment() {
        let root = std::env::temp_dir().join(format!("konae-domain-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root);
        let notes = publish(&state, "notes").await;
        let other = publish(&state, "other").await;
        let records = zone(&[]);
        let server = fake_resolver(records.clone()).await;
        let set = |id: &str, hostname: &str| {
            let (state, id, hostname) = (state.clone(), id.to_owned(), hostname.to_owned());
            async move {
                let deployment = deployment_by_id(&state, &id).await.unwrap();
                set(&state, &deployment, &hostname, Ok(server)).await
            }
        };

        assert_eq!(
            set(&notes.id, "notes.apps.example.com").await.unwrap_err().to_string(),
            "notes.apps.example.com is under this installation's app suffix apps.example.com, where Konae names apps itself. Move the app's generated hostname there with hostname_set, or name a hostname outside the suffix."
        );
        assert!(read_record(&state, &notes.id).is_none());

        let pending = set(&notes.id, "Notes.Example.org.").await.unwrap();
        assert_eq!(pending["status"], "pending");
        assert_eq!(pending["hostname"], "notes.example.org");
        assert_eq!(pending["record"]["name"], "_konae.notes.example.org");
        assert_eq!(pending["dns"], "No TXT record at _konae.notes.example.org yet.");
        let token = pending["record"]["value"].as_str().unwrap().to_owned();
        assert!(token.starts_with("konae-verify-"));
        assert!(deployment_for(&state, &host("notes.example.org")).await.is_none());

        records.lock().unwrap().insert("_konae.notes.example.org".into(), vec!["konae-verify-someone-else".into()]);
        let wrong = set(&notes.id, "notes.example.org").await.unwrap_err().to_string();
        assert_eq!(
            wrong,
            format!(
                "The TXT record at _konae.notes.example.org holds \"konae-verify-someone-else\", not this Deployment's token. Set it to {token} and call domain_set again."
            )
        );
        assert!(deployment_for(&state, &host("notes.example.org")).await.is_none());

        records.lock().unwrap().insert("_konae.notes.example.org".into(), vec!["v=spf1 -all".into(), token.clone()]);
        let active = set(&notes.id, "notes.example.org").await.unwrap();
        assert_eq!(active["status"], "active");
        assert_eq!(active["url"], "https://notes.example.org");
        for name in ["notes.example.org", "Notes.Example.Org:443", notes.hostname.as_str()] {
            assert_eq!(deployment_for(&state, &host(name)).await.map(|d| d.id), Some(notes.id.clone()), "{name}");
        }
        assert_eq!(app_url(&state, &notes), "https://notes.example.org");
        assert_eq!(app_url(&state, &other), other.url);

        let mut from_alias = host("notes.example.org");
        from_alias.insert(header::ORIGIN, HeaderValue::from_static("https://notes.example.org"));
        assert!(same_origin(&from_alias));
        assert!(security::from_app_origin(&state, &from_alias).await);
        let mut cross = host("notes.example.org");
        cross.insert(header::ORIGIN, HeaderValue::from_str(&other.url).unwrap());
        assert!(!same_origin(&cross));
        assert_eq!(security::hsts(&state, &host("notes.example.org")), Some("max-age=31536000"));
        assert_eq!(security::hsts(&state, &host(&notes.hostname)), Some(security::HSTS));
        let request =
            Request::builder().uri("/api/count").header(header::HOST, "notes.example.org").body(Body::empty()).unwrap();
        let response = http::get_route(State(state.clone()), axum::extract::Path("api/count".into()), request).await;
        assert_eq!(response.status(), StatusCode::OK);

        let local = set(&other.id, "notes.localhost").await.unwrap_err();
        let refused = crate::refusal::of(&local).expect("domain_set refuses with a code");
        assert_eq!(
            (refused.code, local.to_string().as_str()),
            ("domain.local", "notes.localhost is a local name. Name a hostname under a domain you control.")
        );

        let taken = set(&other.id, "notes.example.org").await.unwrap_err().to_string();
        assert_eq!(
            taken,
            "notes.example.org already serves another Deployment on this installation. Clear it there with domain_clear first."
        );
        let arriving = crate::layout::data(&state.data_root, "arriving");
        tokio::fs::create_dir_all(&arriving).await.unwrap();
        assert_eq!(arrive(&state, "arriving", Some("notes.example.org")).await.unwrap_err().to_string(), taken);

        let cleared = admin_call(&state, &notes, "domain_clear", &json!({})).await.unwrap();
        assert_eq!(cleared["cleared"], "notes.example.org");
        assert!(deployment_for(&state, &host("notes.example.org")).await.is_none());
        assert!(!security::from_app_origin(&state, &from_alias).await);
        assert_eq!(deployment_for(&state, &host(&notes.hostname)).await.map(|d| d.id), Some(notes.id.clone()));

        assert_eq!(for_package(&state, &notes.id), None);
        arrive(&state, "arriving", Some("notes.example.org")).await.unwrap();
        let arrived = read_record(&state, "arriving").unwrap();
        assert!(!arrived.verified);
        assert_ne!(arrived.token, token);
        assert_eq!(serving(&state, "notes.example.org"), None);

        let shop = set(&notes.id, "shop.example.org").await.unwrap();
        let second = shop["record"]["value"].as_str().unwrap().to_owned();
        assert_ne!(second, token, "a cleared claim's token is gone");
        records.lock().unwrap().insert("_konae.shop.example.org".into(), vec![second.clone()]);
        assert_eq!(set(&notes.id, "shop.example.org").await.unwrap()["status"], "active");
        records.lock().unwrap().insert("_konae.www.example.org".into(), vec![second.clone()]);
        assert_eq!(set(&notes.id, "www.example.org").await.unwrap()["status"], "active");
        assert_eq!(serving(&state, "shop.example.org"), None);
        let restored = load_index(&root);
        assert_eq!(restored.get("www.example.org"), Some(&(notes.id.clone(), true)));
        assert_eq!(restored.get("shop.example.org"), None);
        assert_eq!(restored.get("notes.example.org"), Some(&("arriving".to_owned(), false)));
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[tokio::test]
    async fn a_txt_proof_cannot_activate_a_replaced_claim() {
        let root = std::env::temp_dir().join(format!("konae-domain-stale-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(crate::layout::apps(&root)).await.unwrap();
        let state = test_state(&root);
        let deployment = publish(&state, "notes").await;
        let server = fake_resolver(zone(&[])).await;
        let original = "notes.example.org";
        set(&state, &deployment, original, Ok(server)).await.unwrap();
        let claim = read_record(&state, &deployment.id).unwrap();
        let proof = TxtProof::from_answer(&deployment.id, &claim, std::slice::from_ref(&claim.token)).unwrap();

        let changed = "shop.example.org";
        set(&state, &deployment, changed, Ok(server)).await.unwrap();
        let replacement = read_record(&state, &deployment.id).unwrap();
        assert_eq!(replacement.token, claim.token);
        assert_eq!(
            proof.activate(&state).await.unwrap_err().to_string(),
            "The custom domain of this Deployment changed during the check. Call domain_set again."
        );
        assert_eq!(read_record(&state, &deployment.id), Some(replacement));
        assert_eq!(serving(&state, original), None);
        assert_eq!(serving(&state, changed), None);
        let _ = tokio::fs::remove_dir_all(root).await;
    }

    #[test]
    fn answers_with_another_id_or_a_failure_code_are_refused() {
        let mut packet = query(7, "_konae.example.org");
        packet[2] |= 0x80;
        assert_eq!(parse_answer(&packet, 7).unwrap(), None);
        assert!(parse_answer(&packet, 8).is_err());
        packet[3] = 0x82;
        assert!(parse_answer(&packet, 7).unwrap_err().to_string().contains("code 2"));
        assert!(parse_answer(&packet[..5], 7).is_err());
    }
}
