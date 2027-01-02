use std::{fs, os::unix::fs::symlink, path::PathBuf};

use kernel::{AppState, functions};
use uuid::Uuid;

use super::*;
use crate::builds::jobs::{self, Admission};

struct Fixture {
    root: PathBuf,
    output: PathBuf,
    db: Connection,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("konae-builds-test-{}", Uuid::new_v4()));
        let output = root.join("output");
        fs::create_dir_all(output.join("dist")).unwrap();
        fs::write(output.join("dist/index.html"), "<p>hello</p>").unwrap();
        let db = open(&root).unwrap();
        Self { root, output, db }
    }

    fn claim(&self, snapshot: &Value, modules: &Value, operation: &Value) -> Lease {
        let digest = build_identity::candidate_digest("owner-a", snapshot, modules).unwrap();
        let job = jobs::admit(
            &self.db,
            &Admission {
                assets: None,
                owner: "owner-a",
                project: snapshot["id"].as_str().unwrap(),
                request_id: "request",
                signature: "signature",
                base_revision: 3,
                candidate_digest: &digest,
                input_digest: &"a".repeat(64),
                snapshot,
                modules,
                operation,
            },
        )
        .unwrap();
        let lease = jobs::claim(&self.db).unwrap().unwrap();
        assert_eq!(job["buildId"], lease.build_id);
        lease
    }

    fn build(&self, snapshot: &Value, modules: &Value) -> Lease {
        self.claim(snapshot, modules, &json!({"kind":"build","mode":"production"}))
    }

    fn publish(&self, lease: &Lease) -> Value {
        let collected = collect(lease, &self.output, &self.root).unwrap();
        jobs::finish_verified(&self.db, lease, |tx| register(tx, lease, collected)).unwrap();
        jobs::read(&self.db, &lease.owner, &lease.project, &lease.build_id, 0).unwrap()["result"].clone()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn snapshot() -> Value {
    json!({
        "id":"app_fixture","name":"Fixture","slug":"fixture","updatedAt":1,
        "manifest":{"version":1,"visibility":"public"},
        "directories":[],"files":{"index.html":"<p>source</p>"}
    })
}

#[test]
fn inventory_digest_uses_utf8_paths_and_alphabetical_json_keys() {
    let files = Files::from([
        ("dist/😀".into(), b"x".to_vec()),
        ("dist/é".into(), "é".as_bytes().to_vec()),
        ("dist/＾".into(), vec![]),
    ]);
    assert_eq!(
        digest(&serde_json::to_vec(&inventory(&files)).unwrap()),
        "e4575ff332e04386c9c07753c9627e831167e3eee9cbdebef8f9d97bf585c0e4"
    );
}

#[test]
fn v2_manifest_keeps_the_typescript_collector_bytes_and_inventory() {
    let fixture: Value =
        serde_json::from_str(include_str!("../../../../../tests/fixtures/functions-v2-artifact/case.json")).unwrap();
    let canonical = include_bytes!("../../../../../tests/fixtures/functions-v2-artifact/canonical.json");
    let work = Fixture::new();
    let mut snapshot = snapshot();
    snapshot["files"] = fixture["sources"].clone();
    snapshot["files"]["index.html"] = fixture["outputs"]["dist/index.html"].clone();
    let lease = work.build(&snapshot, &fixture["modules"]);
    for (path, contents) in fixture["outputs"].as_object().unwrap() {
        let output = work.output.join(path);
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(output, contents.as_str().unwrap()).unwrap();
    }

    let manifest = work.output.join(SERVER_MANIFEST);
    let refused = collect(&lease, &work.output, &work.root).err().unwrap();
    assert_eq!(refused.to_string(), "Server manifest must use the canonical Functions format.");
    assert_eq!(fs::read_to_string(&manifest).unwrap(), fixture["outputs"][SERVER_MANIFEST].as_str().unwrap());
    fs::write(&manifest, canonical).unwrap();

    let collected = collect(&lease, &work.output, &work.root).unwrap();
    assert_eq!(collected.observed_inventory(), &fixture["inventory"]);
    assert_eq!(collected.artifact_digest, fixture["artifactDigest"]);
    let payload: Transfer = serde_json::from_slice(&collected.bytes).unwrap();
    assert_eq!(serde_json::to_value(&payload.inventory).unwrap(), fixture["inventory"]);
    assert_eq!(payload.artifact_digest, collected.artifact_digest);
    for (path, contents) in fixture["outputs"].as_object().unwrap() {
        let expected =
            if path == SERVER_MANIFEST { canonical.as_slice() } else { contents.as_str().unwrap().as_bytes() };
        assert_eq!(STANDARD.decode(&payload.files[path]).unwrap(), expected);
    }
}

fn function_fixture(work: &Fixture) -> (Value, Value, Vec<u8>) {
    let source = r#"{"version":1,"functions":{"ping":{"entry":"functions/ping.ts","mount":"/ping","methods":["GET"],"access":"anonymous"}}}"#;
    let bundle = "export function handle() { return new Response('pong'); }";
    let manifest = functions::read_sources(Some(source), None).unwrap().unwrap();
    let artifact = functions::ServerArtifact {
        version: 1,
        abi: functions::ABI.into(),
        manifest: manifest.clone(),
        bundles: [("ping".into(), bundle.into())].into(),
    };
    let published = functions::validate_artifact(Some(&manifest), Some(&artifact)).unwrap().unwrap();
    let server = work.output.join("server");
    fs::create_dir(&server).unwrap();
    fs::write(server.join("ping.mjs"), bundle).unwrap();
    let canonical = serde_json::to_vec_pretty(&published).unwrap();
    fs::write(server.join("manifest.json"), &canonical).unwrap();
    let mut snapshot = snapshot();
    snapshot["files"]["functions.json"] = json!(source);
    snapshot["files"]["functions/ping.ts"] = json!(bundle);
    (snapshot, json!({"functions":{"on":true}}), canonical)
}

#[tokio::test]
async fn review_transfer_and_release_resolve_the_same_frozen_bytes_after_restart() {
    let work = Fixture::new();
    let (snapshot, modules, manifest) = function_fixture(&work);
    let lease = work.build(&snapshot, &modules);
    fs::write(work.output.join("dist/asset.bin"), [255, 0, 7]).unwrap();
    let receipt = work.publish(&lease);
    let reference = receipt["buildRef"].as_str().unwrap();
    assert_ne!(reference, lease.build_id);
    fs::remove_dir_all(&work.output).unwrap();

    let state = Konae::for_test(AppState::for_test(&work.root));
    let descriptor = download(&state, "owner:owner-a", &lease.owner, &lease.project, reference).await.unwrap();
    let transfer = kernel::transfers::transfer(&state, "owner:owner-a", &descriptor).unwrap();
    assert_eq!(transfer["projectId"], lease.project);
    assert_eq!(transfer["buildDownload"], true);
    let path = kernel::transfers::transfer_path(&state, descriptor["transferId"].as_str().unwrap()).unwrap();
    let payload: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(payload["artifactDigest"], receipt["artifactDigest"]);
    assert_eq!(STANDARD.decode(payload["files"][SERVER_MANIFEST].as_str().unwrap()).unwrap(), manifest);
    assert_eq!(
        payload["inventory"].as_array().unwrap().iter().map(|file| file["path"].as_str().unwrap()).collect::<Vec<_>>(),
        ["dist/asset.bin", "dist/index.html", "server/manifest.json", "server/ping.mjs"]
    );
    let reviewed = resolve(&state, &lease.owner, &lease.project, reference).await.unwrap();
    assert_eq!(reviewed.project, snapshot);
    assert_eq!(reviewed.modules, modules);
    assert_eq!(reviewed.base_revision, 3);
    assert_eq!(reviewed.input_digest, lease.input_digest);
    assert_eq!(reviewed.candidate_digest, lease.candidate_digest);
    assert_eq!(reviewed.artifact_digest, receipt["artifactDigest"]);
    assert_eq!(receipt["expiresAt"], reviewed.expires_at);
    let decoded = kernel::artifact::decode(&serde_json::from_value(reviewed.artifact).unwrap()).unwrap();
    assert_eq!(decoded["asset.bin"], [255, 0, 7]);
    assert!(reviewed.server_artifact.unwrap()["bundles"]["ping"].as_str().unwrap().contains("pong"));

    assert!(resolve(&state, "owner-b", &lease.project, reference).await.is_err());
    assert!(download(&state, "owner:owner-a", &lease.owner, "app_other", reference).await.is_err());
    work.db
        .execute(
            "UPDATE build_artifacts SET payload=?1 WHERE id=?2",
            params![
                serde_json::to_vec(&json!({
                    "inventory":payload["inventory"], "artifactDigest":payload["artifactDigest"], "files":{}
                }))
                .unwrap(),
                reference
            ],
        )
        .unwrap();
    let error = resolve(&state, &lease.owner, &lease.project, reference).await.err().unwrap();
    assert_eq!(error.to_string(), "Reviewed artifact bytes changed.");
}

#[test]
fn build_assets_expire_with_the_job() {
    let work = Fixture::new();
    let mut project = snapshot();
    let hash = "b".repeat(64);
    project["assetsBundle"] = json!(hash);
    let lease =
        work.claim(&project, &json!({}), &json!({"kind":"build","mode":"production","assetsTransferId":"upload"}));
    let dir = crate::builds::assets::directory(&work.root, &lease.project).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(&hash), b"[]\n").unwrap();
    fs::write(dir.join("orphan"), b"obsolete").unwrap();
    crate::builds::assets::gc(&work.root, &work.db).unwrap();
    assert!(dir.join(&hash).exists());
    assert!(!dir.join("orphan").exists());
    work.db.execute("UPDATE build_jobs SET expires_at=1", []).unwrap();
    crate::builds::assets::gc(&work.root, &work.db).unwrap();
    assert!(!dir.exists());
}

