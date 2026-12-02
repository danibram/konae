use std::{ops::Range, path::Path};

use anyhow::{Context, Result, bail, ensure};
use aws_sdk_s3::Client as S3Client;

use super::{Blob, BoxFuture, FileStore, StoredObject, Vars, env_var};

const OWNER_METADATA: &str = "konae-owner";
const OWNER_VERSION: &str = "files-v1";

fn immutable_version(version: Option<&str>) -> Option<&str> {
    version.filter(|id| !id.is_empty() && *id != "null")
}

/// An S3-compatible bucket. Each file is the object
/// `<deployment id>/<file id>`. A copy can use `HeadObject` to
/// confirm the current version before reusing verified bytes. A store that
/// cannot confirm the version gets a full read.
pub struct S3Store {
    pub(super) client: S3Client,
    pub settings: S3Settings,
    pub(super) key_prefix: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3Settings {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    pub secret_key: String,
    pub path_style: bool,
}

/// Looks up one setting by name, from the environment or a test's table.
fn path_style(get: Vars<'_>, name: &str) -> Result<bool> {
    match get(name).as_deref() {
        None | Some("1") | Some("true") => Ok(true),
        Some("0") | Some("false") => Ok(false),
        Some(_) => bail!("{name} must be 1 or 0."),
    }
}

impl S3Settings {
    /// File bytes use `<app id>/<file id>` in `KONAE_S3_BUCKET`. `None` keeps
    /// them in the data directory.
    pub fn from_env() -> Result<Option<Self>> {
        Self::files(&env_var)
    }

    pub fn files(get: Vars<'_>) -> Result<Option<Self>> {
        let Some(bucket) = get("KONAE_S3_BUCKET") else {
            return Ok(None);
        };
        let required = |name: &str| {
            get(name).with_context(|| format!("KONAE_S3_BUCKET is set, so {name} is required."))
        };
        Ok(Some(Self {
            endpoint: required("KONAE_S3_ENDPOINT")?,
            region: get("KONAE_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
            bucket,
            access_key: required("KONAE_S3_ACCESS_KEY")?,
            secret_key: required("KONAE_S3_SECRET_KEY")?,
            path_style: path_style(get, "KONAE_S3_PATH_STYLE")?,
        }))
    }

    /// Copies and their revocation record use dedicated settings when any
    /// `KONAE_COPY_S3_*` value is set. Otherwise they retain the legacy
    /// `KONAE_S3_*` settings. `None` when neither configuration exists.
    pub fn copies(get: Vars<'_>) -> Result<Option<Self>> {
        const COPY_NAMES: [&str; 6] = [
            "KONAE_COPY_S3_BUCKET",
            "KONAE_COPY_S3_ENDPOINT",
            "KONAE_COPY_S3_REGION",
            "KONAE_COPY_S3_ACCESS_KEY",
            "KONAE_COPY_S3_SECRET_KEY",
            "KONAE_COPY_S3_PATH_STYLE",
        ];
        if !COPY_NAMES.iter().any(|name| get(name).is_some()) {
            return Self::files(get);
        }
        let bucket = get("KONAE_COPY_S3_BUCKET")
            .context("KONAE_COPY_S3_BUCKET is required when any KONAE_COPY_S3_* setting is set.")?;
        let required = |name: &str| {
            get(name)
                .with_context(|| format!("KONAE_COPY_S3_BUCKET is set, so {name} is required."))
        };
        Ok(Some(Self {
            endpoint: required("KONAE_COPY_S3_ENDPOINT")?,
            region: get("KONAE_COPY_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
            bucket,
            access_key: required("KONAE_COPY_S3_ACCESS_KEY")?,
            secret_key: required("KONAE_COPY_S3_SECRET_KEY")?,
            path_style: path_style(get, "KONAE_COPY_S3_PATH_STYLE")?,
        }))
    }
}

impl S3Store {
    pub fn new(settings: S3Settings) -> Self {
        Self {
            client: s3_client(&settings),
            settings,
            key_prefix: String::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_prefix(settings: S3Settings, key_prefix: String) -> Self {
        Self {
            client: s3_client(&settings),
            settings,
            key_prefix,
        }
    }

    fn key(&self, deployment: &str, file: &str) -> String {
        format!("{}{deployment}/{file}", self.key_prefix)
    }

    async fn read_object(
        &self,
        deployment: &str,
        file: &str,
        range: Option<Range<u64>>,
    ) -> Result<Option<(Blob, Option<String>)>> {
        if let Some(range) = &range {
            ensure!(range.start <= range.end, "The range lies outside the file.");
            if range.start == range.end {
                return Ok(Some((
                    Blob {
                        length: 0,
                        reader: Box::pin(tokio::io::empty()),
                    },
                    None,
                )));
            }
        }
        let mut request = self
            .client
            .get_object()
            .bucket(&self.settings.bucket)
            .key(self.key(deployment, file));
        if let Some(range) = &range {
            request = request.range(format!("bytes={}-{}", range.start, range.end - 1));
        }
        let object = match request.send().await {
            Ok(object) => object,
            Err(error) if not_found(&error) => return Ok(None),
            Err(error) => {
                return Err(anyhow::Error::new(error).context(format!(
                    "Reading file {file} from s3://{} failed",
                    self.settings.bucket
                )));
            }
        };
        let length = object
            .content_length()
            .and_then(|length| u64::try_from(length).ok())
            .context("The store did not say how long the file is.")?;
        if let Some(range) = &range {
            ensure!(
                length == range.end - range.start,
                "The store answered a different range than the one asked for."
            );
        }
        let version = immutable_version(object.version_id()).map(str::to_owned);
        Ok(Some((
            Blob {
                length,
                reader: Box::pin(object.body.into_async_read()),
            },
            version,
        )))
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
                .await
                .with_context(|| {
                    format!("Listing s3://{}/{prefix} failed", self.settings.bucket)
                })?;
            for object in page.contents() {
                if let Some(key) = object.key() {
                    let modified = object
                        .last_modified()
                        .and_then(|time| u64::try_from(time.to_millis().ok()?).ok());
                    keys.push((
                        key.to_owned(),
                        modified,
                        object
                            .size()
                            .and_then(|size| u64::try_from(size).ok())
                            .unwrap_or_default(),
                    ));
                }
            }
            folders.extend(
                page.common_prefixes()
                    .iter()
                    .filter_map(|folder| folder.prefix().map(str::to_owned)),
            );
            match page.next_continuation_token() {
                Some(token) if page.is_truncated() == Some(true) => {
                    continuation = Some(token.to_owned())
                }
                _ => break,
            }
        }
        Ok((keys, folders))
    }
}

/// The one client builder for files, copies and the revocation record.
pub fn s3_client(settings: &S3Settings) -> S3Client {
    let credentials = aws_credential_types::Credentials::new(
        &settings.access_key,
        &settings.secret_key,
        None,
        None,
        "konae-storage",
    );
    let config = aws_sdk_s3::config::Builder::new()
        .behavior_version(aws_sdk_s3::config::BehaviorVersion::latest())
        .region(aws_sdk_s3::config::Region::new(settings.region.clone()))
        .credentials_provider(credentials)
        .endpoint_url(&settings.endpoint)
        .force_path_style(settings.path_style)
        .request_checksum_calculation(aws_sdk_s3::config::RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(aws_sdk_s3::config::ResponseChecksumValidation::WhenRequired)
        .build();
    S3Client::from_conf(config)
}

fn not_found<E>(error: &aws_sdk_s3::error::SdkError<E>) -> bool {
    error
        .raw_response()
        .is_some_and(|response| response.status().as_u16() == 404)
}

impl FileStore for S3Store {
    fn kind(&self) -> &'static str {
        "s3"
    }

    fn put<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
        source: &'a Path,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let length = tokio::fs::metadata(source).await?.len();
            let body = aws_sdk_s3::primitives::ByteStream::from_path(source).await?;
            self.client
                .put_object()
                .bucket(&self.settings.bucket)
                .key(self.key(deployment, file))
                .metadata(OWNER_METADATA, OWNER_VERSION)
                .content_length(length as i64)
                .body(body)
                .send()
                .await
                .with_context(|| {
                    format!(
                        "Storing file {file} in s3://{} failed",
                        self.settings.bucket
                    )
                })?;
            Ok(())
        })
    }

