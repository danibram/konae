use std::collections::HashMap;

use base64::Engine;

use super::*;

async fn setup_settings(root: &Path, id: &str, source: &Value) {
    tokio::fs::create_dir_all(layout::folder(root, id)).await.unwrap();
    crate::Settings::new(id, source["name"].as_str().unwrap(), source["slug"].as_str().unwrap(), &source["manifest"])
        .write(root)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_digest_matches_every_case_the_editor_runs() {
    let cases: Value = serde_json::from_str(include_str!("../../source-digest-cases.json")).unwrap();
    for case in cases["cases"].as_array().unwrap() {
        let files = decode_document(case).unwrap();
        let expected = case["digest"].as_str().unwrap();
        assert_eq!(digest(files.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice()))), expected);

        // The same files written to app/ give the same digest, and dot entries and node_modules do not count.
        let app = std::env::temp_dir().join(format!("konae-digest-{}", Uuid::new_v4()));
        for (path, bytes) in &files {
            let target = app.join(path);
            tokio::fs::create_dir_all(target.parent().unwrap()).await.unwrap();
            tokio::fs::write(&target, bytes).await.unwrap();
        }
        tokio::fs::create_dir_all(app.join("node_modules/x")).await.unwrap();
        tokio::fs::write(app.join("node_modules/x/index.js"), "1").await.unwrap();
        tokio::fs::write(app.join(".DS_Store"), "1").await.unwrap();
        assert_eq!(digest_folder(&app).await.unwrap(), expected);
        let _ = tokio::fs::remove_dir_all(app).await;
    }
}