#[test]
fn checks_static_references_before_registering_a_build() {
    let work = Fixture::new();
    let lease = work.build(&snapshot(), &json!({}));
    let dist = work.output.join("dist");
    fs::write(
        dist.join("index.html"),
        r#"<script>const text = '<img src="/assets/ignored">'</script>
        <img src="https://cdn.example/assets/external">
        <style>body { background: url('/assets/cover%20photo.png?v=1') }</style>"#,
    )
    .unwrap();
    let error = collect(&lease, &work.output, &work.root).err().unwrap();
    assert!(error.to_string().contains("assets/cover photo.png"));
    fs::create_dir(dist.join("assets")).unwrap();
    fs::write(dist.join("assets/cover photo.png"), b"image").unwrap();
    collect(&lease, &work.output, &work.root).unwrap();
    fs::write(dist.join("theme.css"), b"@font-face { src: url(assets/font.woff2) }").unwrap();
    let error = collect(&lease, &work.output, &work.root).err().unwrap();
    assert!(error.to_string().contains("assets/font.woff2"));
}

#[test]
fn rejects_links_special_files_and_oversized_trees() {
    let work = Fixture::new();
    let lease = work.build(&snapshot(), &json!({}));
    let link = work.output.join("dist/logo.png");
    let source = work.output.join("dist/index.html");
    symlink(&source, &link).unwrap();
    assert!(collect(&lease, &work.output, &work.root).is_err());
    fs::remove_file(&link).unwrap();
    fs::hard_link(&source, &link).unwrap();
    assert!(collect(&lease, &work.output, &work.root).is_err());
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    symlink(&link, work.output.join("server")).unwrap();
    assert!(collect(&lease, &work.output, &work.root).is_err());
    fs::remove_file(work.output.join("server")).unwrap();
    let fifo = link.join("file");
    let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    assert!(collect(&lease, &work.output, &work.root).is_err());
    fs::remove_file(fifo).unwrap();
    fs::File::create(link.join("large.bin")).unwrap().set_len(kernel::size::ARTIFACT_BYTES as u64).unwrap();
    assert!(collect(&lease, &work.output, &work.root).err().unwrap().to_string().contains("16 MiB"));
}

