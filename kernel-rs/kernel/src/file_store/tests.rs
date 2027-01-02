use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeS3Request {
    pub method: &'static str,
    pub key: String,
    pub request_bytes: u64,
    pub response_bytes: u64,
}

#[derive(Clone, Default)]
pub struct FakeS3Metrics {
    requests: Arc<std::sync::Mutex<Vec<FakeS3Request>>>,
    head_delay: Arc<std::sync::Mutex<std::time::Duration>>,
    delayed_head_started: Arc<tokio::sync::Notify>,
}

impl FakeS3Metrics {
    pub fn snapshot(&self) -> Vec<FakeS3Request> {
        self.requests.lock().unwrap().clone()
    }

    pub fn delay_durable_head_reads(&self, delay: std::time::Duration) {
        *self.head_delay.lock().unwrap() = delay;
    }

    pub async fn wait_for_delayed_head(&self) {
        self.delayed_head_started.notified().await;
    }
}

fn table<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| pairs.iter().find(|(key, _)| *key == name).map(|(_, value)| value.to_string())
}

/// Legacy settings share one bucket, while dedicated copy settings remain separate.
#[test]
fn the_s3_settings_name_one_bucket() {
    let full = [
        ("KONAE_S3_BUCKET", "konae"),
        ("KONAE_S3_ENDPOINT", "https://s3.example"),
        ("KONAE_S3_ACCESS_KEY", "a"),
        ("KONAE_S3_SECRET_KEY", "s"),
    ];
    let files = S3Settings::files(&table(&full)).unwrap().unwrap();
    assert_eq!((files.bucket.as_str(), files.region.as_str(), files.path_style), ("konae", "us-east-1", true));
    let copies = S3Settings::copies(&table(&full)).unwrap().unwrap();
    assert_eq!(copies, files);
    // An endpoint and keys without a bucket keep files in the data directory and copies off S3.
    let no_bucket = &full[1..];
    assert!(S3Settings::files(&table(no_bucket)).unwrap().is_none());
    assert!(S3Settings::copies(&table(no_bucket)).unwrap().is_none());
    let missing = S3Settings::files(&table(&[("KONAE_S3_BUCKET", "konae")])).unwrap_err().to_string();
    assert_eq!(missing, "KONAE_S3_BUCKET is set, so KONAE_S3_ENDPOINT is required.");
    let keyless = S3Settings::files(&table(&full[..2])).unwrap_err().to_string();
    assert_eq!(keyless, "KONAE_S3_BUCKET is set, so KONAE_S3_ACCESS_KEY is required.");

    let separate = [
        ("KONAE_COPY_S3_BUCKET", "copies"),
        ("KONAE_COPY_S3_ENDPOINT", "https://copy.example"),
        ("KONAE_COPY_S3_ACCESS_KEY", "copy-a"),
        ("KONAE_COPY_S3_SECRET_KEY", "copy-s"),
        ("KONAE_S3_BUCKET", "files"),
        ("KONAE_S3_ENDPOINT", "https://files.example"),
        ("KONAE_S3_ACCESS_KEY", "files-a"),
        ("KONAE_S3_SECRET_KEY", "files-s"),
    ];
    let files = S3Settings::files(&table(&separate)).unwrap().unwrap();
    let copies = S3Settings::copies(&table(&separate)).unwrap().unwrap();
    assert_eq!(
        (files.bucket.as_str(), files.endpoint.as_str(), files.access_key.as_str()),
        ("files", "https://files.example", "files-a")
    );
    assert_eq!(
        (copies.bucket.as_str(), copies.endpoint.as_str(), copies.access_key.as_str()),
        ("copies", "https://copy.example", "copy-a")
    );
    let partial = [("KONAE_COPY_S3_ENDPOINT", "https://copy.example")];
    assert_eq!(
        S3Settings::copies(&table(&partial)).unwrap_err().to_string(),
        "KONAE_COPY_S3_BUCKET is required when any KONAE_COPY_S3_* setting is set."
    );
    let mut partial_style = full.to_vec();
    partial_style.push(("KONAE_COPY_S3_PATH_STYLE", "0"));
    assert_eq!(
        S3Settings::copies(&table(&partial_style)).unwrap_err().to_string(),
        "KONAE_COPY_S3_BUCKET is required when any KONAE_COPY_S3_* setting is set.",
    );
    let missing_credentials = [("KONAE_COPY_S3_BUCKET", "copies"), ("KONAE_COPY_S3_ENDPOINT", "https://copy.example")];
    assert_eq!(
        S3Settings::copies(&table(&missing_credentials)).unwrap_err().to_string(),
        "KONAE_COPY_S3_BUCKET is set, so KONAE_COPY_S3_ACCESS_KEY is required."
    );
}

#[test]
fn limits_default_to_todays_numbers_and_refuse_nonsense() {
    let limits = FileLimits::default();
    limits.check_count(10_000).unwrap();
    assert!(limits.check_count(15_000).is_err());
    FileLimits { max_count: 15_000, ..limits }.check_count(15_000).unwrap();
    assert_eq!(
        FileLimits::parse(None, None).unwrap(),
        FileLimits { max_count: 10_000, quota_bytes: 20 * MIB, max_file_bytes: 2 * MIB }
    );
    assert_eq!(FileLimits::parse(Some(""), Some(" ")).unwrap(), FileLimits::default());
    let raised = FileLimits::parse(Some("1073741824"), Some("26214400")).unwrap();
    assert_eq!((raised.quota(), raised.max_file()), ("1 GiB".into(), "25 MiB".into()));
    assert_eq!(raised.quota_reached(), "This deployment has reached its 1 GiB file quota.");
    assert_eq!(raised.file_size_refused(), "Files must be between 1 byte and 25 MiB.");
    for bad in ["0", "-1", "20MiB", "1.5"] {
        let refused = FileLimits::parse(Some(bad), None).unwrap_err().to_string();
        assert!(refused.contains("KONAE_FILES_QUOTA_BYTES must be a whole number"), "{refused}");
    }
    let largest = MAX_ARCHIVED_FILE_BYTES.to_string();
    FileLimits::parse(Some("8589934592"), Some(&largest)).unwrap();
    let unarchivable = FileLimits::parse(Some("8589934592"), Some("8589934592")).unwrap_err().to_string();
    assert!(unarchivable.contains("largest file an app export"), "{unarchivable}");
    let inverted = FileLimits::parse(Some("1048576"), Some("2097152")).unwrap_err().to_string();
    assert!(inverted.contains("(2 MiB) is larger than KONAE_FILES_QUOTA_BYTES (1 MiB)"), "{inverted}");
    assert_eq!(human_bytes(1500), "1500 bytes");
    assert_eq!(human_bytes(65536), "64 KiB");
}

