mod protocol;
mod registry;
mod sandbox;

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use rusqlite::Connection;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, BufReader},
    signal::unix::{SignalKind, signal},
    task::JoinSet,
    time::{Instant, interval, timeout},
};
use tokio_util::sync::CancellationToken;

use super::{
    artifacts,
    jobs::{self, Lease},
};
use crate::projects::build_identity;
use protocol::Console;
use sandbox::{JobSandbox, Sandbox};

const WALL_TIME: Duration = Duration::from_secs(300);
const HEARTBEAT: Duration = Duration::from_secs(8);
const POLICY: &str = "linux-worker-v1";

pub(crate) async fn run(root: &Path) -> Result<()> {
    let db = super::open(root)?;
    let lock = sandbox::lock(root)?;
    super::clear_profile(&db)?;
    let sandbox = Arc::new(Sandbox::open(lock)?);
    sandbox.reset().await?;

    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let stop = CancellationToken::new();
    let mut tasks = JoinSet::new();
    let outcome = tokio::select! {
        outcome = serve(root, &db, &sandbox, &stop, &mut tasks) => outcome,
        _ = term.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
    };
    stop.cancel();
    let unavailable = super::clear_profile(&db);
    while let Some(task) = tasks.join_next().await {
        match task {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("Build worker cleanup: {error:#}"),
            Err(error) => eprintln!("Build worker task: {error:#}"),
        }
    }
    sandbox.reset().await?;
    unavailable?;
    outcome
}

async fn serve(
    root: &Path,
    db: &Connection,
    sandbox: &Arc<Sandbox>,
    stop: &CancellationToken,
    tasks: &mut JoinSet<Result<()>>,
) -> Result<()> {
    artifacts::gc(db)?;
    let profile = match probe(sandbox).await? {
        Preflight::Ready(profile) => profile,
        Preflight::Unavailable(error) => return Err(error),
    };
    super::record_profile(db, &profile)?;
    let mut profile_verified = true;
    let mut tick = interval(Duration::from_millis(250));
    let mut next_heartbeat = Instant::now() + HEARTBEAT;
    let mut next_gc = Instant::now() + Duration::from_secs(60);
    let mut active = HashMap::new();
    loop {
        tokio::select! {
            Some(result) = tasks.join_next_with_id(), if !tasks.is_empty() => {
                let (task, result) = result?;
                active.remove(&task);
                if let Err(error) = result {
                    if !error.is::<jobs::LeaseLost>() {
                        return Err(error);
                    }
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                if now >= next_heartbeat {
                    profile_verified = match probe(sandbox).await? {
                        Preflight::Ready(current) => {
                            ensure!(current == profile, "The CLI build profile changed while the worker was running.");
                            super::record_profile(db, &profile)?;
                            true
                        }
                        Preflight::Unavailable(error) => {
                            super::clear_profile(db)?;
                            eprintln!("{error:#} Pausing build admission until the next check.");
                            false
                        }
                    };
                    next_heartbeat = Instant::now() + HEARTBEAT;
                }
                if now >= next_gc {
                    artifacts::gc(db)?;
                    jobs::expire(db)?;
                    next_gc = now + Duration::from_secs(60);
                }
                // Each live task owns its cgroup until it reports cleanup.
                let leased: Vec<&str> = active.values().map(String::as_str).collect();
                while let Some(lease) = if leased.is_empty() {
                    jobs::recover(db)?
                } else {
                    jobs::recover_except(db, &leased)?
                } {
                    ensure!(lease.recovery, "The store returned a runnable lease during recovery.");
                    jobs::finish(db, &lease, "failed", "worker_lost", &Value::Null)?;
                }
                if profile_verified && super::managed() && tasks.len() < 2 {
                    if let Some(lease) = jobs::claim(db)? {
                        let root = root.to_path_buf();
                        let sandbox = sandbox.clone();
                        let profile = profile.clone();
                        let stop = stop.clone();
                        let id = lease.build_id.clone();
                        let task = tasks.spawn(async move {
                            let db = super::open(&root)?;
                            run_job(db, sandbox, stop, profile, lease).await
                        });
                        active.insert(task.id(), id);
                    }
                }
            }
        }
    }
}

enum Preflight {
    Ready(Value),
    Unavailable(anyhow::Error),
}

async fn probe(sandbox: &Sandbox) -> Result<Preflight> {
    let environment = sandbox.allocate(uuid::Uuid::new_v4())?;
    let result = async {
        let _socket = registry::listen(&environment.work)?;
        if let Err(error) = registry::resolve().await {
            return if error.is::<registry::LookupUnavailable>() {
                Ok(Preflight::Unavailable(error))
            } else {
                Err(error)
            };
        }
        let mut command =
            environment.command(&["build-profile", "--json", "--verify-toolchain"])?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        let mut child = command
            .spawn()
            .context("Start the contained CI CLI preflight")?;
        let mut output = child
            .stdout
            .take()
            .context("The CLI has no stdout.")?
            .take(64 * 1024);
        let mut bytes = Vec::new();
        let outcome = timeout(Duration::from_secs(15), async {
            output.read_to_end(&mut bytes).await?;
            ensure!(
                bytes.len() < 64 * 1024,
                "The CLI profile exceeds its byte limit."
            );
            ensure!(
                child.wait().await?.success(),
                "The CLI could not verify its build resources."
            );
            let profile: Value =
                serde_json::from_slice(&bytes).context("Invalid CLI build profile.")?;
            check_profile(profile)
        })
        .await;
        environment.stop().await?;
        timeout(Duration::from_secs(5), child.wait()).await??;
        match outcome {
            Ok(result) => result.map(Preflight::Ready),
            Err(_) => Ok(Preflight::Unavailable(anyhow::anyhow!(
                "CLI build preflight timed out."
            ))),
        }
    }
    .await;
    environment.cleanup()?;
    result
}

fn check_profile(mut profile: Value) -> Result<Value> {
    let verified = profile
        .as_object_mut()
        .and_then(|object| object.remove("toolchainVerified"));
    ensure!(
        verified == Some(json!(true)),
        "The CLI did not verify its build resources."
    );
    ensure!(
        profile["architecture"] == "arm64" && profile["libc"] == "glibc",
        "The CLI did not report the managed ARM64 build profile."
    );
    for field in ["recipeVersion", "imageDigest"] {
        ensure!(
            profile[field].as_str().is_some_and(|text| !text.is_empty()),
            "Missing CLI profile field {field}."
        );
    }
    ensure!(
        profile["tools"].is_object()
            && profile["installPolicy"]["registry"] == "https://registry.npmjs.org"
            && profile["installPolicy"]["offlineHooks"] == true
            && profile["limits"]["memoryMiB"] == 1024
            && profile["limits"]["pids"] == 128,
        "The CLI did not report the managed guest limits and npm policy."
    );
    profile["workerPolicy"] = json!(POLICY);
    Ok(profile)
}

fn create_file(path: &Path, bytes: &[u8]) -> Result<()> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?
        .write_all(bytes)?;
    Ok(())
}

