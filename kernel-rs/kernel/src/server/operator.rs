use std::io::Read;

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::installation::Installation;
use crate::{
    AppState, Deployment, Settings, SignupMode, Startup, admin_database, copies, file_store, find_project_deployment,
    http, invitations, layout, recovery, runtime,
};

const COMMANDS: &[&str] = &[
    "passkey",
    "users",
    "invite",
    "suspend",
    "resume",
    "signup-policy",
    "module",
    "modules",
    "api-key",
    "secret",
    "sql",
    "events",
    "import",
    "maintenance",
    "enter",
    "test",
    "queues",
    "ftps",
    "rebuild",
];

pub fn usage() -> &'static str {
    "Commands on an app this Kernel serves. Add --app <id> when the data directory holds more than one app.
  kernel passkey enroll <name> | add <user-id> | restart <user-id> | reset <user-id> | revoke <user-id> <credential-id>
  kernel users [--state pending|active|suspended] [--cursor <email>]
  kernel invite <email>...
  kernel suspend <user id>
  kernel resume <user id>
  kernel signup-policy open [--passkeys]|invitation|allowlist [<email or @domain>...]
  kernel modules
  kernel rebuild --app <id> --sources-out <new-folder> | --folder <built-folder> | --input <release.json>
  kernel module <name> on|off
  kernel api-key list
  kernel api-key create <name> [--action <name>]... [--files public|private]...
  kernel api-key revoke <key id>
  kernel secret list
  kernel secret set <name> [--use route|call|google]   reads the value from standard input
  kernel sql <statement>
  kernel events --from <YYYY-MM-DD> --to <YYYY-MM-DD>
  kernel capabilities
  kernel inventory [--policy]   inspect the installation or print its store policies
  kernel schema fingerprint --schema <schema.sql> | --database <database.sqlite>
  kernel test status [--app <id>]
  kernel test schedule <action|cron:id> [--app <id>]
  kernel test calls [--app <id>]
  kernel test intake <source> --path <relative-path> --file <completed-file> [--delivery-key <key>] [--app <id>]
  kernel test reply <call id> [--app <id>]   reads response JSON from standard input
  kernel test reset-effects [--app <id>]   retires pending work after a stopped local reset
  kernel prepare-functions   fill the Functions cache for this version while another Kernel serves the data directory
  kernel queues preflight|migrate|rollback <backup>   migrate legacy queues while consumers are stopped
  kernel ftps status   show the installation's saved FTPS listener settings
  kernel maintenance on|off
  kernel enter <email>   prints a one-time link that signs this browser in as the account, for 2 minutes
  kernel import <folder> [--confirm-schema <confirmation>]   replaces the app's data with the data/ of an exported folder, after a backup"
}

pub const MAIL_KEY_FILE: &str = "mail-key";

pub fn mail_key(data_root: &std::path::Path) -> Result<String> {
    use std::io::Write;
    let path = data_root.join(MAIL_KEY_FILE);
    if let Some(key) = read_mail_key(&path)? {
        return Ok(key);
    }
    std::fs::create_dir_all(data_root)?;
    let key = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let staging = data_root.join(format!(".{MAIL_KEY_FILE}-{}", Uuid::new_v4()));
    let mut file = crate::private_file_options()
        .write(true)
        .create_new(true)
        .open(&staging)
        .with_context(|| format!("Could not write {}", path.display()))?;
    let published = (|| -> Result<String> {
        file.write_all(key.as_bytes())?;
        file.sync_all()?;
        match std::fs::hard_link(&staging, &path) {
            Ok(()) => {
                #[cfg(unix)]
                std::fs::File::open(data_root)?.sync_all()?;
                Ok(key)
            }
            Err(error_value) if error_value.kind() == std::io::ErrorKind::AlreadyExists => {
                read_mail_key(&path)?.with_context(|| format!("{} cannot be read", path.display()))
            }
            Err(error_value) => {
                Err(anyhow::Error::from(error_value).context(format!("Could not write {}", path.display())))
            }
        }
    })();
    drop(file);
    let _ = std::fs::remove_file(staging);
    published
}

fn read_mail_key(path: &std::path::Path) -> Result<Option<String>> {
    let Some(kept) = crate::optional_file(std::fs::read_to_string(path))
        .with_context(|| format!("{} cannot be read", path.display()))?
    else {
        return Ok(None);
    };
    ensure!(
        kept.len() >= 32,
        "{} holds no key. Remove it, and the next start writes a new one; queued links sealed with the old key stop working.",
        path.display()
    );
    Ok(Some(kept))
}

