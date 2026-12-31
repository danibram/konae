use super::*;
use aws_sdk_s3::{Client, primitives::ByteStream};
use futures_util::FutureExt;

pub(crate) async fn convert_targets(state: &AppState, target: &crate::app_recovery::StorageConfig) -> Result<()> {
    let previous = crate::file_store::S3Settings::copies(&crate::file_store::env_var)?;
    let targets = match CopyConfig::configured(&state.data_root, previous.is_some())? {
        Some(config) => config.targets,
        None => return Ok(()),
    };
    let secret = std::env::var("KONAE_DURABILITY_SECRET").context("The durability secret is missing.")?;
    let old_key = CopyKey::from_env()?;
    let fallback = CopyKey::derive(&secret);
    let new_key = old_key.as_ref().unwrap_or(&fallback);
    let client = crate::file_store::s3_client(&target.s3);
    let bucket = &target.s3.bucket;
    let legacy_destination = Source::S3 { client: client.clone(), bucket: bucket.clone(), prefix: S3_PREFIX.into() };
    let scratch = state.data_root.join("transfers").join(format!(".convert-copies-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&scratch).await?;
    let result = async {
        for source in targets {
            match source {
                Target::Directory(path) => {
                    if path.try_exists()? {
                        transfer_legacy(
                            &Source::Directory(path),
                            &legacy_destination,
                            old_key.as_ref(),
                            new_key,
                            &state.installation,
                            &scratch,
                        )
                        .await?;
                    }
                }
                Target::S3 { prefix } => {
                    let settings = previous.as_ref().context("The original copy bucket settings are missing.")?;
                    let source = Source::S3 {
                        client: crate::file_store::s3_client(settings),
                        bucket: settings.bucket.clone(),
                        prefix,
                    };
                    transfer_legacy(
                        &source,
                        &legacy_destination,
                        old_key.as_ref(),
                        new_key,
                        &state.installation,
                        &scratch,
                    )
                    .await?;
                }
                Target::Points => bail!("Restore points cannot be converted."),
                Target::BlocksDirectory(path) => {
                    if !path.try_exists()? {
                        continue;
                    }
                    let id = blocks::identity(&path).context("Invalid block repository path.")?;
                    let prefix = format!("copies-v3/{id}/");
                    for file in regular_files(&path)? {
                        let relative = file.strip_prefix(&path)?.to_str().context("Invalid copy file name.")?;
                        transfer_file(&client, bucket, &format!("{prefix}{relative}"), &file).await?;
                    }
                }
                Target::BlocksS3 { prefix } => {
                    let settings = previous.as_ref().context("The original block copy bucket settings are missing.")?;
                    let source = crate::file_store::s3_client(settings);
                    for key in list_s3_keys(&source, &settings.bucket, &prefix).await? {
                        let file = scratch.join("object");
                        let mut input = source
                            .get_object()
                            .bucket(&settings.bucket)
                            .key(&key)
                            .send()
                            .boxed()
                            .await?
                            .body
                            .into_async_read();
                        let mut output = tokio::fs::File::create(&file).await?;
                        tokio::io::copy(&mut input, &mut output).await?;
                        drop(output);
                        transfer_file(&client, bucket, &key, &file).await?;
                    }
                }
            }
        }
        Ok(())
    }
    .await;
    let _ = tokio::fs::remove_dir_all(scratch).await;
    result
}

async fn transfer_legacy(
    source: &Source,
    destination: &Source,
    old_key: Option<&CopyKey>,
    new_key: &CopyKey,
    installation: &Installation,
    scratch: &Path,
) -> Result<()> {
    let Source::S3 { client, bucket, prefix } = destination else { unreachable!() };
    let mut complete = destination.complete_copies().await?;
    let mut cache = ManifestCache::new();
    for id in source.complete_copies().await? {
        let reader = CopyReader::open(source, &id, old_key.map(CopyKey::files), installation).await?;
        if !complete.contains(&id) {
            let stage = scratch.join(&id);
            reader.restore(&stage).await?;
            send_to_s3(
                S3CopyTarget { client, bucket, prefix, key: Some(new_key.files()) },
                &stage,
                reader.manifest(),
                &id,
                &mut cache,
                &HashMap::new(),
                installation,
            )
            .await?;
            tokio::fs::remove_dir_all(&stage).await?;
            complete.push(id.clone());
        }
        let stored = CopyReader::open(destination, &id, Some(new_key.files()), installation).await?;
        let files = |manifest: &Manifest| {
            manifest
                .files
                .iter()
                .map(|file| (file.path.clone(), file.size, file.sha256.clone()))
                .collect::<std::collections::BTreeSet<_>>()
        };
        ensure!(files(stored.manifest()) == files(reader.manifest()), "Copy {id} differs from the original.");
        stored.verify().await?;
    }
    if let Some(record) = read_source_record(source, old_key).await? {
        let target = Target::S3 { prefix: prefix.clone() };
        for entry in recovery::parse(&record)? {
            recovery::write(std::slice::from_ref(&target), Some(client), bucket, &entry, Some(new_key)).await?;
        }
        recovery::start_with_key(&target, Some(client), bucket, Some(new_key)).await?;
        let confirmed = read_source_record(destination, Some(new_key))
            .await?
            .context("The migrated revocation record is missing.")?;
        let entries = recovery::parse(&confirmed)?;
        for original in recovery::parse(&record)? {
            ensure!(
                entries.iter().any(|entry| serde_json::to_value(entry).ok() == serde_json::to_value(&original).ok()),
                "A migrated revocation entry did not read back."
            );
        }
    }
    Ok(())
}

fn regular_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            files.extend(regular_files(&entry.path())?);
        } else {
            ensure!(kind.is_file(), "Copy repositories may contain only regular files.");
            files.push(entry.path());
        }
    }
    Ok(files)
}

async fn transfer_file(client: &Client, bucket: &str, key: &str, file: &Path) -> Result<()> {
    let wanted = checksum_file(file)?;
    let stored = match client.get_object().bucket(bucket).key(key).send().boxed().await {
        Ok(object) => object,
        Err(failure) if failure.as_service_error().is_some_and(|error| error.is_no_such_key()) => {
            client
                .put_object()
                .bucket(bucket)
                .key(key)
                .if_none_match("*")
                .body(ByteStream::from_path(file).await?)
                .send()
                .boxed()
                .await?;
            client.get_object().bucket(bucket).key(key).send().boxed().await?
        }
        Err(failure) => return Err(failure.into()),
    };
    let digest = crate::file_store::blob_digest(crate::file_store::Blob {
        length: stored
            .content_length()
            .and_then(|length| length.try_into().ok())
            .context("Copy object has no length.")?,
        reader: Box::pin(stored.body.into_async_read()),
    })
    .await?;
    ensure!(digest == wanted, "Copy object {key} differs from the original.");
    Ok(())
}