fn public_modules(snapshot: &Value, modules: &Value) -> Result<BTreeMap<String, Value>> {
    let modules = modules
        .as_object()
        .context("Missing frozen module settings.")?;
    let effective = if modules.is_empty() {
        snapshot["initialSettings"]["modules"]
            .as_object()
            .unwrap_or(modules)
    } else {
        modules
    };
    let mut public = BTreeMap::new();
    for (name, state) in effective {
        let Some(on) = state["on"].as_bool() else {
            continue;
        };
        let options: &[&str] = match name.as_str() {
            "files" => &["fileAccess"],
            "seo" => &["canonical", "image"],
            _ => &[],
        };
        let mut settings = json!({"on":on});
        for &option in options {
            if let Some(value) = state.get(option) {
                settings[option] = value.clone();
            }
        }
        public.insert(name.clone(), settings);
    }
    kernel::modules::validate_state(&public)?;
    Ok(public)
}

fn materialize(snapshot: &Value, modules: &Value, root: &Path) -> Result<()> {
    let files = crate::sources::decode_document(snapshot)?;
    crate::sources::check_files(&files)?;
    let app = root.join("app");
    fs::create_dir(&app)?;
    let directories = snapshot["directories"]
        .as_array()
        .context("Missing frozen source directories.")?;
    ensure!(
        directories.len() <= crate::sources::MAX_FILES,
        "Too many frozen source directories."
    );
    for path in directories {
        let path = path
            .as_str()
            .filter(|path| crate::sources::holds(path))
            .context("Invalid frozen source directory.")?;
        fs::create_dir_all(app.join(path))?;
    }
    for (path, contents) in files {
        let path = app.join(path);
        fs::create_dir_all(path.parent().context("Missing source parent directory.")?)?;
        create_file(&path, &contents)?;
    }

    let stored_manifest = &snapshot["manifest"];
    let visibility = stored_manifest["visibility"]
        .as_str()
        .filter(|value| matches!(*value, "public" | "private"))
        .context("Invalid frozen project visibility.")?;
    let mut manifest = json!({"version":1,"visibility":visibility});
    if let Some(routing @ ("pages" | "spa")) = stored_manifest["routing"].as_str() {
        manifest["routing"] = json!(routing);
    }
    kernel::calls::check_connects(stored_manifest)?;
    if let Some(connects) = stored_manifest
        .get("connects")
        .filter(|value| !value.is_null())
    {
        manifest["connects"] = connects.clone();
    }
    let mut settings = json!({
        "id": snapshot["id"], "name": snapshot["name"], "slug": snapshot["slug"],
        "visibility": visibility, "kernel": env!("CARGO_PKG_VERSION"),
        "manifest": manifest, "modules": public_modules(snapshot, modules)?,
        "directories": directories,
    });
    if let Some(encodings) = snapshot.get("encodings").filter(|value| !value.is_null()) {
        settings["sourceEncodings"] = encodings.clone();
    }
    create_file(&root.join("konae.json"), &serde_json::to_vec(&settings)?)?;
    Ok(())
}