pub async fn command(installation: &Installation) -> Result<bool> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|name| name == "capabilities") {
        ensure!(args.len() == 1, "kernel capabilities takes no arguments.");
        println!(
            "{}",
            serde_json::to_string_pretty(&{
                let mut capabilities = crate::execution::capabilities();
                capabilities["kernel"] = json!(env!("CARGO_PKG_VERSION"));
                capabilities["functionsIpc"] = json!(konae_functions_executor::protocol::ABI);
                capabilities
            })?
        );
        return Ok(true);
    }
    if args.first().is_some_and(|name| name == "schema") {
        let mut words = Arguments::new(&args[1..]);
        ensure!(words.next().as_deref() == Some("fingerprint"), "{}", usage());
        let schema = words.option("schema")?;
        let database = words.option("database")?;
        ensure!(words.rest().is_empty(), "{}", usage());
        let fingerprint = schema_fingerprint(schema.as_deref(), database.as_deref())?;
        println!("{}", json!({"fingerprint": fingerprint}));
        return Ok(true);
    }
    if matches!(args.first().map(String::as_str), Some("help" | "--help")) {
        println!("{}", usage());
        return Ok(true);
    }
    let Some(name) = args.first().filter(|name| COMMANDS.contains(&name.as_str())) else {
        return Ok(false);
    };
    if name == "ftps" {
        let mut words = Arguments::new(&args[1..]);
        ensure!(
            words.next().as_deref() == Some("status") && words.rest().is_empty(),
            "kernel ftps status\n{}",
            usage()
        );
        let startup = Startup::from_env()?;
        println!("{}", serde_json::to_string_pretty(&crate::ftps::configured_status(&startup.data_root)?)?);
        return Ok(true);
    }
    let mut words = Arguments::new(&args[1..]);
    let app = words.option("app")?;
    let startup = Startup::from_env()?;
    let _stopped = if name == "queues" {
        Some(crate::file_store::hold_while_stopped(&startup.data_root, "queue migration")?)
    } else {
        None
    };
    if name == "queues" {
        crate::app_recovery::storage::validate_admission(&startup.data_root, None)
            .context("Queue migration is needed only before enabling installation storage.")?;
        ensure!(
            crate::app_recovery::StorageConfig::from_env()?.is_none(),
            "Queue migration is needed only before enabling installation storage."
        );
        ensure!(
            std::env::var("KONAE_QUEUE_CONSUMERS_PAUSED").as_deref() == Ok("1"),
            "Stop the Kernel service and set KONAE_QUEUE_CONSUMERS_PAUSED=1 for this offline queue operation."
        );
        let deployments =
            crate::installation::queue_migration::deployments(&startup.data_root, &startup.hosts.public_origin)?;
        let answer = queues_command(&startup.data_root, &deployments, &mut words)?;
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(true);
    }
    let _kernel_lock = (!startup.execution_mode.is_test() || matches!(name.as_str(), "import" | "rebuild"))
        .then(|| crate::file_store::hold_kernel_lock(&startup.data_root))
        .transpose()?;
    let _operation = crate::file_store::external_operation(&startup.data_root)?;
    let _generation = if name == "import" {
        Some(crate::file_store::external_operation(&layout::apps(&startup.data_root))?)
    } else {
        None
    };
    let state = crate::state_from_env(&startup, installation.clone(), &mail_key(&startup.data_root)?, Vec::new(), None)
        .await?
        .0;
    let answer = run_on_app(&state, name, app, &mut words).await;
    // Another volume can write to the app only once this one gives up its lease.
    state.shutdown_exporters().await;
    println!("{}", answer?);
    Ok(true)
}

async fn run_on_app(state: &AppState, name: &str, app: Option<String>, words: &mut Arguments) -> Result<String> {
    if name == "rebuild" {
        let id = app.context("rebuild requires --app <id>.")?;
        let _app_handle = state.open_app(&id).await?;
        let file = words.option("input")?;
        let output = words.option("sources-out")?;
        let folder = words.option("folder")?;
        ensure!(
            [file.is_some(), output.is_some(), folder.is_some()].into_iter().filter(|set| *set).count() == 1,
            "rebuild requires exactly one of --sources-out <new-folder>, --folder <built-folder> or --input <release.json>."
        );
        ensure!(words.rest().is_empty(), "{}", usage());
        if let Some(output) = output {
            let path = crate::installation::source_objects::write_released(
                &state.data_root,
                &id,
                std::path::Path::new(&output),
            )
            .await?;
            return Ok(json!({"appId":id,"sources":path}).to_string());
        }
        if let Some(folder) = folder {
            crate::deployments::rebuild_from_folder(state, &id, std::path::Path::new(&folder)).await?;
            return Ok(json!({"appId":id,"rebuilt":true}).to_string());
        }
        let file = file.expect("one rebuild input was checked");
        let bytes = read_rebuild_input(std::path::Path::new(&file))?;
        let input = crate::functions::parse_deploy_input(serde_json::from_slice(&bytes)?)?;
        crate::deployments::rebuild_deployment(state, &id, input).await?;
        return Ok(json!({"appId":id,"rebuilt":true}).to_string());
    }
    let id = app_id(state, app).await?;
    let _app_handle = state.open_app(&id).await?;
    let answer =
        if name == "test" { test_command(state, &id, words).await } else { run(state, &id, name, words).await };
    ensure!(crate::usage::flush_status(), "Could not drain operator Usage writes.");
    state.app_recovery.verify_available("installation").await?;
    state.app_recovery.verify_available(&id).await?;
    Ok(serde_json::to_string_pretty(&answer?)?)
}

