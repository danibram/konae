use crate::boxed_async::boxed_async;
mod layout;
mod object_read;
mod own_connection;

use futures_util::{FutureExt, StreamExt, TryStreamExt, stream};
use layout::{FILE_ID, Layout};
use object_read::{ObjectRead, http_range};
use own_connection::OwnConnectionPerRequest;
use std::{
    collections::HashMap,
    ops::Range,
    path::Path,
    sync::{Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use aws_sdk_s3::{
    Client as S3Client,
    config::{retry::RetryConfig, timeout::TimeoutConfig},
    operation::head_object::builders::HeadObjectFluentBuilder,
};
use axum::http::Uri;
use hyper_util::client::proxy::matcher::Matcher;

use konae_backup::database_log::BucketLayout;

use super::{Blob, BoxFuture, FileStore, StoredObject, Vars, env_var};

const OWNER_METADATA: &str = "konae-owner";
const OWNER_VERSION: &str = "files-v1";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

fn immutable_version(version: Option<&str>) -> Option<&str> {
    version.filter(|id| !id.is_empty() && *id != "null")
}

pub struct S3Store {
    layout: tokio::sync::OnceCell<Layout>,
    discover_layout: bool,
    pub(super) client: S3Client,
    file_reads: S3Client,
    pub settings: S3Settings,
    pub(super) key_prefix: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct S3Settings {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub path_style: bool,
    pub layout: BucketLayout,
}

pub(crate) fn parse_flag(get: Vars<'_>, name: &str, default: bool) -> Result<bool> {
    match get(name).as_deref() {
        None => Ok(default),
        Some("1" | "true") => Ok(true),
        Some("0") | Some("false") => Ok(false),
        Some(_) => bail!("{name} must be 1 or 0."),
    }
}

impl S3Settings {
    pub fn from_env() -> Result<Option<Self>> {
        Self::files(&env_var)
    }

    pub fn files(get: Vars<'_>) -> Result<Option<Self>> {
        let Some(bucket) = get("KONAE_S3_BUCKET") else {
            return Ok(None);
        };
        Self::read_bucket(get, "KONAE_S3", bucket).map(Some)
    }

    pub fn copies(get: Vars<'_>) -> Result<Option<Self>> {
        const PREFIX: &str = "KONAE_COPY_S3";
        if !Self::configured(get, PREFIX) {
            return Self::files(get);
        }
        let bucket = get("KONAE_COPY_S3_BUCKET")
            .context("KONAE_COPY_S3_BUCKET is required when any KONAE_COPY_S3_* setting is set.")?;
        Self::read_bucket(get, PREFIX, bucket).map(Some)
    }

    pub(crate) fn configured(get: Vars<'_>, prefix: &str) -> bool {
        const FIELDS: [&str; 6] = ["BUCKET", "ENDPOINT", "REGION", "ACCESS_KEY", "SECRET_KEY", "PATH_STYLE"];
        FIELDS.iter().any(|field| get(&format!("{prefix}_{field}")).is_some())
    }

    pub(crate) fn durability(get: Vars<'_>, prefix: &str, purpose: &str) -> Result<Self> {
        let required = |name: &str| {
            get(name)
                .filter(|value| !value.trim().is_empty())
                .with_context(|| format!("{name} is required for {purpose}."))
        };
        let bucket = required(&format!("{prefix}_BUCKET"))?;
        Self::read_fields(get, prefix, bucket, required)
    }

    fn read_bucket(get: Vars<'_>, prefix: &str, bucket: String) -> Result<Self> {
        Self::read_fields(get, prefix, bucket, |name| {
            get(name).with_context(|| format!("{prefix}_BUCKET is set, so {name} is required."))
        })
    }

    fn read_fields(
        get: Vars<'_>,
        prefix: &str,
        bucket: String,
        required: impl Fn(&str) -> Result<String>,
    ) -> Result<Self> {
        let name = |field: &str| format!("{prefix}_{field}");
        Ok(Self {
            endpoint: required(&name("ENDPOINT"))?,
            region: get(&name("REGION")).unwrap_or_else(|| "us-east-1".into()),
            bucket,
            access_key: required(&name("ACCESS_KEY"))?,
            secret_key: required(&name("SECRET_KEY"))?,
            path_style: parse_flag(get, &name("PATH_STYLE"), true)?,
            layout: BucketLayout::V1,
        })
    }
}

impl S3Store {
    pub fn new(settings: S3Settings) -> Self {
        Self {
            layout: tokio::sync::OnceCell::new(),
            discover_layout: false,
            client: s3_client(&settings),
            file_reads: shared_client(&settings, Connections::for_file_reads(&settings)),
            settings,
            key_prefix: String::new(),
        }
    }

    fn head_request(&self, deployment: &str, file: &str) -> HeadObjectFluentBuilder {
        self.client.head_object().bucket(&self.settings.bucket).key(self.key(deployment, file))
    }

    fn matches_path_binding(&self, deployment: &str, file: &str, metadata: Option<&HashMap<String, String>>) -> bool {
        self.loaded_layout().path(deployment, file).is_none() || file_id_matches(metadata, file)
    }

    async fn mapped_head(
        &self,
        deployment: &str,
        file: &str,
    ) -> Result<Option<aws_sdk_s3::operation::head_object::HeadObjectOutput>> {
        let result = self.head_request(deployment, file).send().boxed().await;
        match result {
            Ok(object) => {
                ensure!(
                    file_id_matches(object.metadata(), file),
                    "The object at the configured S3 path belongs to a different file."
                );
                Ok(Some(object))
            }
            Err(error) if not_found(&error) => Ok(None),
            Err(error) => Err(anyhow::Error::new(error).context("Checking the configured S3 file path failed.")),
        }
    }

    #[cfg(test)]
    pub(super) fn with_prefix(settings: S3Settings, key_prefix: String) -> Self {
        Self {
            layout: tokio::sync::OnceCell::new(),
            discover_layout: false,
            client: build_s3_client(&settings, Connections::Shared),
            file_reads: build_s3_client(&settings, Connections::for_file_reads(&settings)),
            settings,
            key_prefix,
        }
    }

    fn key(&self, deployment: &str, file: &str) -> String {
        let mut key = self.deployment_prefix(deployment);
        key.push_str(self.loaded_layout().path(deployment, file).unwrap_or(file));
        key
    }

    /// The key that requests read and the key by file ID.
    pub(super) async fn keys_of(&self, deployment: &str, file: &str) -> Result<(String, String)> {
        self.load_layout().await?;
        Ok((self.key(deployment, file), format!("{}{file}", self.deployment_prefix(deployment))))
    }

    fn deployment_prefix(&self, deployment: &str) -> String {
        let suffix = match self.settings.layout {
            BucketLayout::V1 => "",
            BucketLayout::V2 => "files/",
        };
        format!("{}{deployment}/{suffix}", self.deployments_prefix())
    }

    fn deployments_prefix(&self) -> String {
        match self.settings.layout {
            BucketLayout::V1 => self.key_prefix.clone(),
            BucketLayout::V2 => format!("{}apps/", self.key_prefix),
        }
    }

    async fn keep_same_upload(&self, deployment: &str, file: &str, source: &Path) -> Result<()> {
        konae_backup::database_log::spare_from_sweep(self.key(deployment, file)).await;
        let source = source.to_owned();
        let expected = tokio::task::spawn_blocking(move || crate::copies::checksum_file(&source)).await??;
        let (stored, _) = self
            .read_object(deployment, file, None)
            .await?
            .with_context(|| format!("File {file} left the store while it was being stored."))?;
        ensure!(super::blob_digest(stored).await? == expected, "File {file} already holds other contents.");
        Ok(())
    }

    fn version_proof(&self, deployment: &str, file: &str, version: Option<&str>) -> Option<String> {
        use sha2::Digest;
        let version = immutable_version(version)?;
        Some(match self.loaded_layout().path(deployment, file) {
            Some(path) => format!("path:{:x}:{version}", sha2::Sha256::digest(path.as_bytes())),
            None => version.to_owned(),
        })
    }

    async fn read_object(
        &self,
        deployment: &str,
        file: &str,
        range: Option<Range<u64>>,
    ) -> Result<Option<(Blob, Option<String>)>> {
        self.load_layout().await?;
        if let Some(range) = &range {
            ensure!(range.start <= range.end, "The range lies outside the file.");
            if range.start == range.end {
                return Ok(Some((Blob { length: 0, reader: Box::pin(tokio::io::empty()) }, None)));
            }
        }
        let request = self.file_reads.get_object().bucket(&self.settings.bucket).key(self.key(deployment, file));
        let object = match request.clone().set_range(range.as_ref().map(http_range)).send().boxed().await {
            Ok(object) => object,
            Err(error) if not_found(&error) => return Ok(None),
            Err(error) => {
                return Err(anyhow::Error::new(error)
                    .context(format!("Reading file {file} from s3://{} failed", self.settings.bucket)));
            }
        };
        ensure!(
            self.matches_path_binding(deployment, file, object.metadata()),
            "The object at the configured S3 path belongs to a different file."
        );
        let length = object
            .content_length()
            .and_then(|length| u64::try_from(length).ok())
            .context("The store did not say how long the file is.")?;
        if let Some(range) = &range {
            ensure!(length == range.end - range.start, "The store answered a different range than the one asked for.");
        }
        let version = self.version_proof(deployment, file, object.version_id());
        let start = range.map_or(0, |range| range.start);
        let read = ObjectRead {
            file: file.to_owned(),
            request,
            etag: object.e_tag,
            body: object.body,
            unread: start..start + length,
        };
        Ok(Some((Blob { length, reader: Box::pin(read.into_reader()) }, version)))
    }

    async fn keys(&self, prefix: &str) -> Result<(Vec<(String, Option<u64>, u64)>, Vec<String>)> {
        let mut keys = Vec::new();
        let mut folders = Vec::new();
        let mut continuation: Option<String> = None;
        loop {
            let page = self
                .client
                .list_objects_v2()
                .bucket(&self.settings.bucket)
                .prefix(prefix)
                .delimiter("/")
                .set_continuation_token(continuation.take())
                .send()
                .boxed()
                .await
                .with_context(|| format!("Listing s3://{}/{prefix} failed", self.settings.bucket))?;
            for object in page.contents() {
                if let Some(key) = object.key() {
                    let modified = object.last_modified().and_then(|time| u64::try_from(time.to_millis().ok()?).ok());
                    keys.push((
                        key.to_owned(),
                        modified,
                        object.size().and_then(|size| u64::try_from(size).ok()).unwrap_or_default(),
                    ));
                }
            }
            folders.extend(page.common_prefixes().iter().filter_map(|folder| folder.prefix().map(str::to_owned)));
            match page.next_continuation_token() {
                Some(token) if page.is_truncated() == Some(true) => continuation = Some(token.to_owned()),
                _ => break,
            }
        }
        Ok((keys, folders))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Connections {
    Shared,
    OnePerRequest,
    OnePerRequestThroughProxy,
}

impl Connections {
    fn for_file_reads(settings: &S3Settings) -> Self {
        let proxied =
            settings.endpoint.parse::<Uri>().is_ok_and(|endpoint| Matcher::from_env().intercept(&endpoint).is_some());
        if proxied { Self::OnePerRequestThroughProxy } else { Self::OnePerRequest }
    }
}

pub fn s3_client(settings: &S3Settings) -> S3Client {
    shared_client(settings, Connections::Shared)
}

fn shared_client(settings: &S3Settings, connections: Connections) -> S3Client {
    static CLIENTS: OnceLock<Mutex<HashMap<(S3Settings, Connections), S3Client>>> = OnceLock::new();
    CLIENTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry((settings.clone(), connections))
        .or_insert_with(|| build_s3_client(settings, connections))
        .clone()
}

fn build_s3_client(settings: &S3Settings, connections: Connections) -> S3Client {
    let credentials =
        aws_credential_types::Credentials::new(&settings.access_key, &settings.secret_key, None, None, "konae-storage");
    let config = aws_sdk_s3::config::Builder::new()
        .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
        .region(aws_sdk_s3::config::Region::new(settings.region.clone()))
        .credentials_provider(credentials)
        .endpoint_url(&settings.endpoint)
        .force_path_style(settings.path_style)
        .retry_config(RetryConfig::standard().with_max_attempts(3).with_initial_backoff(Duration::from_millis(200)))
        .timeout_config(
            TimeoutConfig::builder().connect_timeout(CONNECT_TIMEOUT).read_timeout(Duration::from_secs(10)).build(),
        )
        .request_checksum_calculation(aws_sdk_s3::config::RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(aws_sdk_s3::config::ResponseChecksumValidation::WhenRequired);
    S3Client::from_conf(match connections {
        Connections::Shared | Connections::OnePerRequestThroughProxy => config.build(),
        Connections::OnePerRequest => config.http_client(OwnConnectionPerRequest::new(CONNECT_TIMEOUT)).build(),
    })
}

fn file_id_matches(metadata: Option<&HashMap<String, String>>, expected: &str) -> bool {
    metadata.and_then(|metadata| metadata.get(FILE_ID)).is_some_and(|id| id == expected)
}

fn not_found<E>(error: &aws_sdk_s3::error::SdkError<E>) -> bool {
    konae_backup::s3_status(error) == Some(404)
}

impl FileStore for S3Store {
    fn kind(&self) -> &'static str {
        "s3"
    }

    fn keeps_uploads_for_cuts(&self) -> bool {
        self.settings.layout == BucketLayout::V2
    }

    fn get_for_copy<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Blob, Option<String>)>>> {
        Box::pin(self.read_object(deployment, file, None))
    }

    boxed_async! {
            async fn put<'a>(
                &'a self,
                deployment: &'a str,
                file: &'a str,
                source: &'a Path,
            ) -> Result<()> {
                self.load_layout().await?;
                let length = tokio::fs::metadata(source).await?.len();
                let body = aws_sdk_s3::primitives::ByteStream::from_path(source).await?;
                let mut request = self
                    .client
                    .put_object()
                    .bucket(&self.settings.bucket)
    .key(self.key(deployment, file)).metadata(OWNER_METADATA, OWNER_VERSION).content_length(length as i64).body(body);
                if self.loaded_layout().path(deployment, file).is_some() {
                    request = request.metadata(FILE_ID, file);
                    let head = self.mapped_head(deployment, file).await?;
                    let etag = head.as_ref().map(|head| head.e_tag().context("Mapped S3 object lacks an ETag.")).transpose()?;
                    request = konae_backup::put_if_current(request, etag);
                } else if self.keeps_uploads_for_cuts() {
                    request = request.if_none_match("*");
                }
                match request.send().boxed().await {
                    Ok(_) => Ok(()),
                    Err(error) if self.keeps_uploads_for_cuts() && konae_backup::s3_status(&error) == Some(412) => {
                        self.keep_same_upload(deployment, file, source).await
                    }
                    Err(error) => Err(anyhow::Error::new(error)
                        .context(format!("Storing file {file} in s3://{} failed", self.settings.bucket))),
                }
            }

            async fn get<'a>(
                &'a self,
                deployment: &'a str,
                file: &'a str,
                range: Option<Range<u64>>,
            ) -> Result<Option<Blob>> {
                Ok(self
                    .read_object(deployment, file, range)
                    .await?
                    .map(|(blob, _)| blob))
            }

            async fn confirms_version<'a>(
                &'a self,
                deployment: &'a str,
                file: &'a str,
                version: &'a str,
                size: u64,
            ) -> bool {
                if self.load_layout().await.is_err() {
                    return false;
                }
                self.head_request(deployment, file)
                    .send().boxed()
                    .await
                    .is_ok_and(|object| {
                        self.matches_path_binding(deployment, file, object.metadata())
                            && self
                                .version_proof(deployment, file, object.version_id())
                                .as_deref()
                                == Some(version)
                            && object.content_length().and_then(|n| u64::try_from(n).ok()) == Some(size)
                    })
            }

            async fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> Result<()> {
                if self.keeps_uploads_for_cuts() {
                    return Ok(());
                }
                self.load_layout().await?;
                let mut request = self
    .client.delete_object().bucket(&self.settings.bucket).key(self.key(deployment, file));
                if self.loaded_layout().path(deployment, file).is_some() {
                    let head = self.mapped_head(deployment, file).await?;
                    self.client
                        .delete_object()
                        .bucket(&self.settings.bucket)
                        .key(format!("{}{file}", self.deployment_prefix(deployment)))
    .send().boxed().await.context("Removing the original S3 file key failed.")?;
                    let Some(head) = head else {
                        return Ok(());
                    };
                    request = request.if_match(head.e_tag().context("Mapped S3 object lacks an ETag.")?);
                }
                match request.send().boxed().await {
                    Ok(_) => Ok(()),
                    Err(error) if not_found(&error) => Ok(()),
                    Err(error) => Err(anyhow::Error::new(error).context(format!(
                        "Removing file {file} from s3://{} failed",
                        self.settings.bucket
                    ))),
                }
            }

            async fn objects<'a>(&'a self, deployment: &'a str) -> Result<Vec<StoredObject>> {
                self.load_layout().await?;
                let folder = self.deployment_prefix(deployment);
                let (keys, _) = self.keys(&folder).await?;
                let mut objects: Vec<StoredObject> = keys
    .into_iter().filter_map(|(key, modified_ms, size)| { let id = key.strip_prefix(&folder)?;
                        (crate::files::valid_file_id(id)
                            && self.loaded_layout().path(deployment, id).is_none())
                        .then(|| StoredObject {
                            id: id.to_owned(),
                            size,
                            modified_ms,
                        }) }).collect();
                if let Some(paths) = self.loaded_layout().app(deployment) {
                    let ids: Vec<_> = paths.keys().cloned().collect();
                    let mapped = stream::iter(ids)
                        .map(|file| async move {
                            let head = self.mapped_head(deployment, &file).await?;
                            Ok::<_, anyhow::Error>(head.map(|object| {
                                StoredObject {
                                    id: file.clone(),
                                    size: object
                                        .content_length()
                                        .and_then(|n| u64::try_from(n).ok())
                                        .unwrap_or_default(),
                                    modified_ms: object
                                        .last_modified()
                                        .and_then(|time| u64::try_from(time.to_millis().ok()?).ok()),
                                }
                            })) }).buffer_unordered(8).try_collect::<Vec<_>>().await?;
                    objects.extend(mapped.into_iter().flatten());
                }
                objects.sort_by(|a, b| a.id.cmp(&b.id));
                Ok(objects)
            }

            async fn deployments<'a>(&'a self) -> Result<Vec<String>> {
                let prefix = self.deployments_prefix();
                let (_, folders) = self.keys(&prefix).await?;
                let mut ids = Vec::new();
                for id in folders
                    .iter()
                    .filter_map(|folder| folder.strip_prefix(&prefix)?.strip_suffix('/'))
                {
                    if crate::runtime::valid_app_id(id) {
                        ids.push(id.to_owned());
                    }
                }
                ids.sort();
                Ok(ids)
            }

            async fn owns_object<'a>(
                &'a self,
                deployment: &'a str,
                file: &'a str,
            ) -> Result<bool> {
                self.load_layout().await?;
                let head = match self.head_request(deployment, file)
                    .send().boxed()
                    .await
                {
                    Ok(head) => head,
                    Err(error) if not_found(&error) => return Ok(false),
                    Err(error) => {
                        return Err(anyhow::Error::new(error).context("Checking file ownership in S3 failed."));
                    }
                };
                if !self.matches_path_binding(deployment, file, head.metadata()) {
                    return Ok(false);
                }
                Ok(head
                    .metadata()
                    .and_then(|metadata| metadata.get(OWNER_METADATA))
                    .is_some_and(|value| value == OWNER_VERSION))
            }
        }
}

#[cfg(test)]
mod tests {
    use super::{S3Settings, s3_client};
    use std::time::Duration;

    #[test]
    fn s3_client_sets_standard_retries_and_socket_timeouts() {
        let client = s3_client(&S3Settings {
            endpoint: "http://127.0.0.1:9000".into(),
            region: "us-east-1".into(),
            bucket: "konae".into(),
            access_key: "key".into(),
            secret_key: "secret".into(),
            path_style: true,
            layout: Default::default(),
        });
        let retry = client.config().retry_config().expect("retry config must be set");
        assert_eq!(retry.max_attempts(), 3);
        let timeout = client.config().timeout_config().expect("timeout config must be set");
        assert_eq!(timeout.connect_timeout(), Some(Duration::from_secs(5)));
        assert_eq!(timeout.read_timeout(), Some(Duration::from_secs(10)));
    }
}
