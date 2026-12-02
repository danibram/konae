use super::*;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ftp_without_certificates_keeps_required_destinations_closed() {
    exercise_listener(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixed_listener_enforces_each_apps_control_and_data_policy() {
    exercise_listener(true).await;
}

async fn exercise_listener(tls: bool) {
    let root = std::env::temp_dir().join(format!("konae-ftps-transport-{}", Uuid::new_v4()));
    let (state, _) = crate::tests::login_test_state(&root, "public").await;
    let mut a = state
        .deployments
        .read()
        .await
        .values()
        .next()
        .unwrap()
        .clone();
    a.manifest["ftps"] = json!({"version":1,"destinations":{
        "meter":{"kind":"device","folder":"readings","transport":"plain-allowed"}
    }});
    let mut b = a.clone();
    b.id = Uuid::new_v4().to_string();
    b.project_id = b.id.clone();
    b.hostname = "secure.localhost".into();
    b.manifest["ftps"] = json!({"version":1,"destinations":{"meter":{"kind":"device"}}});
    b.modules.insert("file-intake".into(), json!({"on":true}));
    b.manifest["fileIntake"] =
        json!({"version":1,"sources":[{"id":"legacy","version":1}],"consumers":[]});
    state
        .deployments
        .write()
        .await
        .insert(a.hostname.clone(), a.clone());
    state
        .deployments
        .write()
        .await
        .insert(b.hostname.clone(), b.clone());
    let a_credential =
        credentials::create_device(&root, &a.id, &a.id, "meter", "plain fixture").unwrap();
    let b_credential =
        credentials::create_device(&root, &b.id, &b.id, "meter", "TLS fixture").unwrap();
    let port = free_port();
    let passive_port = free_port();
    let mut settings = json!({"bind":format!("127.0.0.1:{port}"),"passivePorts":[passive_port,passive_port],"allowPlainFtp":true,
        "credentials":[{"username":"legacy","password":"fixture only","appId":b.id,"sourceId":"legacy"}]});
    if tls {
        std::fs::write(root.join("openssl.cnf"), "[req]\ndistinguished_name=dn\nx509_extensions=leaf\nprompt=no\n[dn]\nCN=127.0.0.1\n[leaf]\nsubjectAltName=IP:127.0.0.1\n").unwrap();
        let generated = tokio::process::Command::new("openssl")
            .current_dir(&root)
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-config",
                "openssl.cnf",
                "-keyout",
                "key.pem",
                "-out",
                "cert.pem",
            ])
            .output()
            .await
            .unwrap();
        assert!(
            generated.status.success(),
            "{}",
            String::from_utf8_lossy(&generated.stderr)
        );
        settings["certificate"] = json!("cert.pem");
        settings["privateKey"] = json!("key.pem");
    }
    let settings_path = root.join("ftp.json");
    std::fs::write(&settings_path, settings.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&settings_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        if tls {
            std::fs::set_permissions(root.join("key.pem"), std::fs::Permissions::from_mode(0o600))
                .unwrap();
        }
    }
    let runtime = start(&state).await.unwrap().unwrap();
    let status = configured_status(&root).unwrap();
    assert_eq!(status["tlsAvailable"], tls);
    assert_eq!(status["plainFtpAvailable"], true);
    let endpoint = endpoint_for_credentials(&root).unwrap();
    let a_connection = credential_result(a_credential, &endpoint, &a);
    let b_connection = credential_result(b_credential, &endpoint, &b);
    assert_eq!(a_connection["transport"], "plain-allowed");
    assert_eq!(a_connection["available"], true);
    assert_eq!(b_connection["transport"], "tls-required");
    assert_eq!(b_connection["plainFtpAvailable"], false);
    assert_eq!(b_connection["available"], tls);
    let mut client = tokio::process::Command::new("python3")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/ftps/transport_client.py"
        ))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let input = json!({"port":port,"tls":tls,"certificate":root.join("cert.pem"),"a":a_connection,"b":b_connection});
    client
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .await
        .unwrap();
    let output = tokio::time::timeout(Duration::from_secs(30), client.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    runtime.shutdown();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let db = rusqlite::Connection::open(crate::layout::database(&root, &a.id)).unwrap();
    let paths = db
        .prepare("SELECT path FROM __konae_intake_versions ORDER BY path")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        paths,
        if tls {
            vec!["readings/optional-secure.txt", "readings/plain.txt"]
        } else {
            vec!["readings/plain.txt"]
        }
    );
    if tls {
        let db = rusqlite::Connection::open(crate::layout::database(&root, &b.id)).unwrap();
        let paths = db
            .prepare("SELECT source_id,path FROM __konae_intake_versions ORDER BY path")
            .unwrap()
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            paths,
            [
                ("legacy", "legacy.txt"),
                ("ftps:meter", "secure-after-login.txt"),
                ("ftps:meter", "secure.txt"),
            ]
            .map(|(source, path)| (source.to_owned(), path.to_owned()))
        );
    }
    let _ = std::fs::remove_dir_all(root);
}