#[test]
fn rejects_incomplete_server_output_and_manifest_hash_changes() {
    let work = Fixture::new();
    let (snapshot, modules, _) = function_fixture(&work);
    let lease = work.build(&snapshot, &modules);
    let observed = collect(&lease, &work.output, &work.root).unwrap();
    assert_eq!(observed.observed_inventory(), &serde_json::from_slice::<Value>(&observed.bytes).unwrap()["inventory"]);
    let conflict = work.output.join("dist/ping");
    fs::write(&conflict, "overlaps the function route").unwrap();
    let error = collect(&lease, &work.output, &work.root).err().unwrap();
    assert_eq!(kernel::refusal::of(&error).unwrap().code, "function.mount-conflict");
    fs::remove_file(conflict).unwrap();

    let server = work.output.join("server");
    fs::write(server.join("extra.mjs"), "export const handle = () => null;").unwrap();
    assert!(collect(&lease, &work.output, &work.root).is_err());
    fs::remove_file(server.join("extra.mjs")).unwrap();
    fs::write(server.join("ping.mjs"), "export const handle = () => new Response('changed');").unwrap();
    let error = collect(&lease, &work.output, &work.root).err().unwrap();
    assert_eq!(kernel::refusal::of(&error).unwrap().code, "function.artifact-digest");
    fs::remove_file(server.join("ping.mjs")).unwrap();
    assert!(collect(&lease, &work.output, &work.root).is_err());
}