fn cli_args(operation: &Value) -> Result<Vec<&str>> {
    match (operation["kind"].as_str(), operation["mode"].as_str()) {
        (Some("build"), Some("production")) => Ok(vec!["build", "--dir", "/work", "--jsonl"]),
        (Some("dependencies"), _) => {
            let root = operation["root"]
                .as_str()
                .filter(|root| matches!(*root, "app" | "app/build"))
                .context("Invalid dependency root.")?;
            let name = protocol::string(operation, "package", 214)?;
            let version = protocol::string(operation, "version", 128)?;
            ensure!(
                !name.starts_with('-') && semver::Version::parse(version).is_ok(),
                "Invalid dependency edit."
            );
            Ok(vec![
                "dependencies-edit",
                "--dir",
                "/work",
                "--root",
                root,
                "--package",
                name,
                "--version",
                version,
                "--jsonl",
            ])
        }
        _ => anyhow::bail!("Unknown managed build operation."),
    }
}

fn verify_lease(lease: &Lease, profile: &Value) -> Result<()> {
    let profile = super::job_profile(profile, &lease.operation);
    ensure!(
        profile == lease.operation["profile"]
            && build_identity::input_digest(&lease.candidate_digest, &lease.snapshot, &profile)?
                == lease.input_digest,
        "Build policy changed. Build the current candidate again."
    );
    ensure!(
        build_identity::candidate_digest(&lease.owner, &lease.snapshot, &lease.modules)?
            == lease.candidate_digest
            && lease.snapshot["id"] == lease.project,
        "The frozen candidate digest changed."
    );
    Ok(())
}

enum JobResult {
    Terminal(Value),
    Failed(&'static str),
    Cancelled,
}

async fn execute(
    db: &mut Connection,
    lease: &Lease,
    stop: &CancellationToken,
    environment: &JobSandbox<'_>,
    deadline: Instant,
) -> Result<JobResult> {
    let args = cli_args(&lease.operation)?;
    materialize(&lease.snapshot, &lease.modules, &environment.sources)?;
    let registry = registry::resolve().await?;
    let listener = registry::listen(&environment.work)?;
    if jobs::renew(db, lease)? {
        return Ok(JobResult::Cancelled);
    }
    if stop.is_cancelled() {
        return Ok(JobResult::Failed("worker_lost"));
    }
    let mut command = environment.command(&args)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().context("Start the contained CI CLI")?;
    let mut stdout = BufReader::new(child.stdout.take().context("The CLI has no stdout.")?);
    let mut stderr = child.stderr.take().context("The CLI has no stderr.")?;
    let running_child = &mut child;
    let result = async move {
        let mut console = Console::default();
        let mut renew = interval(Duration::from_secs(1));
        let relay = registry::serve(listener, registry);
        tokio::pin!(relay);
        let mut status = None;
        let mut stdout_open = true;
        let mut stderr_open = true;
        let mut stderr_chunk = [0; 2048];
        while status.is_none() || stdout_open || stderr_open {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return Ok(JobResult::Failed("worker_lost")),
                _ = tokio::time::sleep_until(deadline) => return Ok(JobResult::Failed("timeout")),
                _ = renew.tick() => {
                    if jobs::renew(db, lease)? {
                        return Ok(JobResult::Cancelled);
                    }
                }
                failure = &mut relay => {
                    eprintln!("Build registry relay: {:#}", failure.unwrap_err());
                    return Ok(JobResult::Failed("registry_unavailable"));
                }
                exit = running_child.wait(), if status.is_none() => status = Some(exit?),
                message = console.next(&mut stdout), if stdout_open => {
                    match message? {
                        Some(message) => {
                            if let Some(event) = console.receive(message)? {
                                jobs::append(db, lease, &event)?;
                            }
                        }
                        None => stdout_open = false,
                    }
                }
                bytes = stderr.read(&mut stderr_chunk), if stderr_open => {
                    stderr_open = bytes? != 0;
                    // The CLI carries guest stderr in JSONL. Drain the launcher pipe as well.
                }
            }
        }
        Ok(JobResult::Terminal(
            console.finish(status.context("Missing CLI exit status.")?)?,
        ))
    }
    .await;
    environment.stop().await?;
    timeout(Duration::from_secs(5), child.wait()).await??;
    result
}