fn read_rebuild_input(path: &std::path::Path) -> Result<Vec<u8>> {
    const LIMIT: usize = crate::size::MAX_RELEASE_JSON_BYTES;
    const TOO_LARGE: &str = "Rebuild payload exceeds the release limit.";
    let file = std::fs::File::open(path)?;
    let len = file.metadata().ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
    ensure!(len <= LIMIT as u64, TOO_LARGE);
    let mut bytes = Vec::with_capacity(len as usize + 1);
    // The file may grow after the length check or have no known length.
    file.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, TOO_LARGE);
    Ok(bytes)
}

fn schema_fingerprint(schema: Option<&str>, database: Option<&str>) -> Result<String> {
    match (schema, database) {
        (Some(path), None) => {
            let sql = std::fs::read_to_string(path).with_context(|| format!("Cannot read {path}"))?;
            Ok(crate::schema_transform::fingerprint_schema(&sql)?)
        }
        (None, Some(path)) => {
            let connection = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .with_context(|| format!("Cannot read {path}"))?;
            Ok(crate::schema_transform::fingerprint(&connection)?)
        }
        _ => bail!("Choose exactly one of --schema <schema.sql> or --database <database.sqlite>."),
    }
}

async fn test_command(state: &AppState, id: &str, words: &mut Arguments) -> Result<Value> {
    ensure!(state.execution_mode.is_test(), "Kernel test controls require KONAE_EXECUTION_MODE=test.");
    match words.next().as_deref() {
        Some("status") => {
            ensure!(words.rest().is_empty(), "{}", usage());
            let deployment = served(state, id).await?;
            Ok(json!({"mode": "test", "pausedSchedules": crate::schedule::paused_schedules(&deployment)}))
        }
        Some("schedule") => {
            let action = words.required("a scheduled action name or cron:id")?;
            ensure!(words.rest().is_empty(), "{}", usage());
            let deployment = served(state, id).await?;
            crate::schedule::run_manually(state, &deployment, &action).await
        }
        Some("calls") => {
            ensure!(words.rest().is_empty(), "{}", usage());
            Ok(json!({"calls": crate::calls::list_test_calls_for_app(state, id).await?}))
        }
        Some("intake") => {
            let source = words.required("a declared source ID")?;
            let relative_path = words.required_option("path")?;
            let staged = words.required_option("file")?;
            let delivery_key = words.option("delivery-key")?;
            ensure!(words.rest().is_empty(), "{}", usage());
            let deployment = served(state, id).await?;
            let accepted = crate::file_intake::accept_staged(
                state,
                &deployment,
                &source,
                std::path::Path::new(&staged),
                &relative_path,
                delivery_key.as_deref(),
            )
            .await?;
            Ok(serde_json::to_value(accepted)?)
        }
        Some("reply") => {
            let call = words.required("the captured call's ID")?;
            ensure!(words.rest().is_empty(), "{}", usage());
            let (number, outcome) = read_test_reply(std::io::stdin().lock())?;
            let result = crate::calls::submit_synthetic_response(state, id, &call, number, outcome).await?;
            Ok(
                json!({"accepted": result == crate::calls::SyntheticSubmission::Accepted, "callId": call, "responseNumber": number}),
            )
        }
        Some("reset-effects") => {
            ensure!(words.rest().is_empty(), "{}", usage());
            let calls = crate::calls::retire_after_local_reset(state, id).await?;
            let root = state.data_root.clone();
            let app = id.to_owned();
            let mail = tokio::task::spawn_blocking(move || -> Result<usize> {
                [crate::mail::TEST_MAIL_DATABASE, crate::mail::MAIL_DATABASE].into_iter().try_fold(0, |total, name| {
                    Ok(total + crate::mail::end_pending_for_local_reset(&root.join(name), &app)?)
                })
            })
            .await??;
            Ok(json!({"callsRetired": calls, "mailRetired": mail}))
        }
        _ => bail!("{}", usage()),
    }
}