#[test]
fn terminal_and_artifacts_rollback_together_and_gc_preserves_expiry() {
    let work = Fixture::new();
    let lease = work.build(&snapshot(), &json!({}));
    let collected = collect(&lease, &work.output, &work.root).unwrap();
    assert!(
        jobs::finish_verified(&work.db, &lease, |tx| {
            register(tx, &lease, collected)?;
            anyhow::bail!("Simulate interruption before committing verified work.")
        })
        .is_err()
    );
    let reopened = open(&work.root).unwrap();
    assert_eq!(count_refs(&reopened), 0);
    assert_eq!(jobs::read(&reopened, &lease.owner, &lease.project, &lease.build_id, 0).unwrap()["state"], "running");

    let receipt = work.publish(&lease);
    let reference = receipt["buildRef"].as_str().unwrap();
    let expires = receipt["expiresAt"].as_u64().unwrap();
    expire(&reopened, expires - 1).unwrap();
    assert!(load(&reopened, &lease.owner, &lease.project, reference, expires - 1).is_ok());
    let other_owner = load(&reopened, "owner-b", &lease.project, reference, expires - 1).err().unwrap();
    assert_eq!(other_owner.to_string(), "Build reference not found.");
    expire(&reopened, expires).unwrap();
    expire(&reopened, expires).unwrap();
    assert_eq!(count_refs(&reopened), 0);
    let error = load(&reopened, &lease.owner, &lease.project, reference, expires).err().unwrap();
    assert_eq!(error.to_string(), "Build reference expired.");
}

fn count_refs(db: &Connection) -> u64 {
    db.query_row("SELECT count(*) FROM build_artifacts", [], |row| row.get(0)).unwrap()
}

#[test]
fn cancellation_wins_before_registering_collected_output() {
    let work = Fixture::new();
    let lease = work.build(&snapshot(), &json!({}));
    let collected = collect(&lease, &work.output, &work.root).unwrap();
    jobs::cancel(&work.db, &lease.owner, &lease.project, &lease.build_id).unwrap();
    jobs::finish_verified(&work.db, &lease, |tx| register(tx, &lease, collected)).unwrap();
    let page = jobs::read(&work.db, &lease.owner, &lease.project, &lease.build_id, 0).unwrap();
    assert_eq!(page["state"], "cancelled");
    assert!(page["result"].get("buildRef").is_none());
    assert_eq!(count_refs(&work.db), 0);
}

#[test]
fn retained_byte_budgets_leave_live_references_in_place() {
    let work = Fixture::new();
    let lease = work.build(&snapshot(), &json!({}));
    let receipt = work.publish(&lease);
    let expires = receipt["expiresAt"].as_u64().unwrap();
    work.db.execute("UPDATE build_artifacts SET retained_bytes=?1", [PROJECT_BYTES]).unwrap();
    assert!(check_quota(&work.db, &lease.owner, &lease.project, expires - 1, 1).is_err());
    assert!(check_quota(&work.db, &lease.owner, "another-project", expires - 1, 1).is_ok());
    work.db.execute("UPDATE build_artifacts SET retained_bytes=?1", [OWNER_BYTES]).unwrap();
    assert!(check_quota(&work.db, &lease.owner, "another-project", expires - 1, 1).is_err());
    assert!(check_quota(&work.db, "another-owner", "another-project", expires - 1, 1).is_ok());
    work.db.execute("UPDATE build_artifacts SET retained_bytes=?1", [INSTALLATION_BYTES]).unwrap();
    assert!(check_quota(&work.db, "another-owner", "another-project", expires - 1, 1).is_err());
    assert!(check_quota(&work.db, &lease.owner, &lease.project, expires, 1).is_ok());
}

#[test]
fn dependency_result_is_root_scoped_and_accepts_a_lock_larger_than_one_page() {
    let work = Fixture::new();
    let lease = work.claim(
        &snapshot(),
        &json!({}),
        &json!({"kind":"dependencies","root":"app/build","package":"example","version":"1.0.0"}),
    );
    let manifest = json!({"dependencies":{"example":"1.0.0"}});
    let lock = json!({"lockfileVersion":3,"packages":{
        "":manifest, "node_modules/example":{"version":"1.0.0"}
    }});
    let mut files = json!({"files":{
        "build/package.json":manifest.to_string(),
        "build/package-lock.json":format!("{}{}", lock, " ".repeat(70_000)) }});
    assert_eq!(collect_dependencies(&lease, &files).unwrap()["dependencyDiff"], files);
    files["files"]["index.html"] = json!("extra file");
    assert!(collect_dependencies(&lease, &files).is_err());
    files["files"].as_object_mut().unwrap().remove("index.html");
    files["files"]["build/package-lock.json"] = json!(lock.to_string().replace("1.0.0", "1.0.1"));
    assert!(collect_dependencies(&lease, &files).is_err());
}
