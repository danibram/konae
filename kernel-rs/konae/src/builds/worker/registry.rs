use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UnixListener, UnixStream, lookup_host},
    task::JoinSet,
    time::timeout,
};

const REGISTRY: &str = "registry.npmjs.org";
const CONNECTIONS: usize = 4096;
const MAX_ACTIVE: usize = 32;
const DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
const UPLOAD_BYTES: u64 = 16 * 1024 * 1024;

fn public(ip: Ipv4Addr) -> bool {
    const RESERVED: [([u8; 4], u32); 17] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([168, 63, 129, 16], 32),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 88, 99, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 4),
        ([240, 0, 0, 0], 4),
        ([192, 31, 196, 0], 24),
    ];
    RESERVED.iter().all(|(network, bits)| {
        let shift = 32 - bits;
        u32::from(ip) >> shift != u32::from(Ipv4Addr::from(*network)) >> shift
    })
}

#[derive(Debug)]
pub(super) struct LookupUnavailable(anyhow::Error);

impl std::fmt::Display for LookupUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Could not resolve the npm registry. {}", self.0)
    }
}

impl std::error::Error for LookupUnavailable {}

pub(super) async fn resolve() -> Result<SocketAddrV4> {
    resolve_with(lookup_host((REGISTRY, 443))).await
}

async fn resolve_with<I: IntoIterator<Item = SocketAddr>>(
    lookup: impl Future<Output = std::io::Result<I>>,
) -> Result<SocketAddrV4> {
    let addresses = timeout(Duration::from_secs(3), lookup)
        .await
        .context("DNS lookup timed out")
        .and_then(|result| result.context("DNS lookup failed"))
        .map_err(LookupUnavailable)?;
    let mut address = None;
    for item in addresses {
        if let SocketAddr::V4(item) = item {
            ensure!(
                public(*item.ip()),
                "The npm registry resolved to a non-public IPv4 address."
            );
            address.get_or_insert(item);
        }
    }
    address.context("The npm registry has no public IPv4 address.")
}

pub(super) fn listen(work: &Path) -> Result<UnixListener> {
    Ok(UnixListener::bind(work.join("npm.sock")).context("Bind the build registry socket")?)
}

async fn transfer(
    mut source: impl AsyncRead + Unpin,
    mut destination: impl AsyncWrite + Unpin,
    remaining: &AtomicU64,
    over_limit: &tokio_util::sync::CancellationToken,
) -> std::io::Result<()> {
    let mut chunk = [0; 16 * 1024];
    loop {
        let n = source.read(&mut chunk).await?;
        if n == 0 {
            return destination.shutdown().await;
        }
        if remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(n as u64)
            })
            .is_err()
        {
            over_limit.cancel();
            return Ok(());
        }
        destination.write_all(&chunk[..n]).await?;
    }
}

struct Budget {
    upload: AtomicU64,
    download: AtomicU64,
    over_limit: tokio_util::sync::CancellationToken,
}

async fn connection(
    mut guest: UnixStream,
    address: SocketAddrV4,
    budget: Arc<Budget>,
) -> Result<()> {
    let mut upstream = timeout(Duration::from_secs(10), TcpStream::connect(address)).await??;
    let (guest_read, guest_write) = guest.split();
    let (remote_read, remote_write) = upstream.split();
    tokio::try_join!(
        transfer(guest_read, remote_write, &budget.upload, &budget.over_limit),
        transfer(
            remote_read,
            guest_write,
            &budget.download,
            &budget.over_limit
        ),
    )?;
    Ok(())
}

pub(super) async fn serve(listener: UnixListener, address: SocketAddrV4) -> Result<()> {
    let budget = Arc::new(Budget {
        upload: AtomicU64::new(UPLOAD_BYTES),
        download: AtomicU64::new(DOWNLOAD_BYTES),
        over_limit: tokio_util::sync::CancellationToken::new(),
    });
    let mut count = 0;
    let mut active = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = budget.over_limit.cancelled() => anyhow::bail!("The npm registry byte quota was exceeded."),
            Some(completed) = active.join_next(), if !active.is_empty() => {
                // A failed connection closes its socket and npm reports the network error.
                let _ = completed?;
            }
            accepted = listener.accept(), if active.len() < MAX_ACTIVE => {
                let (guest, _) = accepted?;
                count += 1;
                ensure!(count <= CONNECTIONS, "The npm registry connection quota was exceeded.");
                active.spawn(connection(guest, address, budget.clone()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_requires_public_ipv4() {
        for address in [
            "0.0.0.0",
            "127.0.0.1",
            "10.0.1.1",
            "100.64.0.0",
            "169.254.169.254",
            "172.20.0.1",
            "192.168.10.2",
            "198.18.0.1",
            "224.1.0.1",
            "168.63.129.16",
        ] {
            assert!(!public(address.parse().unwrap()), "{address}");
        }
        assert!(public("104.16.0.30".parse().unwrap()));
    }

    #[tokio::test]
    async fn lookup_failure_is_distinct_from_an_unsafe_or_unusable_answer() {
        let error = resolve_with(async {
            Err::<[SocketAddr; 0], _>(std::io::Error::other("temporary DNS failure"))
        })
        .await
        .unwrap_err();
        assert!(error.is::<LookupUnavailable>());
        for answer in [
            vec!["104.16.0.30:443", "127.0.0.1:443"],
            vec!["[2001:4860::1]:443"],
            vec![],
        ] {
            let addresses: Vec<SocketAddr> =
                answer.iter().map(|addr| addr.parse().unwrap()).collect();
            let error = resolve_with(async { Ok(addresses) }).await.unwrap_err();
            assert!(!error.is::<LookupUnavailable>());
        }
        let address: SocketAddr = "104.16.0.30:443".parse().unwrap();
        assert_eq!(
            SocketAddr::V4(resolve_with(async { Ok([address]) }).await.unwrap()),
            address
        );
    }

    #[tokio::test]
    async fn lookup_deadline_is_an_availability_failure() {
        let error = resolve_with(std::future::pending::<std::io::Result<[SocketAddr; 0]>>())
            .await
            .unwrap_err();
        assert!(error.is::<LookupUnavailable>());
        assert!(error.to_string().contains("timed out"));
    }

    #[tokio::test]
    async fn relay_never_forwards_a_chunk_past_its_budget() {
        let (mut client, mut relay) = UnixStream::pair().unwrap();
        let limit = tokio_util::sync::CancellationToken::new();
        client.write_all(b"hello").await.unwrap();
        transfer(
            &mut relay,
            &mut tokio::io::sink(),
            &AtomicU64::new(4),
            &limit,
        )
        .await
        .unwrap();
        assert!(limit.is_cancelled());
    }
}