enum Collected {
    Build(artifacts::CollectedBuild),
    Diff(Value),
    Failed(String, Value),
    Cancelled,
}

fn collect(lease: &Lease, environment: &JobSandbox<'_>, result: JobResult) -> Result<Collected> {
    let terminal = match result {
        JobResult::Terminal(terminal) => terminal,
        JobResult::Failed(cause) => return Ok(Collected::Failed(cause.into(), Value::Null)),
        JobResult::Cancelled => return Ok(Collected::Cancelled),
    };
    match terminal["status"].as_str() {
        Some("succeeded") if lease.operation["kind"] == "build" => {
            let collected = artifacts::collect(lease, &environment.work)?;
            ensure!(
                collected.observed_inventory() == &terminal["inventory"],
                "The artifact bytes differ from the CLI inventory."
            );
            Ok(Collected::Build(collected))
        }
        Some("succeeded") => Ok(Collected::Diff(artifacts::collect_dependencies(
            lease,
            &terminal["dependencyDiff"],
        )?)),
        Some("cancelled") => Ok(Collected::Cancelled),
        _ => Ok(Collected::Failed(
            protocol::string(&terminal, "cause", 96)?.to_owned(),
            json!({"exitCode": terminal["exitCode"], "signal": terminal["signal"]}),
        )),
    }
}

fn fail(db: &Connection, lease: &Lease, cause: &str, error: anyhow::Error) -> Result<()> {
    if error.is::<jobs::LeaseLost>() {
        return Err(error);
    }
    let message: String = error.to_string().chars().take(1024).collect();
    let code = kernel::refusal::of(&error).map_or(cause, |refusal| refusal.code);
    jobs::append(
        db,
        lease,
        &json!({
        "kind":"diagnostic", "phase":"worker", "severity":"error", "code":code, "message":message
        }),
    )?;
    jobs::finish(db, lease, "failed", cause, &Value::Null)
}

