use anyhow::{Result, ensure};
use axum::body::Body;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncWrite, AsyncWriteExt};

pub(crate) async fn write(
    body: Body,
    output: &mut (impl AsyncWrite + Unpin),
    size_limit: u64,
) -> Result<(u64, String)> {
    let mut stream = body.into_data_stream();
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        size = size.saturating_add(chunk.len() as u64);
        ensure!(size <= size_limit, "Upload size or SHA-256 mismatch.");
        hasher.update(&chunk);
        output.write_all(&chunk).await?;
    }
    Ok((size, hex::encode(hasher.finalize())))
}