/// The contract every store keeps. `files.rs` runs the upload, read and
/// delete handlers over each store as well.
pub async fn store_contract(store: &dyn FileStore, scratch: &Path) {
    use axum::body::Body;
    use sha2::Digest;

    let deployment = uuid::Uuid::new_v4().to_string();
    let (a, b) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    std::fs::create_dir_all(scratch).unwrap();
    let source = scratch.join("source");
    std::fs::write(&source, b"0123456789").unwrap();
    assert!(store.get(&deployment, &a, None).await.unwrap().is_none());
    assert!(store.list(&deployment).await.unwrap().is_empty());
    store.put(&deployment, &a, &source).await.unwrap();
    std::fs::write(&source, vec![9u8; 200_000]).unwrap();
    store.put(&deployment, &b, &source).await.unwrap();
    let stage = scratch.join("stream");
    let checksum = hex::encode(sha2::Sha256::digest(b"0123456789"));
    let valid = UploadStream { body: Body::from("0123456789"), size: 10, sha256: &checksum };
    store.put_stream(&deployment, &a, &stage, valid).await.unwrap();
    let wrong = UploadStream { body: Body::from("9876543210"), size: 10, sha256: &checksum };
    let refused = store.put_stream(&deployment, &a, &stage, wrong).await.unwrap_err();
    let UploadStreamError::Receive(reason) = refused else { panic!("{refused:?}") };
    assert_eq!(reason.to_string(), "Upload size or SHA-256 mismatch.");
    if stage.exists() {
        assert!(std::fs::read_dir(stage).unwrap().next().is_none());
    }
    assert_eq!(read_all(store, &deployment, &a).await.unwrap().unwrap(), b"0123456789");
    assert_eq!(read_all(store, &deployment, &b).await.unwrap().unwrap(), vec![9u8; 200_000]);
    if store.keeps_uploads_for_cuts() {
        std::fs::write(&source, b"9876543210").unwrap();
        let replaced = store.put(&deployment, &a, &source).await.unwrap_err();
        assert_eq!(replaced.to_string(), format!("File {a} already holds other contents."));
        assert_eq!(read_all(store, &deployment, &a).await.unwrap().unwrap(), b"0123456789");
    }
    let mut part = store.get(&deployment, &a, Some(2..5)).await.unwrap().unwrap();
    assert_eq!(part.length, 3);
    let mut bytes = Vec::new();
    part.reader.read_to_end(&mut bytes).await.unwrap();
    assert_eq!(bytes, b"234");
    let mut listed = vec![a.clone(), b.clone()];
    listed.sort();
    assert_eq!(store.list(&deployment).await.unwrap(), listed);
    // Another Deployment sees none of them.
    assert!(store.list(&uuid::Uuid::new_v4().to_string()).await.unwrap().is_empty());
    store.delete(&deployment, &a).await.unwrap();
    store.delete(&deployment, &a).await.unwrap();
    let kept = store.keeps_uploads_for_cuts();
    assert_eq!(store.get(&deployment, &a, None).await.unwrap().is_some(), kept);
    assert_eq!(store.list(&deployment).await.unwrap(), if kept { listed } else { vec![b.clone()] });
    store.delete(&deployment, &b).await.unwrap();
}

/// An in-process S3 server for tests: path-style PutObject, GetObject with
/// one range, DeleteObject and ListObjectsV2 with prefix, delimiter and
/// two keys per page, so paging runs. It checks no signature. Set
/// `KONAE_TEST_S3_ENDPOINT` and the pre-provisioned
/// `KONAE_TEST_S3_BUCKET` to run the tests against a real S3-compatible
/// server. The helper uses a unique object prefix for each test run.
pub async fn fake_s3() -> String {
    fake_s3_server(2).await.0
}

pub async fn fake_s3_with_metrics() -> (String, FakeS3Metrics) {
    fake_s3_server(1000).await
}