async fn run_job(
    mut db: Connection,
    sandbox: Arc<Sandbox>,
    stop: CancellationToken,
    profile: Value,
    lease: Lease,
) -> Result<()> {
    ensure!(
        !lease.recovery,
        "An expired build cannot start a second time."
    );
    if jobs::renew(&db, &lease)? {
        return jobs::finish(&db, &lease, "cancelled", "cancelled", &Value::Null);
    }
    if let Err(error) = verify_lease(&lease, &profile) {
        return fail(&db, &lease, "input_changed", error);
    }
    let deadline = Instant::now() + WALL_TIME;
    let environment = sandbox.allocate(uuid::Uuid::parse_str(&lease.build_id)?)?;
    let result = execute(&mut db, &lease, &stop, &environment, deadline).await;
    environment.stop().await?;
    let result = result.and_then(|outcome| collect(&lease, &environment, outcome));
    environment.cleanup()?;
    match result {
        Ok(Collected::Build(build)) => {
            if let Err(error) =
                jobs::finish_verified(&db, &lease, |tx| artifacts::register(tx, &lease, build))
            {
                fail(&db, &lease, "artifact_registration", error)?;
            }
        }
        Ok(Collected::Diff(diff)) => {
            if let Err(error) = jobs::finish(&db, &lease, "succeeded", "completed", &diff) {
                fail(&db, &lease, "dependency_result", error)?;
            }
        }
        Ok(Collected::Failed(cause, details)) => {
            jobs::finish(&db, &lease, "failed", &cause, &details)?
        }
        Ok(Collected::Cancelled) => {
            jobs::finish(&db, &lease, "cancelled", "cancelled", &Value::Null)?
        }
        Err(error) => fail(&db, &lease, "worker_execution", error)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_requires_verified_resources_and_guest_limits() {
        let mut profile = json!({
            "architecture":"arm64", "libc":"glibc", "recipeVersion":"1", "tools":{},
            "imageDigest":"fixture", "installPolicy":{"registry":"https://registry.npmjs.org","offlineHooks":true},
            "limits":{"memoryMiB":1024,"pids":128},
        });
        assert!(check_profile(profile.clone()).is_err());
        profile["toolchainVerified"] = json!(true);
        let checked = check_profile(profile.clone()).unwrap();
        assert_eq!(checked["workerPolicy"], POLICY);
        assert!(checked.get("toolchainVerified").is_none());
        assert_eq!(checked["limits"]["pids"], 128);
        profile["limits"]["pids"] = json!(129);
        assert!(check_profile(profile).is_err());
    }

    #[test]
    fn snapshot_preserves_bytes_and_directories_without_private_settings() {
        let root = std::env::temp_dir().join(format!("konae-worker-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let snapshot = json!({
            "id":"app_fixture", "name":"Fixture", "slug":"fixture",
            "files":{"public/asset.png":"AP8=", "index.html":"<p>fixture</p>", "keep.txt":""},
            "encodings":{"public/asset.png":"base64"},
            "directories":["empty"],
            "manifest":{
                "version":1, "visibility":"public", "routing":"pages",
                "connects":["https://fixture.test"], "signupPolicy":{"allowlist":["private@fixture.test"]}
            },
            "initialSettings":{
                "contactEmail":"private@fixture.test", "signInMethods":["google"],
                "modules":{
                    "functions":{"on":true,"privateOption":"secret-fixture"},
                    "files":{"on":true,"fileAccess":"app-users"},
                    "seo":{"on":true,"image":"share.png","canonical":"path"}
                }
            },
        });
        materialize(&snapshot, &json!({}), &root).unwrap();
        assert_eq!(
            fs::read(root.join("app/public/asset.png")).unwrap(),
            [0, 255]
        );
        assert!(fs::read(root.join("app/keep.txt")).unwrap().is_empty());
        assert!(root.join("app/empty").is_dir());
        assert!(!root.join("app/gone.txt").exists());
        assert!(!root.join("dist").exists());
        let serialized = fs::read_to_string(root.join("konae.json")).unwrap();
        let configuration: Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(
            configuration["manifest"],
            json!({
                "version":1,"visibility":"public","routing":"pages","connects":["https://fixture.test"]
            })
        );
        assert_eq!(configuration["visibility"], "public");
        assert_eq!(configuration["directories"], json!(["empty"]));
        assert_eq!(
            configuration["sourceEncodings"],
            json!({"public/asset.png":"base64"})
        );
        assert_eq!(
            configuration["modules"],
            json!({
                "functions":{"on":true},
                "files":{"on":true,"fileAccess":"app-users"},
                "seo":{"on":true,"image":"share.png","canonical":"path"}
            })
        );
        assert!(!serialized.contains("private@fixture.test"));
        assert!(!serialized.contains("secret-fixture"));

        let text_root = root.join("text-only");
        fs::create_dir(&text_root).unwrap();
        let mut text_snapshot = snapshot.clone();
        text_snapshot.as_object_mut().unwrap().remove("encodings");
        text_snapshot["files"]
            .as_object_mut()
            .unwrap()
            .remove("public/asset.png");
        materialize(&text_snapshot, &json!({}), &text_root).unwrap();
        let plain: Value =
            serde_json::from_slice(&fs::read(text_root.join("konae.json")).unwrap()).unwrap();
        assert!(plain.get("sourceEncodings").is_none());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn both_operations_use_only_ci_cli_commands() {
        let build = json!({"kind":"build","mode":"production"});
        assert_eq!(
            cli_args(&build).unwrap(),
            ["build", "--dir", "/work", "--jsonl"]
        );
        let edit = json!({"kind":"dependencies","root":"app/build","package":"@scope/example","version":"1.0.0"});
        assert_eq!(
            cli_args(&edit).unwrap(),
            [
                "dependencies-edit",
                "--dir",
                "/work",
                "--root",
                "app/build",
                "--package",
                "@scope/example",
                "--version",
                "1.0.0",
                "--jsonl",
            ]
        );
    }
}