fn queues_command(data_root: &std::path::Path, deployments: &[Deployment], words: &mut Arguments) -> Result<Value> {
    let operation = words.required("preflight, migrate or rollback")?;
    match operation.as_str() {
        "preflight" | "migrate" => {
            ensure!(words.rest().is_empty(), "kernel queues {operation}");
            let report = if operation == "migrate" {
                crate::installation::queue_migration::migrate(data_root, deployments)?
            } else {
                crate::installation::queue_migration::preflight(data_root, deployments)?
            };
            Ok(serde_json::to_value(report)?)
        }
        "rollback" => {
            let backup = words.required("the backup path returned by queue migration")?;
            ensure!(words.rest().is_empty(), "kernel queues rollback <backup>");
            crate::installation::queue_migration::rollback(data_root, std::path::Path::new(&backup))?;
            Ok(json!({"rolledBack": true, "backup": backup}))
        }
        _ => anyhow::bail!("kernel queues preflight|migrate|rollback <backup>"),
    }
}

fn read_test_reply(reader: impl Read) -> Result<(i64, crate::calls::SyntheticOutcome)> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Reply {
        Http(HttpReply),
        Network(NetworkReply),
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct HttpReply {
        response_number: i64,
        status: u16,
        body: Value,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct NetworkReply {
        response_number: i64,
        error: String,
    }

    let mut bytes = Vec::new();
    reader.take(65_537).read_to_end(&mut bytes).context("Could not read response JSON from standard input")?;
    ensure!(bytes.len() <= 65_536, "Synthetic response exceeds 64 KiB.");
    let reply: Reply = serde_json::from_slice(&bytes)
        .context("Reply JSON needs a positive responseNumber and either status (100 to 599) with body, or error.")?;
    let (number, outcome) = match reply {
        Reply::Http(reply) => {
            ensure!((100..=599).contains(&reply.status), "HTTP status must be between 100 and 599.");
            let body = match reply.body {
                Value::String(text) => text.into_bytes(),
                value => serde_json::to_vec(&value)?,
            };
            (reply.response_number, crate::calls::SyntheticOutcome::Http { status: reply.status, body })
        }
        Reply::Network(reply) => {
            ensure!(!reply.error.is_empty(), "Reply error must not be empty.");
            (reply.response_number, crate::calls::SyntheticOutcome::Network { error: reply.error })
        }
    };
    ensure!(number > 0, "Reply JSON needs a positive responseNumber.");
    Ok((number, outcome))
}

async fn run(state: &AppState, id: &str, name: &str, words: &mut Arguments) -> Result<Value> {
    if name == "secret" {
        let deployment = find_project_deployment(&*state.deployments.read().await, id);
        if words.words.first().map(String::as_str) == Some("set")
            && let Some(deployment) = deployment.as_ref()
        {
            state.app_recovery.allow_store_change(&deployment.id, "change app secrets")?;
        }
        return match words.next().as_deref() {
            Some("list") => http::secrets_call(
                &*http::read_secrets(&state.data_root, id)?,
                id,
                deployment.as_ref(),
                "secrets_list",
                &json!({}),
            ),
            Some("set") => {
                let usage = words.option("use")?;
                let secret = words.required("the secret's name")?;
                let mut value = String::new();
                std::io::stdin().read_to_string(&mut value).context("Could not read the value from standard input")?;
                let mut arguments = json!({"name": secret, "value": value.trim_end_matches(['\r', '\n'])});
                if let Some(usage) = usage {
                    arguments["use"] = json!(usage);
                }
                http::secrets_call(
                    &*http::secrets_store(&state.data_root, id)?,
                    id,
                    deployment.as_ref(),
                    "secret_set",
                    &arguments,
                )
            }
            _ => bail!("{}", usage()),
        };
    }
    if name == "import" {
        return import(state, id, words).await;
    }
    let deployment = served(state, id).await?;
    let subcommand = words.words.first().map(String::as_str);
    if matches!(name, "module" | "invite" | "suspend" | "resume" | "signup-policy" | "maintenance" | "sql")
        || (name == "api-key" && subcommand != Some("list"))
    {
        state.app_recovery.allow_store_change(&deployment.id, "change app state")?;
    }
    match name {
        "passkey" => {
            let action = words.required("enroll, add, restart, reset or revoke")?;
            let target = words.required("display name or user ID")?;
            let key = if action == "revoke" { words.required("credential ID")? } else { String::new() };
            ensure!(words.rest().is_empty(), "Use quotes around a display name with spaces.");
            let who = std::env::var("USER").unwrap_or_else(|_| "operator".to_owned());
            crate::passkeys::manage(state, &deployment, &format!("local:{who}"), &action, &target, &key, None).await
        }
        "users" | "invite" | "suspend" | "resume" => {
            let (tool, arguments) = match name {
                "users" => {
                    let mut arguments = json!({});
                    for key in ["state", "cursor"] {
                        if let Some(value) = words.option(key)? {
                            arguments[key] = json!(value);
                        }
                    }
                    ("app_users_list", arguments)
                }
                "invite" => {
                    let emails = words.rest();
                    ensure!(!emails.is_empty(), "Name at least one email to invite.");
                    if let Some(queue) = state.accounts.queue.as_ref() {
                        queue.run_preflight().await;
                    }
                    ("app_invitations_create", json!({"emails": emails, "idempotencyKey": Uuid::new_v4().to_string()}))
                }
                "suspend" | "resume" => {
                    let user = words.required("the user's ID, as kernel users lists it")?;
                    let tool = if name == "suspend" { "app_user_suspend" } else { "app_user_resume" };
                    (tool, json!({"userId": user}))
                }
                _ => unreachable!(),
            };
            invitations::run(state, &deployment, &operator(state, id), tool, &arguments).await
        }
        "signup-policy" => signup_policy(state, deployment, words).await,
        "modules" => {
            ensure!(words.rest().is_empty(), "kernel modules takes no arguments.");
            Ok(crate::modules::read(state, &deployment))
        }
        "module" => {
            let name = words.next().context("kernel module needs a module name and on or off.")?;
            let value = words.next().context("kernel module needs on or off.")?;
            ensure!(words.rest().is_empty() && ["on", "off"].contains(&value.as_str()), "kernel module <name> on|off");
            crate::modules::set_for_app(state, &deployment.id, &name, Some(value == "on"), None, None).await
        }
        "maintenance" => {
            let on = match words.required("on or off")?.as_str() {
                "on" => true,
                "off" => false,
                _ => bail!("Say maintenance on or maintenance off."),
            };
            let _publication = crate::AppLock::lock_project_publication(state, &deployment.project_id, id, true).await;
            let result = crate::maintenance::set_for_app(state, id, on).await?;
            if !on {
                crate::modules::wake_durable_work(state, id);
            }
            Ok(result)
        }
        "enter" => {
            let email = words.required("the account's email")?;
            let user = account_with_email(state, id, &email)?;
            let who = std::env::var("USER")
                .ok()
                .filter(|name| !name.trim().is_empty())
                .map_or_else(|| "operator".to_owned(), |name| format!("operator:{name}"));
            let link = crate::enter::issue(state, &deployment, &user, &who).await?;
            let account = link["email"].as_str().unwrap_or(&email);
            eprintln!(
                "{who} may enter app {id} as {account} with this link, once, within 2 minutes. The serving Kernel logs the entry."
            );
            Ok(link)
        }
        "api-key" => {
            let (tool, arguments) = match words.next().as_deref() {
                Some("list") => ("api_keys_list", json!({})),
                Some("create") => {
                    let actions = words.options("action")?;
                    let files = words.options("files")?;
                    (
                        "api_keys_create",
                        json!({"name": words.required("the key's name")?, "actions": actions, "files": files}),
                    )
                }
                Some("revoke") => ("api_keys_revoke", json!({"keyId": words.required("the key's ID")?})),
                _ => bail!("{}", usage()),
            };
            http::api_keys_call(state, &deployment, tool, &arguments).await
        }
        "sql" => {
            let sql = words.rest().join(" ");
            ensure!(!sql.trim().is_empty(), "Give the statement in quotes.");
            let body = json!({"operation": "sql", "sql": sql});
            runtime::response_value(admin_database(state, id, body.to_string().as_bytes()).await).await
        }
        "events" => {
            let (from, to) = (words.required_option("from")?, words.required_option("to")?);
            let range = json!({"from": from, "to": to});
            Ok(json!({
                "summary": crate::usage::admin_call(&state.data_root, &deployment, "usage_summary", &range).await?,
                "calls": crate::calls::admin_call(state, &deployment, &json!({})).await?["calls"],
                "notices": crate::mail::notices_tool(state, &deployment, &json!({})).await?["notices"],
                "signals": crate::usage::admin_call(&state.data_root, &deployment, "signals_read", &json!({})).await?["signals"],
                "functionTraces": if state.execution_mode.is_test() { crate::usage::read_function_traces(&state.data_root, &deployment.id, &from, &to)? } else { Vec::new() },
            }))
        }
        _ => bail!("{}", usage()),
    }
}

async fn signup_policy(state: &AppState, deployment: Deployment, words: &mut Arguments) -> Result<Value> {
    let mode: SignupMode = serde_json::from_value(json!(words.required("open, invitation or allowlist")?))
        .map_err(|_| anyhow!("The Signup Policy is open, invitation or allowlist."))?;
    let mut given = words.rest();
    let passkeys = given.iter().any(|word| word == "--passkeys");
    given.retain(|word| word != "--passkeys");
    crate::set_signup_policy(state, &deployment.id, mode, (!given.is_empty()).then_some(given), passkeys).await
}

async fn import(state: &AppState, id: &str, words: &mut Arguments) -> Result<Value> {
    use crate::import::{Outcome, Target, import_folder};
    let confirmation = words.option("confirm-schema")?;
    let folder = std::path::PathBuf::from(words.required("the exported folder whose data/ to import")?);
    ensure!(words.rest().is_empty(), "{}", usage());
    let served = find_project_deployment(&*state.deployments.read().await, id);
    let deployment = match served {
        Some(deployment) => deployment,
        None => crate::folder::open(state, id, confirmation.as_deref()).await?,
    };
    let _guard = crate::AppLock::Project.acquire(state, &deployment.project_id, true).await;
    let target = Target::sources(state, id)?;
    match import_folder(state, &deployment, &folder, &target, confirmation.as_deref()).await? {
        Outcome::NeedsConfirmation(change) => {
            let mut details = change.losses.iter().map(|loss| loss.sentence.clone()).collect::<Vec<_>>();
            for transition in change.transformations.iter().flatten() {
                details.push(format!(
                    "Transition {} changes {} rows, with a limit of {}.",
                    transition.id, transition.affected_rows, transition.max_rows
                ));
            }
            bail!(
                "The imported data requires schema change confirmation. {} To import it, run again with --confirm-schema {}.",
                details.join(" "),
                change.confirmation().unwrap_or_default()
            )
        }
        Outcome::Imported { backup, change } => {
            Ok(json!({"imported": true, "replace": "data", "backup": backup, "schema": change.to_json()}))
        }
    }
}

fn account_with_email(state: &AppState, id: &str, email: &str) -> Result<String> {
    let path = layout::data(&state.data_root, id).join("identity.sqlite");
    let db =
        crate::app_recovery::open_read_only(&path).with_context(|| format!("{} cannot be read.", path.display()))?;
    use rusqlite::OptionalExtension;
    let normalized = crate::auth::normalize_email(email).map_err(|error_value| anyhow!(error_value.to_string()))?;
    db.query_row("SELECT id FROM app_users WHERE email = ?1", [normalized], |row| row.get(0))
        .optional()?
        .ok_or_else(|| anyhow!("This app has no account with the email {}.", email.trim()))
}

fn operator(state: &AppState, id: &str) -> invitations::Inviter {
    let email = Settings::read(&state.data_root, id).ok().and_then(|settings| settings.contact_email);
    invitations::Inviter { id: "operator".into(), email }
}

async fn served(state: &AppState, id: &str) -> Result<Deployment> {
    find_project_deployment(&*state.deployments.read().await, id).ok_or_else(|| {
        anyhow!("apps/{id} has not been served yet. Start the Kernel on it once, then run the command again.")
    })
}

async fn app_id(state: &AppState, app: Option<String>) -> Result<String> {
    if let Some(id) = app {
        ensure!(
            layout::settings(&state.data_root, &id).exists(),
            "{} holds no app {id}.",
            layout::apps(&state.data_root).display()
        );
        return Ok(id);
    }
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(layout::apps(&state.data_root))? {
        let entry = entry?;
        if entry.path().join(layout::SETTINGS_FILE).exists() {
            ids.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    match ids.as_slice() {
        [id] => Ok(id.clone()),
        [] => bail!("{} holds no app folder.", layout::apps(&state.data_root).display()),
        _ => {
            ids.sort();
            bail!("Name the app with --app <id>: {}.", ids.join(", "))
        }
    }
}

struct Arguments {
    words: Vec<String>,
}

impl Arguments {
    fn new(words: &[String]) -> Self {
        Self { words: words.to_vec() }
    }

    fn options(&mut self, name: &str) -> Result<Vec<String>> {
        let flag = format!("--{name}");
        let mut values = Vec::new();
        while let Some(index) = self.words.iter().position(|word| *word == flag) {
            ensure!(index + 1 < self.words.len() && !self.words[index + 1].starts_with("--"), "{flag} needs a value.");
            values.push(self.words.remove(index + 1));
            self.words.remove(index);
        }
        Ok(values)
    }

    fn option(&mut self, name: &str) -> Result<Option<String>> {
        let mut values = self.options(name)?;
        ensure!(values.len() <= 1, "Give --{name} once.");
        Ok(values.pop())
    }

    fn required_option(&mut self, name: &str) -> Result<String> {
        self.option(name)?.ok_or_else(|| anyhow!("Give --{name}.\n{}", usage()))
    }

    fn next(&mut self) -> Option<String> {
        (!self.words.is_empty()).then(|| self.words.remove(0))
    }

    fn required(&mut self, what: &str) -> Result<String> {
        self.next().ok_or_else(|| anyhow!("Name {what}.\n{}", usage()))
    }

    fn rest(&mut self) -> Vec<String> {
        std::mem::take(&mut self.words)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_input_accepts_the_exact_limit_and_rejects_one_more_byte() -> Result<()> {
        let root = crate::tests::TempRoot::new("konae-rebuild-input");
        std::fs::create_dir_all(&root)?;
        let path = root.join("release.json");
        let err = read_rebuild_input(&path).unwrap_err();
        assert_eq!(err.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::NotFound);
        std::fs::write(&path, b"{}")?;
        assert_eq!(read_rebuild_input(&path)?, b"{}");
        let file = std::fs::OpenOptions::new().write(true).open(&path)?;
        let limit = crate::size::MAX_RELEASE_JSON_BYTES;
        file.set_len(limit as u64)?;
        assert_eq!(read_rebuild_input(&path)?.len(), limit);
        file.set_len(limit as u64 + 1)?;
        assert_eq!(read_rebuild_input(&path).unwrap_err().to_string(), "Rebuild payload exceeds the release limit.");
        Ok(())
    }

    #[test]
    #[ignore = "measures the input read before JSON parsing and rebuild"]
    fn bench_round3_rebuild() -> Result<()> {
        use std::{io::Write, time::Instant};

        let root = crate::tests::TempRoot::new("konae-bench-rebuild");
        std::fs::create_dir_all(&root)?;
        let path = root.join("release.json");
        for (case, blocks) in [("accepted_64k", 1), ("oversize_64m", 1024)] {
            {
                let mut file = std::fs::File::create(&path)?;
                let mut block = vec![b' '; 65536];
                block[..2].copy_from_slice(b"{}");
                file.write_all(&block)?;
                block[..2].fill(b' ');
                for _ in 1..blocks {
                    file.write_all(&block)?;
                }
                file.sync_all()?;
            }
            let mut samples = Vec::new();
            for run in 0..34 {
                let start = Instant::now();
                let result = read_rebuild_input(&path);
                let elapsed = start.elapsed().as_nanos();
                if blocks == 1 {
                    let bytes = result?;
                    assert_eq!(bytes.len(), 65536);
                    assert_eq!(&bytes[..2], b"{}");
                } else {
                    assert_eq!(result.unwrap_err().to_string(), "Rebuild payload exceeds the release limit.");
                }
                if run >= 3 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("rebuild case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
        Ok(())
    }

    #[test]
    fn a_word_that_is_no_command_does_not_start_a_server() {
        assert!(refuse_unknown_command("konae", None).is_ok());
        let refused = refuse_unknown_command("konae", Some("restor")).unwrap_err().to_string();
        assert_eq!(refused, "konae has no command \"restor\". Run konae without arguments to start the server.");
    }

    #[test]
    fn concurrent_mail_key_creation_keeps_one_complete_private_key() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-mail-key-{}", Uuid::new_v4()));
        let start = std::sync::Barrier::new(4);
        let keys = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        mail_key(&root)
                    })
                })
                .collect();
            workers.into_iter().map(|worker| worker.join().unwrap()).collect::<Result<Vec<_>>>()
        })?;
        let path = root.join(MAIL_KEY_FILE);
        let saved = std::fs::read_to_string(&path)?;
        assert_eq!(saved.len(), 64);
        assert!(keys.iter().all(|key| key == &saved));
        assert_eq!(std::fs::read_dir(&root)?.count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        }
        std::fs::write(&path, "invalid")?;
        assert!(mail_key(&root).unwrap_err().to_string().contains("holds no key"));
        assert_eq!(std::fs::read_to_string(&path)?, "invalid");
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn test_reply_requires_one_bounded_outcome() {
        let (number, outcome) =
            read_test_reply(br#"{"responseNumber":2,"status":200,"body":{"ok":true}}"#.as_slice()).unwrap();
        assert_eq!(number, 2);
        assert!(
            matches!(outcome, crate::calls::SyntheticOutcome::Http { status: 200, body } if body == br#"{"ok":true}"#)
        );
        for input in [
            r#"null"#,
            r#"[]"#,
            r#"{"responseNumber":0,"error":"timeout"}"#,
            r#"{"responseNumber":1,"status":600,"body":null}"#,
            r#"{"responseNumber":1,"status":200}"#,
            r#"{"responseNumber":1,"status":200,"body":null,"error":"timeout"}"#,
            r#"{"responseNumber":1,"error":"timeout","extra":true}"#,
            r#"{"responseNumber":1,"error":""}"#,
        ] {
            assert!(read_test_reply(input.as_bytes()).is_err(), "{input}");
        }
        assert!(read_test_reply(vec![b' '; 65_537].as_slice()).is_err());
        assert!(
            matches!(read_test_reply(br#"{"responseNumber":1,"error":"timeout"}"#.as_slice()).unwrap().1, crate::calls::SyntheticOutcome::Network { error } if error == "timeout")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_first_start_writes_a_private_mail_key_and_later_ones_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("konae-mail-key-{}", Uuid::new_v4()));
        let key = mail_key(&root).unwrap();
        assert!(key.len() >= 32 && key != crate::DEFAULT_SETUP_KEY);
        let mode = std::fs::metadata(root.join(MAIL_KEY_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(mail_key(&root).unwrap(), key);
        std::fs::write(root.join(MAIL_KEY_FILE), "short").unwrap();
        assert!(mail_key(&root).unwrap_err().to_string().contains("holds no key"));
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// Call this after every command had its turn. A server that starts by mistake can take the bucket from the one that serves.
pub fn refuse_unknown_command(binary: &str, name: Option<&str>) -> Result<()> {
    if let Some(name) = name {
        bail!("{binary} has no command \"{name}\". Run {binary} without arguments to start the server.");
    }
    Ok(())
}

pub async fn operator_command(installation: &Installation) -> Result<bool> {
    if std::env::args().nth(1).as_deref() == Some("prepare-functions") {
        ensure!(std::env::args().len() == 2, "prepare-functions takes no arguments.");
        let root = std::path::PathBuf::from(crate::env("KONAE_DATA_DIR", "/data"));
        super::startup::prepare_published_functions(&root).await?;
        return Ok(true);
    }
    if std::env::args().nth(1).as_deref() == Some("storage-migrate") {
        Box::pin(copies::disk::command(installation)).await?;
        return Ok(true);
    }
    if std::env::args().nth(1).as_deref() == Some("storage-config-save") {
        ensure!(std::env::args().len() == 2, "storage-config-save takes no arguments.");
        let root = crate::Startup::from_env()?.data_root;
        let config = crate::app_recovery::StorageConfig::settled(&root)
            .await?
            .context("Set the installation storage configuration.")?;
        ensure!(!config.bootstrap, "Unset KONAE_STORAGE_BOOTSTRAP before saving installation configuration.");
        let _lock = file_store::hold_while_stopped(&root, "storage-config-save")?;
        copies::check_activation(&root)?;
        crate::app_recovery::storage::validate_admission(&root, Some(&config))?;
        config.require_enforced_conditions().await?;
        let stores = crate::app_recovery::AppRecovery::default();
        crate::app_recovery::start_installation(&root, &stores, konae_backup::database_log::HeadClaim::WhenFree)
            .await?;
        if crate::installation::historical_restore::resume(&root, &stores, &config).await? {
            bail!("Historical restore completed. Start the recovered installation before editing its configuration.");
        }
        crate::installation::configuration::preserve(&root, &config).await?;
        crate::installation::configuration::restore(&root, &config).await?;
        println!("Saved and verified the installation configuration in S3.");
        return Ok(true);
    }
    if std::env::args().nth(1).as_deref() == Some("storage-convert") {
        ensure!(std::env::args().len() == 2, "storage-convert takes no arguments.");
        Box::pin(super::startup::convert_storage(&crate::Startup::from_env()?, installation.clone())).await?;
        println!(
            "Conversion confirmed. Use KONAE_STORAGE settings for the original durability bucket and secret. Unset the legacy durability settings before starting."
        );
        return Ok(true);
    }
    if let Some(command) = std::env::args().nth(1).filter(|name| !name.starts_with('-')) {
        let startup = crate::Startup::from_env()?;
        crate::app_recovery::reject_offline_command(&startup.data_root, &command)?;
    }
    Ok(copies::history::operator_command().await?
        || Box::pin(copies::operator_command(installation)).await?
        || Box::pin(file_store::operator_command(installation)).await?
        || Box::pin(recovery::operator_command(installation)).await?
        || Box::pin(recovery::drill_check(installation)).await?)
}