async fn fake_s3_server(page_size: usize) -> (String, FakeS3Metrics) {
    use axum::{
        Router,
        body::{Body, Bytes},
        extract::{Path as UrlPath, Query, State},
        http::{HeaderMap, StatusCode, header},
        response::{IntoResponse, Response},
        routing::get,
    };
    use std::collections::{BTreeMap, HashMap};
    type Objects = Arc<std::sync::Mutex<BTreeMap<String, (Vec<u8>, u64, bool)>>>;
    type StateData = (Objects, FakeS3Metrics, usize);
    fn xml(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    }
    fn missing() -> Response {
        (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code><Message>missing</Message></Error>").into_response()
    }
    async fn put(
        State((objects, metrics, _)): State<StateData>,
        UrlPath((bucket, key)): UrlPath<(String, String)>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        let full_key = format!("{bucket}/{key}");
        metrics.requests.lock().unwrap().push(FakeS3Request {
            method: "PUT",
            key: full_key.clone(),
            request_bytes: body.len() as u64,
            response_bytes: 0,
        });
        if headers.contains_key(header::IF_NONE_MATCH) && objects.lock().unwrap().contains_key(&full_key) {
            return (StatusCode::PRECONDITION_FAILED, "<Error><Code>PreconditionFailed</Code></Error>").into_response();
        }
        let owned = headers.get("x-amz-meta-konae-owner").is_some_and(|value| value == "files-v1");
        objects.lock().unwrap().insert(full_key, (body.to_vec(), now, owned));
        (StatusCode::OK, [(header::ETAG, "\"fake\"")]).into_response()
    }
    async fn read(
        State((objects, metrics, _)): State<StateData>,
        UrlPath((bucket, key)): UrlPath<(String, String)>,
        headers: HeaderMap,
    ) -> Response {
        let full_key = format!("{bucket}/{key}");
        if key.ends_with("/head") {
            let delay = *metrics.head_delay.lock().unwrap();
            if !delay.is_zero() {
                metrics.delayed_head_started.notify_one();
                tokio::time::sleep(delay).await;
            }
        }
        let Some((bytes, _, _)) = objects.lock().unwrap().get(&full_key).cloned() else {
            metrics.requests.lock().unwrap().push(FakeS3Request {
                method: "GET",
                key: full_key,
                request_bytes: 0,
                response_bytes: 0,
            });
            return missing();
        };
        let range = headers.get(header::RANGE).and_then(|value| value.to_str().ok()).and_then(|value| {
            let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
            Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()?))
        });
        match range {
            Some((start, end)) => {
                let end = end.min(bytes.len() - 1);
                let part = bytes[start..=end].to_vec();
                let content_range = format!("bytes {start}-{end}/{}", bytes.len());
                metrics.requests.lock().unwrap().push(FakeS3Request {
                    method: "GET",
                    key: full_key,
                    request_bytes: 0,
                    response_bytes: part.len() as u64,
                });
                (StatusCode::PARTIAL_CONTENT, [(header::CONTENT_RANGE, content_range)], part).into_response()
            }
            None => {
                metrics.requests.lock().unwrap().push(FakeS3Request {
                    method: "GET",
                    key: full_key,
                    request_bytes: 0,
                    response_bytes: bytes.len() as u64,
                });
                (StatusCode::OK, [(header::ETAG, "\"fake\"")], bytes).into_response()
            }
        }
    }
    async fn head(
        State((objects, metrics, _)): State<StateData>,
        UrlPath((bucket, key)): UrlPath<(String, String)>,
    ) -> Response {
        let full_key = format!("{bucket}/{key}");
        let Some((bytes, _, owned)) = objects.lock().unwrap().get(&full_key).cloned() else {
            metrics.requests.lock().unwrap().push(FakeS3Request {
                method: "HEAD",
                key: full_key,
                request_bytes: 0,
                response_bytes: 0,
            });
            return missing();
        };
        metrics.requests.lock().unwrap().push(FakeS3Request {
            method: "HEAD",
            key: full_key,
            request_bytes: 0,
            response_bytes: 0,
        });
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_LENGTH, bytes.len().to_string().parse().unwrap());
        if owned {
            headers.insert("x-amz-meta-konae-owner", "files-v1".parse().unwrap());
        }
        (StatusCode::OK, headers).into_response()
    }
    async fn remove(
        State((objects, metrics, _)): State<StateData>,
        UrlPath((bucket, key)): UrlPath<(String, String)>,
    ) -> Response {
        let full_key = format!("{bucket}/{key}");
        metrics.requests.lock().unwrap().push(FakeS3Request {
            method: "DELETE",
            key: full_key.clone(),
            request_bytes: 0,
            response_bytes: 0,
        });
        objects.lock().unwrap().remove(&full_key);
        StatusCode::NO_CONTENT.into_response()
    }
    async fn list(
        State((objects, metrics, page_size)): State<StateData>,
        UrlPath(bucket): UrlPath<String>,
        Query(query): Query<HashMap<String, String>>,
    ) -> Response {
        let prefix = query.get("prefix").cloned().unwrap_or_default();
        let delimiter = query.get("delimiter").cloned();
        let after = query.get("continuation-token").cloned().unwrap_or_default();
        let mut entries: Vec<(String, Option<u64>, u64)> = Vec::new();
        for (stored, (bytes, modified, _)) in objects.lock().unwrap().iter() {
            let Some(key) = stored.strip_prefix(&format!("{bucket}/")) else { continue };
            let Some(rest) = key.strip_prefix(&prefix) else { continue };
            match delimiter.as_deref().and_then(|delimiter| rest.find(delimiter)) {
                Some(end) => {
                    let folder = format!("{prefix}{}/", &rest[..end]);
                    if !entries.iter().any(|(name, kind, _)| name == &folder && kind.is_none()) {
                        entries.push((folder, None, 0));
                    }
                }
                None => entries.push((key.to_owned(), Some(*modified), bytes.len() as u64)),
            }
        }
        let page: Vec<_> = entries.into_iter().filter(|(name, _, _)| name.as_str() > after.as_str()).collect();
        let truncated = page.len() > page_size;
        let page = &page[..page.len().min(page_size)];
        let mut body = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult><Name>{bucket}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount><IsTruncated>{truncated}</IsTruncated>",
            xml(&prefix),
            page.len()
        );
        if truncated {
            body.push_str(&format!("<NextContinuationToken>{}</NextContinuationToken>", xml(&page[page.len() - 1].0)));
        }
        for (name, modified, size) in page {
            match modified {
                Some(modified) => {
                    let seconds = modified / 1000;
                    let millis = modified % 1000;
                    let (year, month, day) = crate::copies::civil_from_days((seconds / 86_400) as i64);
                    let time = seconds % 86_400;
                    body.push_str(&format!(
                        "<Contents><Key>{}</Key><LastModified>{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z</LastModified><Size>{size}</Size></Contents>",
                        xml(name), time / 3600, time / 60 % 60, time % 60, size = size));
                }
                None => body.push_str(&format!("<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>", xml(name))),
            }
        }
        body.push_str("</ListBucketResult>");
        metrics.requests.lock().unwrap().push(FakeS3Request {
            method: "LIST",
            key: format!("{bucket}/{prefix}"),
            request_bytes: 0,
            response_bytes: body.len() as u64,
        });
        ([(header::CONTENT_TYPE, "application/xml")], Body::from(body)).into_response()
    }
    let objects: Objects = Arc::default();
    let metrics = FakeS3Metrics::default();
    let app = Router::new()
        .route("/{bucket}", get(list))
        .route("/{bucket}/", get(list))
        .route("/{bucket}/{*key}", get(read).put(put).delete(remove).head(head))
        .layer(axum::extract::DefaultBodyLimit::disable())
        .with_state((objects, metrics.clone(), page_size));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{address}"), metrics)
}

pub async fn test_s3_store() -> S3Store {
    test_s3_store_in(BucketLayout::V1).await
}

async fn test_s3_store_in(layout: BucketLayout) -> S3Store {
    let external = std::env::var("KONAE_TEST_S3_ENDPOINT").ok().filter(|value| !value.is_empty());
    let endpoint = match &external {
        Some(endpoint) => endpoint.clone(),
        None => fake_s3().await,
    };
    let bucket = if external.is_some() {
        std::env::var("KONAE_TEST_S3_BUCKET").expect("KONAE_TEST_S3_BUCKET is required with KONAE_TEST_S3_ENDPOINT")
    } else {
        "konae-test".into()
    };
    S3Store::with_prefix(
        S3Settings {
            endpoint,
            region: "us-east-1".into(),
            bucket,
            access_key: std::env::var("KONAE_TEST_S3_ACCESS_KEY").unwrap_or_else(|_| "konae".into()),
            secret_key: std::env::var("KONAE_TEST_S3_SECRET_KEY").unwrap_or_else(|_| "konae-secret".into()),
            path_style: true,
            layout,
        },
        format!("test-runs/{}/", uuid::Uuid::new_v4().simple()),
    )
}