#[tokio::test]
async fn recovered_database_schema_is_idempotent_and_orders_quoted_indexes_after_tables() {
    let root = std::env::temp_dir().join(format!("konae-recovered-schema-{}", Uuid::new_v4()));
    let id = "app_schema";
    let database = layout::database(&root, id);
    tokio::fs::create_dir_all(database.parent().unwrap()).await.unwrap();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute_batch("CREATE TABLE \"notes log\"(id INTEGER PRIMARY KEY, owner_id TEXT NOT NULL); CREATE INDEX \"notes by owner\" ON \"notes log\"(owner_id); INSERT INTO \"notes log\" VALUES(1,'owner');").unwrap();
    drop(connection);

    let schema = database_schema(&root, id).unwrap();
    let table = schema.find("CREATE TABLE IF NOT EXISTS \"notes log\"").unwrap();
    let index = schema.find("CREATE INDEX IF NOT EXISTS \"notes by owner\"").unwrap();
    assert!(table < index, "tables must precede their indexes in a portable schema");
    let fresh = rusqlite::Connection::open_in_memory().unwrap();
    fresh.execute_batch(&schema).unwrap();
    fresh.execute_batch(&schema).unwrap();
    fresh.execute("INSERT INTO \"notes log\"(owner_id) VALUES('owner')", []).unwrap();
    assert_eq!(
        fresh.query_row("SELECT owner_id FROM \"notes log\"", [], |row| row.get::<_, String>(0)).unwrap(),
        "owner"
    );
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn saved_sources_are_the_files_of_app_and_read_back_the_same() {
    let root = std::env::temp_dir().join(format!("konae-sources-{}", Uuid::new_v4()));
    assert!(read(&root, "app_a").await.unwrap().is_none(), "an app without saved sources has none");
    let source = json!({
        "id": "app_a", "name": "A", "slug": "a",
        "files": {"index.html": "<main></main>", "src/main.ts": "console.log(1)", "actions.json": "{}"},
        "directories": ["public"], "manifest": {"version": 1, "visibility":"private"}, "updatedAt": 5,
    });
    setup_settings(&root, "app_a", &source).await;
    write(&root, "app_a", &source).await.unwrap();
    assert_eq!(std::fs::read_to_string(layout::sources(&root, "app_a").join("src/main.ts")).unwrap(), "console.log(1)");
    assert!(layout::sources(&root, "app_a").join("public").is_dir());
    assert_eq!(read(&root, "app_a").await.unwrap().unwrap(), source);

    let mut next = source.clone();
    next["files"] = json!({"index.html": "<main>2</main>"});
    next["directories"] = json!([]);
    write(&root, "app_a", &next).await.unwrap();
    assert_eq!(read(&root, "app_a").await.unwrap().unwrap(), next, "a file the new save leaves out is gone");
    let leftovers = std::fs::read_dir(layout::private(&root, "app_a"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().starts_with("app-"))
        .count();
    assert_eq!(leftovers, 0, "no staged or retired sources stay behind");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn metadata_read_does_not_open_saved_files() {
    let root = std::env::temp_dir().join(format!("konae-source-metadata-{}", Uuid::new_v4()));
    let source = json!({
        "id":"app_a", "name":"A", "slug":"a", "files":{"image.png":"AA=="},
        "encodings":{"image.png":"base64"}, "directories":[], "manifest":{"version":1,"visibility":"private"}, "updatedAt":5 });
    setup_settings(&root, "app_a", &source).await;
    write(&root, "app_a", &source).await.unwrap();
    tokio::fs::remove_file(layout::sources(&root, "app_a").join("image.png")).await.unwrap();
    let metadata = read_metadata(&root, "app_a").await.unwrap().unwrap();
    assert_eq!(metadata["id"], "app_a");
    assert_eq!(metadata["sourceDigest"], digest([("image.png", &[0u8][..])]));
    let exported = settings_for_export(&root, "app_a").await.unwrap();
    assert!(exported.source_encodings.is_empty());
    assert!(exported.saved_source_digest.is_none());
    assert_eq!(metadata["name"], "A");
    assert_eq!(metadata["manifest"]["version"], 1);
    assert!(read_metadata(&root, "missing").await.unwrap().is_none());
    assert_eq!(metadata["purpose"], "", "an app without index.html has an empty purpose");
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn metadata_carries_the_raw_purpose_of_index_html() {
    let root = std::env::temp_dir().join(format!("konae-source-purpose-{}", Uuid::new_v4()));
    let page = "<body data-purpose=\"Chores &amp; &quot;rota&quot;\"><main></main></body>";
    let source = json!({
        "id":"app_a", "name":"A", "slug":"a", "files":{"index.html": page},
        "directories":[], "manifest":{"version":1,"visibility":"private"}, "updatedAt":5 });
    setup_settings(&root, "app_a", &source).await;
    write(&root, "app_a", &source).await.unwrap();
    let metadata = read_metadata(&root, "app_a").await.unwrap().unwrap();
    assert_eq!(metadata["purpose"], "Chores &amp; &quot;rota&quot;");
    tokio::fs::write(layout::sources(&root, "app_a").join("index.html"), "<main></main>").await.unwrap();
    assert_eq!(read_metadata(&root, "app_a").await.unwrap().unwrap()["purpose"], "");
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn legacy_editor_metadata_migrates_into_settings_without_replacing_app_files() {
    let root = std::env::temp_dir().join(format!("konae-legacy-sources-{}", Uuid::new_v4()));
    let id = "app_legacy";
    let deployed = crate::Settings::new(
        id,
        "Deployed",
        "deployed",
        &json!({"version":1,"visibility":"private","routing":"pages"}),
    );
    deployed.write(&root).await.unwrap();
    let app = layout::sources(&root, id);
    tokio::fs::create_dir_all(app.join("empty/nested")).await.unwrap();
    tokio::fs::write(app.join("index.html"), "folder edit").await.unwrap();
    tokio::fs::write(app.join("actions.json"), "draft actions").await.unwrap();
    tokio::fs::write(app.join("schema.sql"), "CREATE TABLE draft_only(id INTEGER PRIMARY KEY);").await.unwrap();
    let database = layout::database(&root, id);
    tokio::fs::create_dir_all(database.parent().unwrap()).await.unwrap();
    rusqlite::Connection::open(&database).unwrap().execute_batch("CREATE TABLE \"live rows\"(id INTEGER PRIMARY KEY); CREATE INDEX \"live rows id\" ON \"live rows\"(id); INSERT INTO \"live rows\" VALUES(1);").unwrap();
    tokio::fs::create_dir_all(layout::dist(&root, id)).await.unwrap();
    tokio::fs::write(layout::dist(&root, id).join("index.html"), "applied artifact").await.unwrap();
    let installed = crate::Installed {
        hostname: "legacy.localhost".into(),
        created_at: 1,
        released_at: Some(2),
        source_digest: Some("old-source".into()),
        actions: "applied actions".into(),
        artifact_version: "vold".into(),
        released: None,
    };
    tokio::fs::create_dir_all(layout::private(&root, id)).await.unwrap();
    tokio::fs::write(layout::record(&root, id), serde_json::to_vec(&installed).unwrap()).await.unwrap();
    let legacy = json!({"name":"Saved draft","slug":"saved-draft","manifest":{"version":1,"visibility":"public","routing":"spa","fileAccess":"app-users"},"directories":["custom/empty"],"updatedAt":77});
    let private = layout::private(&root, id);
    tokio::fs::create_dir_all(&private).await.unwrap();
    tokio::fs::write(private.join("sources.json"), serde_json::to_vec(&legacy).unwrap()).await.unwrap();
    let opened = read(&root, id).await.unwrap().unwrap();
    assert_eq!(opened["name"], "Saved draft");
    assert_eq!(opened["files"]["index.html"], "folder edit");
    assert_eq!(opened["files"]["actions.json"], "draft actions");
    assert_eq!(opened["manifest"]["routing"], "spa");
    assert!(opened["manifest"].get("fileAccess").is_none());
    assert!(opened["directories"].as_array().unwrap().contains(&json!("custom/empty")));
    let export_settings = settings_for_export(&root, id).await.unwrap();
    assert_eq!(export_settings.name, "Saved draft");
    assert_eq!(export_settings.visibility, "public");
    assert!(export_settings.manifest.get("fileAccess").is_none());
    assert_eq!(export_settings.released.as_ref().unwrap().actions, "applied actions");
    let recovered = export_settings.released.as_ref().unwrap();
    assert!(recovered.schema_sql.contains("CREATE TABLE IF NOT EXISTS \"live rows\""));
    assert!(recovered.schema_sql.contains("CREATE INDEX IF NOT EXISTS \"live rows id\""));
    assert_eq!(
        recovered.artifact_digest.as_deref(),
        Some(
            crate::folder::version_of(&HashMap::from([("index.html".to_owned(), b"applied artifact".to_vec())]))
                .as_str()
        )
    );
    let mut changed = opened.clone();
    changed["files"]["index.html"] = json!("edited draft");
    write(&root, id, &changed).await.unwrap();
    assert!(!private.join("sources.json").exists());
    assert_eq!(read(&root, id).await.unwrap().unwrap()["files"]["index.html"], "edited draft");
    let settings = crate::Settings::read(&root, id).unwrap();
    assert_eq!(settings.name, "Saved draft");
    assert_eq!(settings.visibility, "public");
    assert_eq!(settings.manifest["routing"], "spa");
    assert_eq!(settings.released.as_ref().unwrap().actions, "applied actions");
    assert!(settings.released.as_ref().unwrap().schema_sql.contains("CREATE TABLE IF NOT EXISTS \"live rows\""));
    let expected_digest =
        crate::folder::version_of(&HashMap::from([("index.html".to_owned(), b"applied artifact".to_vec())]));
    assert_eq!(settings.released.as_ref().unwrap().artifact_digest.as_deref(), Some(expected_digest.as_str()));
    assert!(!settings.released.as_ref().unwrap().schema_sql.contains("draft_only"));
    let installed: crate::Installed =
        serde_json::from_slice(&tokio::fs::read(layout::record(&root, id)).await.unwrap()).unwrap();
    assert_eq!(installed.released.unwrap().actions, "applied actions");
    assert!(app.join("empty/nested").is_dir());
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn a_v08_folder_without_editor_metadata_reads_at_revision_zero() {
    let root = std::env::temp_dir().join(format!("konae-v08-sources-{}", Uuid::new_v4()));
    let id = "app_v08";
    crate::Settings::new(id, "Folder app", "folder-app", &json!({"version":1,"visibility":"public"}))
        .write(&root)
        .await
        .unwrap();
    let app = layout::sources(&root, id);
    tokio::fs::create_dir_all(app.join("public")).await.unwrap();
    tokio::fs::write(app.join("index.html"), "<main>old format</main>").await.unwrap();
    tokio::fs::write(app.join("public/logo.png"), [0x89, 0x50, 0xff]).await.unwrap();
    let source = read(&root, id).await.unwrap().unwrap();
    assert_eq!(source["updatedAt"], 0);
    assert_eq!(source["files"]["index.html"], "<main>old format</main>");
    assert_eq!(decode_document(&source).unwrap()["public/logo.png"], vec![0x89, 0x50, 0xff]);
    assert!(read_metadata(&root, id).await.unwrap().is_some());
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn saving_ahead_sources_keeps_the_released_rules_after_reload() {
    let root = std::env::temp_dir().join(format!("konae-released-settings-{}", Uuid::new_v4()));
    let id = "app_release";
    let mut settings = crate::Settings::new(id, "Live app", "live-app", &json!({"version":1,"visibility":"private"}));
    settings.modules.get_mut("files").unwrap()["on"] = json!(true);
    settings.modules.get_mut("files").unwrap()["fileAccess"] = json!("app-users");
    settings.write(&root).await.unwrap();
    let app = layout::sources(&root, id);
    tokio::fs::create_dir_all(&app).await.unwrap();
    tokio::fs::write(app.join("actions.json"), "old actions").await.unwrap();
    tokio::fs::write(app.join("schema.sql"), "CREATE TABLE live(id INTEGER);").await.unwrap();
    let mut deployment = settings.deployment(
        crate::Installed {
            hostname: "live-app.localhost".into(),
            created_at: 10,
            released_at: Some(20),
            source_digest: Some("old-digest".into()),
            actions: "old actions".into(),
            artifact_version: "v-old".into(),
            released: None,
        },
        "http://localhost",
    );
    deployment.released_schema = "CREATE TABLE live(id INTEGER);".into();
    crate::write_record_for_test(&root, &deployment);
    let draft = json!({
        "id":id,"name":"Draft app","slug":"draft-app","files":{"actions.json":"new actions","schema.sql":"CREATE TABLE draft(id INTEGER);","index.html":"<main>draft</main>"},
        "directories":[],"manifest":{"version":1,"visibility":"public","routing":"spa"},"updatedAt":30 });
    write(&root, id, &draft).await.unwrap();
    let metadata = read_metadata(&root, id).await.unwrap().unwrap();
    assert_eq!(metadata["sourceDigest"], digest_folder(&app).await.unwrap());
    assert_eq!(metadata["updatedAt"], 30);
    let running =
        crate::load_deployments(&root, "http://localhost").await.unwrap().remove("live-app.localhost").unwrap();
    assert_eq!(running.project_name, "Live app");
    assert_eq!(running.manifest["visibility"], "private");
    assert_eq!(running.modules["files"]["fileAccess"], "app-users");
    assert_eq!(running.actions, "old actions");
    assert_eq!(running.released_schema, "CREATE TABLE live(id INTEGER);");
    let saved_settings = crate::Settings::read(&root, id).unwrap();
    assert_eq!(saved_settings.name, "Draft app");
    assert_eq!(saved_settings.visibility, "public");
    assert_eq!(saved_settings.released.as_ref().unwrap().source_digest.as_deref(), Some("old-digest"));
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn a_refused_save_leaves_app_settings_and_installed_record_unchanged() {
    let root = std::env::temp_dir().join(format!("konae-refused-source-save-{}", Uuid::new_v4()));
    let id = "app_save_failure";
    let settings = crate::Settings::new(id, "Live", "live", &json!({"version":1,"visibility":"public"}));
    settings.write(&root).await.unwrap();
    let initial = json!({"id":id,"name":"Live","slug":"live","files":{"index.html":"old"},"directories":[],"manifest":{"version":1,"visibility":"public"},"updatedAt":1});
    write(&root, id, &initial).await.unwrap();
    let installed = crate::Installed {
        hostname: "live.localhost".into(),
        created_at: 1,
        released_at: Some(2),
        source_digest: Some("old".into()),
        actions: "old actions".into(),
        artifact_version: "v1".into(),
        released: None,
    };
    let deployment = settings.deployment(installed, "http://localhost");
    crate::write_record_for_test(&root, &deployment);
    let app = layout::sources(&root, id);
    let settings_path = layout::settings(&root, id);
    let record_path = layout::record(&root, id);
    let before_app = std::fs::read(app.join("index.html")).unwrap();
    let before_settings = std::fs::read(&settings_path).unwrap();
    let before_record = std::fs::read(&record_path).unwrap();

    let mut refused = initial.clone();
    refused.as_object_mut().unwrap().remove("name");
    refused["files"]["index.html"] = json!("must not replace the live source");
    assert!(write(&root, id, &refused).await.is_err());
    assert_eq!(std::fs::read(app.join("index.html")).unwrap(), before_app);
    assert_eq!(std::fs::read(&settings_path).unwrap(), before_settings);
    assert_eq!(std::fs::read(&record_path).unwrap(), before_record);
    let _ = tokio::fs::remove_dir_all(root).await;
}

#[tokio::test]
async fn a_file_that_is_not_utf8_is_saved_as_its_bytes_and_reads_back_as_base64() {
    let root = std::env::temp_dir().join(format!("konae-sources-{}", Uuid::new_v4()));
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0xff];
    let with_bom = "\u{feff}{\"name\":\"A\"}";
    let source = json!({
        "id": "app_a", "name": "A", "slug": "a",
        "files": {"index.html": "<main></main>", "public/logo.png": base64::engine::general_purpose::STANDARD.encode(png), "public/site.webmanifest": with_bom},
        "encodings": {"public/logo.png": "base64"},
        "directories": [], "manifest": {"version": 1, "visibility":"private"}, "updatedAt": 5,
    });
    setup_settings(&root, "app_a", &source).await;
    write(&root, "app_a", &source).await.unwrap();
    assert_eq!(std::fs::read(layout::sources(&root, "app_a").join("public/logo.png")).unwrap(), png);
    assert_eq!(
        std::fs::read_to_string(layout::sources(&root, "app_a").join("public/site.webmanifest")).unwrap(),
        with_bom,
        "a byte order mark stays"
    );
    assert_eq!(read(&root, "app_a").await.unwrap().unwrap(), source);
    assert_eq!(
        digest_folder(&layout::sources(&root, "app_a")).await.unwrap(),
        digest(decode_document(&source).unwrap().iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice()))),
    );

    let mut stale = source.clone();
    stale["encodings"] = json!({"public/gone.png": "base64"});
    assert_eq!(
        write(&root, "app_a", &stale).await.unwrap_err().to_string(),
        "The sources name an encoding for app/public/gone.png, which they do not hold."
    );
    let mut garbled = source.clone();
    garbled["files"]["public/logo.png"] = json!("not base64!");
    assert_eq!(
        write(&root, "app_a", &garbled).await.unwrap_err().to_string(),
        "app/public/logo.png is marked base64 but is not valid base64."
    );
    assert_eq!(read(&root, "app_a").await.unwrap().unwrap(), source, "a refused save changes nothing");
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_release_writes_every_file_into_app_as_its_bytes_and_a_failed_one_puts_app_back() {
    let root = std::env::temp_dir().join(format!("konae-sources-{}", Uuid::new_v4()));
    let files: Files =
        [("index.html".to_owned(), b"<main></main>".to_vec()), ("public/logo.png".to_owned(), vec![0x89, 0, 0xff])]
            .into();
    let staged = stage_release(&root, "app_a", &files, []).await.unwrap();
    assert!(!layout::sources(&root, "app_a").exists(), "staging leaves app/ alone");
    staged.swap().await.unwrap().finish().await;
    assert_eq!(std::fs::read(layout::sources(&root, "app_a").join("public/logo.png")).unwrap(), vec![0x89, 0, 0xff]);

    let next: Files = [("index.html".to_owned(), b"<main>2</main>".to_vec())].into();
    let staged = stage_release(&root, "app_a", &next, []).await.unwrap();
    let installed = staged.swap().await.unwrap();
    assert_eq!(std::fs::read(layout::sources(&root, "app_a").join("index.html")).unwrap(), b"<main>2</main>");
    installed.put_back().await;
    assert_eq!(
        std::fs::read(layout::sources(&root, "app_a").join("index.html")).unwrap(),
        b"<main></main>",
        "a failed release puts the old app/ back"
    );
    assert!(layout::sources(&root, "app_a").join("public/logo.png").exists());
    let leftovers = std::fs::read_dir(layout::private(&root, "app_a"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().starts_with("app-"))
        .count();
    assert_eq!(leftovers, 0, "no staged or retired sources stay behind");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_source_rules_match_every_case_the_editor_runs() {
    let file: Value = serde_json::from_str(include_str!("../../sources-cases.json")).unwrap();
    let cases = file["cases"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let mut files: Vec<(String, usize)> = case["files"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(path, bytes)| (path.clone(), bytes.as_u64().unwrap() as usize))
            .collect();
        files.extend((0..case["more"].as_u64().unwrap_or(0)).map(|n| (format!("more/{n}.txt"), 1)));
        crate::refusal::assert_case(case, check(files.iter().map(|(path, bytes)| (path.as_str(), *bytes))));
    }
}

#[tokio::test]
async fn saved_sources_and_the_digest_skip_dot_entries_and_node_modules() {
    let root = std::env::temp_dir().join(format!("konae-sources-{}", Uuid::new_v4()));
    let source = json!({"id": "app_a", "name": "A", "slug": "a", "files": {"index.html": "<main></main>"}, "directories": [], "manifest": {"version": 1, "visibility":"private"}, "updatedAt": 5});
    setup_settings(&root, "app_a", &source).await;
    write(&root, "app_a", &source).await.unwrap();
    let app = layout::sources(&root, "app_a");
    std::fs::write(app.join(".DS_Store"), [0u8, 0, 0, 1, 0xff]).unwrap();
    std::fs::create_dir_all(app.join("public/.cache")).unwrap();
    std::fs::write(app.join("public/.cache/x"), "1").unwrap();
    std::fs::create_dir_all(app.join("node_modules/x")).unwrap();
    std::fs::write(app.join("node_modules/x/index.js"), "1").unwrap();
    assert_eq!(read(&root, "app_a").await.unwrap().unwrap(), source);
    assert_eq!(digest_folder(&app).await.unwrap(), digest([("index.html", b"<main></main>".as_slice())]));
    std::fs::create_dir_all(app.join("empty/nested")).unwrap();
    let opened = read(&root, "app_a").await.unwrap().unwrap();
    assert_eq!(opened["directories"], json!(["empty/nested"]));
    let _ = std::fs::remove_dir_all(root);
}