    fn get<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
        range: Option<Range<u64>>,
    ) -> BoxFuture<'a, Result<Option<Blob>>> {
        Box::pin(async move {
            Ok(self
                .read_object(deployment, file, range)
                .await?
                .map(|(blob, _)| blob))
        })
    }

    fn get_for_copy<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Blob, Option<String>)>>> {
        Box::pin(self.read_object(deployment, file, None))
    }

    fn confirms_version<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
        version: &'a str,
        size: u64,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            self.client
                .head_object()
                .bucket(&self.settings.bucket)
                .key(self.key(deployment, file))
                .send()
                .await
                .is_ok_and(|object| {
                    immutable_version(object.version_id()) == Some(version)
                        && object.content_length().and_then(|n| u64::try_from(n).ok()) == Some(size)
                })
        })
    }

    fn delete<'a>(&'a self, deployment: &'a str, file: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match self
                .client
                .delete_object()
                .bucket(&self.settings.bucket)
                .key(self.key(deployment, file))
                .send()
                .await
            {
                Ok(_) => Ok(()),
                Err(error) if not_found(&error) => Ok(()),
                Err(error) => Err(anyhow::Error::new(error).context(format!(
                    "Removing file {file} from s3://{} failed",
                    self.settings.bucket
                ))),
            }
        })
    }

    fn objects<'a>(&'a self, deployment: &'a str) -> BoxFuture<'a, Result<Vec<StoredObject>>> {
        Box::pin(async move {
            let folder = format!("{}{deployment}/", self.key_prefix);
            let (keys, _) = self.keys(&folder).await?;
            let mut objects: Vec<StoredObject> = keys
                .into_iter()
                .filter_map(|(key, modified_ms, size)| {
                    let id = key.strip_prefix(&folder)?;
                    crate::files::valid_file_id(id).then(|| StoredObject {
                        id: id.to_owned(),
                        size,
                        modified_ms,
                    })
                })
                .collect();
            objects.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(objects)
        })
    }

    fn deployments(&self) -> BoxFuture<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let (_, folders) = self.keys(&self.key_prefix).await?;
            let mut ids = Vec::new();
            for id in folders
                .iter()
                .filter_map(|folder| folder.strip_prefix(&self.key_prefix)?.strip_suffix('/'))
            {
                if crate::runtime::valid_app_id(id) {
                    ids.push(id.to_owned());
                }
            }
            ids.sort();
            Ok(ids)
        })
    }

    fn owns_object<'a>(
        &'a self,
        deployment: &'a str,
        file: &'a str,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async move {
            let head = match self
                .client
                .head_object()
                .bucket(&self.settings.bucket)
                .key(self.key(deployment, file))
                .send()
                .await
            {
                Ok(head) => head,
                Err(error) if not_found(&error) => return Ok(false),
                Err(error) => {
                    return Err(
                        anyhow::Error::new(error).context("Checking file ownership in S3 failed.")
                    );
                }
            };
            Ok(head
                .metadata()
                .and_then(|metadata| metadata.get(OWNER_METADATA))
                .is_some_and(|value| value == OWNER_VERSION))
        })
    }
}