async fn clean_test_s3(store: &S3Store) {
    for deployment in store.deployments().await.unwrap() {
        for object in store.objects(&deployment).await.unwrap() {
            store.delete(&deployment, &object.id).await.unwrap();
        }
    }
}

#[tokio::test]
async fn the_s3_store_keeps_the_store_contract() {
    for layout in [BucketLayout::V1, BucketLayout::V2] {
        s3_store_contract(layout).await;
    }
}

async fn s3_store_contract(layout: BucketLayout) {
    let root = std::env::temp_dir().join(format!("konae-s3-store-{}", uuid::Uuid::new_v4()));
    let store = test_s3_store_in(layout).await;
    store_contract(&store, &root).await;
    // Five Deployments list across pages of two.
    let source = root.join("one");
    std::fs::write(&source, b"x").unwrap();
    let mut expected = Vec::new();
    for _ in 0..5 {
        let deployment = uuid::Uuid::new_v4().to_string();
        store.put(&deployment, &uuid::Uuid::new_v4().to_string(), &source).await.unwrap();
        expected.push(deployment);
    }
    let listed = store.deployments().await.unwrap();
    assert!(expected.iter().all(|deployment| listed.contains(deployment)), "{listed:?}");
    expected.sort();
    let objects = store.objects(&expected[0]).await.unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].size, 1);
    assert!(objects[0].modified_ms.is_some_and(|at| at > 1_700_000_000_000));
    let _ = std::fs::remove_dir_all(root);
    clean_test_s3(&store).await;
}

fn index(root: &Path, deployment: &str, files: &[(&str, u64)]) {
    let directory = crate::layout::files(root, deployment);
    std::fs::create_dir_all(&directory).unwrap();
    let entries: Vec<_> =
        files.iter().map(|(id, size)| serde_json::json!({"id": id, "size": size, "visibility": "private"})).collect();
    std::fs::write(directory.join("index.json"), serde_json::to_vec(&entries).unwrap()).unwrap();
}

mod receipts {
    use super::*;
    use crate::temporary::TemporaryDirectory;
    use rusqlite::{Connection, params};
    use uuid::Uuid;

    fn scratch() -> Result<TemporaryDirectory> {
        Ok(TemporaryDirectory::create(&std::env::temp_dir(), "konae-ftps-receipts-")?)
    }

    fn journal() -> Result<Connection> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE __konae_ftps_uploads(
                upload_id TEXT PRIMARY KEY, owner_id TEXT NOT NULL, file_id TEXT NOT NULL UNIQUE,
                metadata_json TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('pending','indexed'))
            ) WITHOUT ROWID;",
        )?;
        Ok(db)
    }

    #[test]
    fn pending_receipts_preserve_index_order_and_skip_known_ids_before_parsing() -> Result<()> {
        let root = scratch()?;
        let directory = crate::layout::files(&root.0, "app");
        let known = Uuid::new_v4().to_string();
        index(&root.0, "app", &[(&known, 4), (&known, 8)]);
        let indexed = vec![(known.clone(), 4), (known.clone(), 8)];
        assert_eq!(file_references_from_view(&directory, None)?, indexed);
        let db = Connection::open_in_memory()?;
        assert_eq!(file_references_from_view(&directory, Some(&db))?, indexed);
        // This fixture permits repeated file IDs to check the first receipt wins.
        db.execute_batch("CREATE TABLE __konae_ftps_uploads(file_id TEXT,metadata_json TEXT,state TEXT)")?;
        db.execute("INSERT INTO __konae_ftps_uploads VALUES(?1,'bad','pending')", [&known])?;
        db.execute("INSERT INTO __konae_ftps_uploads VALUES('ignored','bad','indexed')", [])?;
        assert_eq!(file_references_from_view(&directory, Some(&db))?, indexed);
        let mut expected = indexed;
        for i in (0..64).rev() {
            let id = Uuid::from_u128(i).to_string();
            let size = i as u64 + 1;
            db.execute(
                "INSERT INTO __konae_ftps_uploads VALUES(?1,?2,'pending')",
                params![id, serde_json::json!({"size": size}).to_string()],
            )?;
            db.execute("INSERT INTO __konae_ftps_uploads VALUES(?1,'bad','pending')", [&id])?;
            expected.push((id, size));
            if i == 63 || i == 0 {
                assert_eq!(file_references_from_view(&directory, Some(&db))?, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_new_receipts_still_fail_the_inventory() -> Result<()> {
        let root = scratch()?;
        for count in [0, 128] {
            let db = journal()?;
            for i in 0..count {
                let id = Uuid::from_u128(i).to_string();
                db.execute(r#"INSERT INTO __konae_ftps_uploads VALUES(?1,'owner',?1,'{"size":1}','pending')"#, [&id])?;
            }
            db.execute(
                "INSERT INTO __konae_ftps_uploads VALUES('last','owner',?1,'bad','pending')",
                [Uuid::new_v4().to_string()],
            )?;
            let error = file_references_from_view(&root.0, Some(&db)).unwrap_err();
            assert!(error.is::<serde_json::Error>());
            db.execute("UPDATE __konae_ftps_uploads SET metadata_json='{}' WHERE upload_id='last'", [])?;
            let error = file_references_from_view(&root.0, Some(&db)).unwrap_err();
            assert_eq!(error.to_string(), "Pending FTPS receipt has no size.");
        }
        Ok(())
    }

    #[test]
    #[ignore = "manual benchmark, run with --release and --nocapture"]
    fn bench_round2_receipts() -> Result<()> {
        use std::{hint::black_box, time::Instant};

        let root = scratch()?;
        let directory = crate::layout::files(&root.0, "app");
        let file_id = |i: usize| Uuid::from_u128(((i as u128) * 7919) << 96).to_string();
        let indexed: Vec<_> = (0..9_500).map(|i| (file_id(i), 7_u64)).collect();
        let files: Vec<_> = indexed.iter().map(|(id, size)| (id.as_str(), *size)).collect();
        index(&root.0, "app", &files);
        for pending in [0_usize, 1, 8, 16, 32, 1_000] {
            let db = journal()?;
            let mut expected = indexed.clone();
            for i in 0..pending {
                let id = if i % 2 == 0 {
                    let id = file_id(indexed.len() + i);
                    expected.push((id.clone(), 11));
                    id
                } else {
                    indexed[i * 7919 % indexed.len()].0.clone()
                };
                db.execute(
                    r#"INSERT INTO __konae_ftps_uploads VALUES(?1,'owner',?2,'{"size":11}','pending')"#,
                    params![format!("{i:05}"), id],
                )?;
            }
            for _ in 0..3 {
                assert_eq!(file_references_from_view(&directory, Some(&db))?, expected);
            }
            let mut samples = [0_u128; 31];
            for sample in &mut samples {
                let start = Instant::now();
                let actual = black_box(file_references_from_view(&directory, Some(&db))?);
                *sample = start.elapsed().as_nanos();
                assert_eq!(actual, expected);
            }
            samples.sort_unstable();
            let median = samples[samples.len() / 2];
            let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
            eprintln!(
                "receipts files=9500 pending={pending} new={} samples={} median_ns={median} p95_ns={p95}",
                pending.div_ceil(2),
                samples.len()
            );
        }
        Ok(())
    }
}

async fn put_bytes(store: &dyn FileStore, root: &Path, deployment: &str, id: &str, bytes: &[u8]) {
    std::fs::create_dir_all(root).unwrap();
    let temp = root.join(format!("put-{}", uuid::Uuid::new_v4()));
    std::fs::write(&temp, bytes).unwrap();
    store.put(deployment, id, &temp).await.unwrap();
    std::fs::remove_file(temp).unwrap();
}

/// `files-migrate` moves every indexed file to the bucket and back with the
/// same bytes, records the store, and leaves no copy in the old one.
#[test]
fn files_commands_refuse_while_a_kernel_holds_the_data_directory() {
    let root = std::env::temp_dir().join(format!("konae-kernel-lock-{}", uuid::Uuid::new_v4()));
    let kernel = hold_kernel_lock(&root).unwrap();
    for command in ["files-migrate", "files-reconcile"] {
        let refused = hold_while_stopped(&root, command).unwrap_err().to_string();
        assert!(
            refused.starts_with("A Kernel is running on ") && refused.contains(&format!("Stop it before {command}")),
            "{refused}"
        );
    }
    assert!(hold_kernel_lock(&root).unwrap_err().to_string().contains("Another Kernel or a files command"));
    drop(kernel);
    // Once the Kernel stops, the command runs, and a Kernel waits for it.
    let migrating = hold_while_stopped(&root, "files-migrate").unwrap();
    assert!(hold_kernel_lock(&root).is_err());
    drop(migrating);
    assert!(hold_kernel_lock(&root).is_ok());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn an_empty_local_store_can_adopt_s3_but_missing_indexed_bytes_cannot() {
    let root = std::env::temp_dir().join(format!("konae-empty-files-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let settings = S3Settings {
        endpoint: "http://127.0.0.1:1".into(),
        region: "us-east-1".into(),
        bucket: "fixture".into(),
        access_key: "fixture".into(),
        secret_key: "fixture-secret".into(),
        path_style: true,
        layout: Default::default(),
    };
    write_marker(&root, &describe(None)).await.unwrap();
    Files::open(&root, FileLimits::default(), Some(settings.clone())).await.unwrap();
    assert_eq!(read_marker(&root).await.unwrap(), Some(describe(Some(&settings))));
    write_marker(&root, &describe(None)).await.unwrap();
    index(&root, "app", &[("a19dbf22-1024-4010-8111-123456789012", 10)]);
    assert!(Files::open(&root, FileLimits::default(), Some(settings)).await.is_err());
    assert_eq!(read_marker(&root).await.unwrap(), Some(describe(None)));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn s3_marker_checks_the_bucket_and_rejects_non_root_keys() {
    let root = std::env::temp_dir().join(format!("konae-files-marker-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let settings = S3Settings {
        endpoint: "http://127.0.0.1:1".into(),
        region: "us-east-1".into(),
        bucket: "fixture".into(),
        access_key: "fixture".into(),
        secret_key: "fixture-secret".into(),
        path_style: true,
        layout: Default::default(),
    };
    let wanted = describe(Some(&settings));
    let mut marker = wanted.clone();
    marker["prefix"] = "".into();
    write_marker(&root, &marker).await.unwrap();
    Files::open(&root, FileLimits::default(), Some(settings.clone())).await.unwrap();
    assert_eq!(read_marker(&root).await.unwrap(), Some(wanted));

    let wrong_bucket = S3Settings { bucket: "another-bucket".into(), ..settings.clone() };
    assert!(Files::open(&root, FileLimits::default(), Some(wrong_bucket)).await.is_err());
    let other_layout = S3Settings { layout: BucketLayout::V2, ..settings.clone() };
    let error = Files::open(&root, FileLimits::default(), Some(other_layout)).await.err().unwrap().to_string();
    assert!(error.contains("s3://fixture/apps/<app>/files") && error.contains("files-migrate --to local"), "{error}");

    marker["prefix"] = "old/".into();
    write_marker(&root, &marker).await.unwrap();
    let error = Files::open(&root, FileLimits::default(), Some(settings)).await.err().unwrap();
    assert!(error.to_string().contains("unsupported S3 key layout"));
    let persisted = std::fs::read(root.join(MARKER_FILE)).unwrap();
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&persisted).unwrap(), marker);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn files_migrate_moves_every_indexed_file_and_switches_the_record() {
    let root = std::env::temp_dir().join(format!("konae-files-migrate-{}", uuid::Uuid::new_v4()));
    let local = LocalFolder::new(&root);
    let s3 = test_s3_store().await;
    let bucket = describe(Some(&s3.settings));
    let (deployment, a, b) =
        (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    put_bytes(&local, &root, &deployment, &a, b"alpha").await;
    put_bytes(&local, &root, &deployment, &b, &vec![3u8; 150_000]).await;
    index(&root, &deployment, &[(&a, 5), (&b, 150_000)]);

    // A Kernel started with the bucket while the bytes are in the folder refuses.
    let refused = Files::open(&root, FileLimits::default(), Some(s3.settings.clone())).await.err().unwrap().to_string();
    assert!(refused.contains(&format!("run {} files-migrate --to s3 first", crate::program())), "{refused}");

    let moved = migrate(&root, &local, &s3, &bucket).await.unwrap();
    assert_eq!(moved, Migrated { deployments: 1, files: 2, bytes: 150_005 });
    assert_eq!(read_all(&s3, &deployment, &a).await.unwrap().unwrap(), b"alpha");
    assert!(local.list(&deployment).await.unwrap().is_empty());
    assert_eq!(read_marker(&root).await.unwrap().unwrap(), bucket);
    assert_eq!(Files::open(&root, FileLimits::default(), Some(s3.settings.clone())).await.unwrap().store.kind(), "s3");
    let local_refused = Files::open(&root, FileLimits::default(), None).await.err().unwrap().to_string();
    assert!(local_refused.contains("Set the S3 settings it was started with again"), "{local_refused}");

    migrate(&root, &s3, &local, &describe(None)).await.unwrap();
    assert_eq!(read_all(&local, &deployment, &b).await.unwrap().unwrap(), vec![3u8; 150_000]);
    assert!(s3.list(&deployment).await.unwrap().is_empty());
    assert_eq!(Files::open(&root, FileLimits::default(), None).await.unwrap().store.kind(), "local");

    // A file the index names but the source lacks stops the move before the record changes.
    index(&root, &deployment, &[(&a, 5), (&b, 150_000), (&uuid::Uuid::new_v4().to_string(), 1)]);
    let missing = migrate(&root, &local, &s3, &bucket).await.unwrap_err().to_string();
    assert!(missing.contains("is in the index but not in local. Nothing was switched."), "{missing}");
    assert_eq!(read_marker(&root).await.unwrap().unwrap(), describe(None));
    assert_eq!(local.list(&deployment).await.unwrap().len(), 2);
    index(&root, &deployment, &[(&a, 6), (&b, 150_000)]);
    let mismatch = migrate(&root, &local, &s3, &bucket).await.unwrap_err().to_string();
    assert!(mismatch.contains("holds 5 bytes, but its index says 6. Nothing was switched."), "{mismatch}");
    assert_eq!(read_marker(&root).await.unwrap().unwrap(), describe(None));
    assert_eq!(read_all(&local, &deployment, &a).await.unwrap().unwrap(), b"alpha");
    assert!(std::fs::read_dir(root.join("transfers")).unwrap().next().is_none());
    let _ = std::fs::remove_dir_all(root);
    clean_test_s3(&s3).await;
}

#[tokio::test]
async fn files_migrate_and_reconcile_stop_when_a_live_app_has_no_index() {
    let root = std::env::temp_dir().join(format!("konae-files-index-missing-{}", uuid::Uuid::new_v4()));
    let local = LocalFolder::new(&root);
    let s3 = test_s3_store().await;
    let deployment = uuid::Uuid::new_v4().to_string();
    let id = uuid::Uuid::new_v4().to_string();
    put_bytes(&local, &root, &deployment, &id, b"keep").await;
    let error = migrate(&root, &local, &s3, &describe(Some(&s3.settings))).await.unwrap_err().to_string();
    assert!(error.contains("has stored files but no readable Files index. Nothing was switched."), "{error}");
    assert_eq!(local.list(&deployment).await.unwrap(), vec![id.clone()]);
    assert!(read_marker(&root).await.unwrap().is_none());
    let error = reconcile(&root, &local, u64::MAX, false).await.unwrap_err().to_string();
    assert!(error.contains("has no readable Files index. Nothing was deleted."), "{error}");
    assert_eq!(local.list(&deployment).await.unwrap(), vec![id]);
    let _ = std::fs::remove_dir_all(root);
    clean_test_s3(&s3).await;
}

#[tokio::test]
async fn reconcile_reads_every_index_before_deleting_an_orphan() {
    let root = std::env::temp_dir().join(format!("konae-reconcile-preflight-{}", uuid::Uuid::new_v4()));
    let store = LocalFolder::new(&root);
    let orphan = uuid::Uuid::new_v4().to_string();
    let indexed = uuid::Uuid::new_v4().to_string();
    put_bytes(&store, &root, "alpha", &orphan, b"orphan").await;
    index(&root, "alpha", &[]);
    put_bytes(&store, &root, "zulu", &indexed, b"indexed").await;
    assert_eq!(store.deployments().await.unwrap(), ["alpha", "zulu"]);

    let refused = reconcile(&root, &store, u64::MAX, false).await.unwrap_err();
    assert!(refused.to_string().contains("Deployment zulu has no readable Files index"));
    assert_eq!(read_all(&store, "alpha", &orphan).await.unwrap().unwrap(), b"orphan");
    index(&root, "zulu", &[(&indexed, 7)]);
    assert_eq!(reconcile(&root, &store, u64::MAX, false).await.unwrap().removed, 1);
    assert!(read_all(&store, "alpha", &orphan).await.unwrap().is_none());
    assert_eq!(read_all(&store, "zulu", &indexed).await.unwrap().unwrap(), b"indexed");
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn reconcile_keeps_blobs_when_the_receipt_database_is_unavailable() -> Result<()> {
    let root = std::env::temp_dir().join(format!("konae-reconcile-receipts-{}", uuid::Uuid::new_v4()));
    let store = LocalFolder::new(&root);
    let orphan = uuid::Uuid::new_v4().to_string();
    let pending = uuid::Uuid::new_v4().to_string();
    put_bytes(&store, &root, "alpha", &orphan, b"orphan").await;
    index(&root, "alpha", &[]);
    put_bytes(&store, &root, "zulu", &pending, b"pending").await;
    index(&root, "zulu", &[]);

    let receipts = root.join("receipts.sqlite");
    let database = crate::layout::database(&root, "zulu");
    let connection = rusqlite::Connection::open(&receipts)?;
    connection.execute_batch("CREATE TABLE __konae_ftps_uploads (file_id TEXT, metadata_json TEXT, state TEXT)")?;
    connection.execute("INSERT INTO __konae_ftps_uploads VALUES (?1, '{\"size\":7}', 'pending')", [&pending])?;
    drop(connection);
    std::os::unix::fs::symlink(&receipts, &database)?;
    assert_eq!(reconcile(&root, &store, u64::MAX, true).await?.removed, 1);

    let offline = root.join("offline.sqlite");
    std::fs::rename(&receipts, &offline)?;
    let refused = reconcile(&root, &store, u64::MAX, false).await.unwrap_err();
    assert!(refused.to_string().contains("database.sqlite"), "{refused:#}");
    assert_eq!(read_all(&store, "alpha", &orphan).await?.unwrap(), b"orphan");
    assert_eq!(read_all(&store, "zulu", &pending).await?.unwrap(), b"pending");

    std::fs::rename(&offline, &receipts)?;
    assert_eq!(reconcile(&root, &store, u64::MAX, false).await?.removed, 1);
    assert!(read_all(&store, "alpha", &orphan).await?.is_none());
    assert_eq!(read_all(&store, "zulu", &pending).await?.unwrap(), b"pending");
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn cancelling_a_stream_removes_its_staged_file() {
    let root = std::env::temp_dir().join(format!("konae-cancel-blob-{}", uuid::Uuid::new_v4()));
    let directory = crate::layout::files(&root, "app");
    let (started, receiving) = tokio::sync::oneshot::channel();
    let id = uuid::Uuid::new_v4().to_string();
    let task = tokio::spawn({
        let root = root.clone();
        let id = id.clone();
        async move {
            let stream = futures_util::stream::once(async move {
                started.send(()).unwrap();
                std::future::pending::<std::io::Result<axum::body::Bytes>>().await
            });
            let body = axum::body::Body::from_stream(stream);
            LocalFolder::new(&root).receive_upload("app", &id, body, 1, "").await
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), receiving).await.unwrap().unwrap();
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(std::fs::read_dir(directory).unwrap().next().is_none());
    std::fs::remove_dir_all(root).unwrap();
}

/// `files-reconcile` removes what no index names once it is an hour old,
/// and everything of a Deployment whose folder is gone.
#[tokio::test]
async fn files_reconcile_removes_old_objects_no_index_names() {
    let root = std::env::temp_dir().join(format!("konae-files-reconcile-{}", uuid::Uuid::new_v4()));
    let s3 = test_s3_store().await;
    let (live, gone) = (uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string());
    let (kept, orphan, stray, foreign_file) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    put_bytes(&s3, &root, &live, &kept, b"kept").await;
    put_bytes(&s3, &root, &live, &orphan, b"orphan").await;
    put_bytes(&s3, &root, &gone, &stray, b"stray").await;
    s3.client
        .put_object()
        .bucket(&s3.settings.bucket)
        .key(format!("{}{live}/{foreign_file}", s3.key_prefix))
        .body(vec![b'f', b'o', b'r', b'e', b'i', b'g', b'n'].into())
        .send()
        .await
        .unwrap();
    index(&root, &live, &[(&kept, 4)]);
    crate::app_recovery::storage::register_app(&root, &gone).unwrap();
    let deployments = s3.deployments().await.unwrap();
    assert!(deployments.contains(&gone) && deployments.contains(&live), "{deployments:?}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
    assert_eq!(
        reconcile(&root, &s3, now, false).await.unwrap(),
        Reconciled { removed: 0, kept_recent: 2, kept_unowned: 1, ..Default::default() }
    );
    let later = now + ORPHAN_GRACE_MS + 60_000;
    assert_eq!(
        reconcile(&root, &s3, later, true).await.unwrap(),
        Reconciled { removed: 2, kept_recent: 0, kept_unowned: 1, ..Default::default() }
    );
    assert_eq!(s3.list(&live).await.unwrap().len(), 3, "a dry run removes nothing");
    assert_eq!(
        reconcile(&root, &s3, later, false).await.unwrap(),
        Reconciled { removed: 2, kept_recent: 0, kept_unowned: 1, ..Default::default() }
    );
    let remaining = s3.list(&live).await.unwrap();
    assert!(remaining.contains(&kept) && remaining.contains(&foreign_file));
    assert!(s3.list(&gone).await.unwrap().is_empty());
    let _ = std::fs::remove_dir_all(root);
    clean_test_s3(&s3).await;
}

#[tokio::test]
async fn the_local_folder_keeps_the_store_contract() {
    let root = std::env::temp_dir().join(format!("konae-local-store-{}", uuid::Uuid::new_v4()));
    store_contract(&LocalFolder::new(&root), &root.join("scratch")).await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn copying_a_blob_checks_declared_size_while_measuring_it_reads_all_bytes() -> Result<()> {
    let root = crate::temporary::TemporaryDirectory::create(&std::env::temp_dir(), "konae-blob-digest-")?;
    let target = root.0.join("saved");
    let blob = |length| Blob { length, reader: Box::pin(std::io::Cursor::new(b"abc")) };
    let expected = (3, crate::digest(b"abc"));
    assert_eq!(blob_digest(blob(1)).await?, expected);
    assert_eq!(
        save_blob(blob(1), &target).await.unwrap_err().to_string(),
        "The file store sent more bytes than declared."
    );
    assert!(tokio::fs::read(&target).await?.is_empty());
    assert_eq!(save_blob(blob(3), &target).await?, expected);
    assert_eq!(tokio::fs::read(&target).await?, b"abc");
    Ok(())
}

#[tokio::test]
async fn local_upload_stream_checks_bytes_and_leaves_no_partial_file() {
    use sha2::Digest;

    let root = std::env::temp_dir().join(format!("konae-local-upload-{}", uuid::Uuid::new_v4()));
    let store = LocalFolder::new(&root);
    let deployment = "app-test";
    let id = uuid::Uuid::new_v4().to_string();
    let bytes = vec![0x5a; 1024 * 1024];
    let checksum = hex::encode(sha2::Sha256::digest(&bytes));
    store
        .receive_upload(deployment, &id, axum::body::Body::from(bytes.clone()), bytes.len() as u64, &checksum)
        .await
        .unwrap();
    let path = store.path(deployment, &id);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);

    let wrong_id = uuid::Uuid::new_v4().to_string();
    let refused = store
        .receive_upload(deployment, &wrong_id, axum::body::Body::from("wrong"), bytes.len() as u64, &checksum)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("Upload size or SHA-256 mismatch."));
    let wrong_hash_id = uuid::Uuid::new_v4().to_string();
    let wrong_hash = store
        .receive_upload(
            deployment,
            &wrong_hash_id,
            axum::body::Body::from(vec![0x33; bytes.len()]),
            bytes.len() as u64,
            &checksum,
        )
        .await
        .unwrap_err();
    assert!(wrong_hash.to_string().contains("Upload size or SHA-256 mismatch."));
    let directory = path.parent().unwrap();
    assert!(!directory.join(format!("{wrong_id}.blob")).exists());
    assert!(!directory.join(format!("{wrong_hash_id}.blob")).exists());
    assert_eq!(std::fs::read_dir(directory).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(root);
}

struct CutS3 {
    bytes: Vec<u8>,
    etag: std::sync::Mutex<&'static str>,
    ignores: Option<axum::http::HeaderName>,
    cuts: std::sync::Mutex<std::collections::VecDeque<usize>>,
    requests: std::sync::Mutex<Vec<(Option<String>, Option<String>)>>,
}

impl CutS3 {
    async fn serve(bytes: &[u8], cuts: &[usize]) -> (Arc<Self>, S3Store) {
        Self::serve_ignoring(None, bytes, cuts).await
    }

    async fn serve_ignoring(
        ignores: Option<axum::http::HeaderName>,
        bytes: &[u8],
        cuts: &[usize],
    ) -> (Arc<Self>, S3Store) {
        let server = Arc::new(Self {
            bytes: bytes.to_vec(),
            etag: std::sync::Mutex::new("\"first\""),
            ignores,
            cuts: std::sync::Mutex::new(cuts.iter().copied().collect()),
            requests: Default::default(),
        });
        let router =
            axum::Router::new().route("/{bucket}/{*key}", axum::routing::get(Self::read)).with_state(server.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let store = S3Store::with_prefix(
            S3Settings {
                endpoint,
                region: "us-east-1".into(),
                bucket: "konae-test".into(),
                access_key: "konae".into(),
                secret_key: "konae-secret".into(),
                path_style: true,
                layout: BucketLayout::V1,
            },
            String::new(),
        );
        (server, store)
    }

    async fn read(
        axum::extract::State(server): axum::extract::State<Arc<Self>>,
        headers: axum::http::HeaderMap,
    ) -> axum::response::Response {
        use axum::{
            body::{Body, Bytes},
            http::{Response, StatusCode, header},
        };
        use futures_util::StreamExt;
        let requested = |name| {
            headers
                .get(&name)
                .filter(|_| server.ignores.as_ref() != Some(&name))
                .map(|value: &axum::http::HeaderValue| value.to_str().unwrap().to_owned())
        };
        let (range, condition) = (requested(header::RANGE), requested(header::IF_MATCH));
        server.requests.lock().unwrap().push((range.clone(), condition.clone()));
        let etag = *server.etag.lock().unwrap();
        if condition.is_some_and(|expected| expected != etag) {
            return Response::builder().status(StatusCode::PRECONDITION_FAILED).body(Body::empty()).unwrap();
        }
        let part = match &range {
            None => server.bytes.clone(),
            Some(range) => {
                let (start, last) = range.strip_prefix("bytes=").unwrap().split_once('-').unwrap();
                server.bytes[start.parse().unwrap()..=last.parse().unwrap()].to_vec()
            }
        };
        let length = part.len();
        let body = match server.cuts.lock().unwrap().pop_front() {
            None => Body::from(part),
            Some(kept) => {
                let sent = futures_util::stream::iter([Ok(Bytes::copy_from_slice(&part[..kept]))]);
                Body::from_stream(sent.chain(futures_util::stream::once(async {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    Err(std::io::Error::other("cut"))
                })))
            }
        };
        Response::builder()
            .status(if range.is_some() { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK })
            .header(header::ETAG, etag)
            .header(header::CONTENT_LENGTH, length)
            .body(body)
            .unwrap()
    }

    fn ranges(&self) -> Vec<Option<String>> {
        self.requests.lock().unwrap().iter().map(|(range, _)| range.clone()).collect()
    }
}

async fn read_photo(store: &S3Store, range: Option<std::ops::Range<u64>>) -> std::io::Result<Vec<u8>> {
    let mut blob = store.get("app", "photo", range).await.unwrap().unwrap();
    let mut bytes = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut blob.reader, &mut bytes).await?;
    Ok(bytes)
}

#[tokio::test]
async fn a_read_continues_where_s3_cut_it() {
    let photo: Vec<u8> = (0..=255).cycle().take(200_000).collect();
    let (server, store) = CutS3::serve(&photo, &[70_000, 30_000]).await;
    assert_eq!(read_photo(&store, None).await.unwrap(), photo);
    let requests = server.requests.lock().unwrap().clone();
    assert_eq!(
        requests,
        [
            (None, None),
            (Some("bytes=70000-199999".into()), Some("\"first\"".into())),
            (Some("bytes=100000-199999".into()), Some("\"first\"".into())),
        ]
    );
}

#[tokio::test]
async fn a_range_continues_inside_the_range() {
    let photo: Vec<u8> = (0..=255).cycle().take(200_000).collect();
    let (server, store) = CutS3::serve(&photo, &[10_000]).await;
    assert_eq!(read_photo(&store, Some(50_000..90_000)).await.unwrap(), photo[50_000..90_000]);
    assert_eq!(server.ranges(), [Some("bytes=50000-89999".to_owned()), Some("bytes=60000-89999".to_owned())]);
}

async fn read_of_a_replaced_photo(ignores: Option<axum::http::HeaderName>) {
    let (server, store) = CutS3::serve_ignoring(ignores, &[7; 200_000], &[70_000]).await;
    let mut blob = store.get("app", "photo", None).await.unwrap().unwrap();
    *server.etag.lock().unwrap() = "\"second\"";
    let mut bytes = Vec::new();
    let failure = tokio::io::AsyncReadExt::read_to_end(&mut blob.reader, &mut bytes).await.unwrap_err();
    assert_eq!(failure.to_string(), "S3 cut the file and did not send the rest");
    assert_eq!(bytes.len(), 70_000);
    assert_eq!(server.ranges().len(), 2);
}

#[tokio::test]
async fn a_read_never_joins_two_versions_of_an_object() {
    read_of_a_replaced_photo(None).await;
    read_of_a_replaced_photo(Some(axum::http::header::IF_MATCH)).await;
}

#[tokio::test]
async fn a_read_never_repeats_bytes_when_s3_ignores_the_range() {
    let (_, store) = CutS3::serve_ignoring(Some(axum::http::header::RANGE), &[7; 200_000], &[70_000]).await;
    assert!(read_photo(&store, None).await.is_err());
}

#[tokio::test]
async fn a_read_ends_when_s3_stops_sending_bytes() {
    let (server, store) = CutS3::serve(&[7; 200_000], &[70_000, 0, 0, 0, 0]).await;
    assert!(read_photo(&store, None).await.is_err());
    assert_eq!(server.ranges(), [None, Some("bytes=70000-199999".to_owned())]);
}
