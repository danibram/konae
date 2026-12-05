use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    task::{Context as TaskContext, Poll},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncReadExt, ReadBuf},
    process::Command,
    time::{Instant, timeout_at},
};

use crate::{Adapter, Operation, ProcessingFuture, child::Child, scratch::Scratch};

pub const MAX_RENDER_INPUT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PDF_BYTES: u64 = 10 * 1024 * 1024;
const MAX_RENDER_LOG_BYTES: usize = 64 * 1024;
const MAX_VERSION_BYTES: usize = 1024;
pub const RENDER_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_TYPST_VERSION: &str = "0.14.2";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenderInput {
    pub snapshot: Value,
    pub template: String,
    pub resources: std::collections::BTreeMap<String, String>,
    pub typst_version: String,
}

pub struct Render;

impl Operation for Render {
    const ID: &'static str = "documents.render/1";
    type Input = RenderInput;
    type Output = RenderedPdf;
    type Error = RenderError;
}

#[derive(Debug)]
pub enum RenderError {
    Deadline,
    Failed(anyhow::Error),
}

impl From<RenderError> for anyhow::Error {
    fn from(error: RenderError) -> Self {
        match error {
            RenderError::Deadline => {
                anyhow::anyhow!("Document rendering exceeded its 30 second deadline.")
            }
            RenderError::Failed(error) => error,
        }
    }
}

pub struct LocalTypst {
    root: PathBuf,
}

impl LocalTypst {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    async fn render(&self, input: RenderInput) -> Result<RenderedPdf> {
        let scratch = Scratch::create(&self.root).await?;
        let path = scratch.path().join("result.pdf");
        let length = render(input, &path, scratch.path()).await?;
        Ok(RenderedPdf {
            path,
            length,
            scratch,
        })
    }
}

impl Adapter<Render> for LocalTypst {
    fn check(&self) -> ProcessingFuture<'_, (), RenderError> {
        Box::pin(async { require_renderer().await.map_err(RenderError::Failed) })
    }

    fn execute(
        &self,
        input: RenderInput,
        deadline: Instant,
    ) -> ProcessingFuture<'_, RenderedPdf, RenderError> {
        Box::pin(async move {
            timeout_at(deadline, self.render(input))
                .await
                .map_err(|_| RenderError::Deadline)?
                .map_err(RenderError::Failed)
        })
    }
}

pub struct RenderedPdf {
    path: PathBuf,
    length: u64,
    scratch: Scratch,
}

impl RenderedPdf {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    pub async fn into_reader(self) -> io::Result<Pin<Box<dyn AsyncRead + Send>>> {
        let file = File::open(self.path).await?;
        Ok(Box::pin(PdfReader {
            file,
            _scratch: self.scratch,
        }))
    }
}

struct PdfReader {
    file: File,
    _scratch: Scratch,
}

impl AsyncRead for PdfReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().file).poll_read(cx, buffer)
    }
}

async fn render(input: RenderInput, output: &Path, scratch: &Path) -> Result<u64> {
    let serialized = serde_json::to_vec(&input)?;
    ensure!(
        serialized.len() <= MAX_RENDER_INPUT_BYTES,
        "Document render input exceeds 2 MiB."
    );
    ensure!(
        input.typst_version == DEFAULT_TYPST_VERSION,
        "This Kernel supports Typst {} for Documents.",
        DEFAULT_TYPST_VERSION
    );
    let source_root = scratch.join("input");
    tokio::fs::create_dir(&source_root).await?;
    let source = source_root.join("document.typ");
    let wrapped = format!(
        "#let issue = json.decode({})\n{}",
        typst_string(&serde_json::to_string(&input.snapshot)?),
        input.template
    );
    tokio::fs::write(&source, wrapped).await?;
    for (name, text) in &input.resources {
        let relative = Path::new(name);
        ensure!(
            !relative.is_absolute()
                && relative
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
            "Document resource path is invalid."
        );
        let bytes = if let Some(encoded) = text.strip_prefix("base64:") {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .context("Document resource has invalid base64.")?
        } else {
            text.as_bytes().to_vec()
        };
        ensure!(
            bytes.len() <= 256 * 1024,
            "Document resource exceeds 256 KiB."
        );
        let path = source_root.join(relative);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(path, bytes).await?;
    }
    let binary = std::env::var_os("KONAE_DOCUMENTS_TYPST_BIN").unwrap_or_else(|| "typst".into());
    let log_path = scratch.join("typst.log");
    let log = std::fs::File::create(&log_path)?;
    let mut command = Command::new(binary);
    command
        .args(["compile", "--root"])
        .arg(&source_root)
        .arg("--font-path")
        .arg(&source_root)
        .arg(&source)
        .arg(output)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .stdout(std::process::Stdio::null())
        .stderr(log);
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.as_std_mut().pre_exec(|| {
            #[cfg(not(target_os = "macos"))]
            if libc::setrlimit(
                libc::RLIMIT_AS,
                &libc::rlimit {
                    rlim_cur: 1024 * 1024 * 1024,
                    rlim_max: 1024 * 1024 * 1024,
                },
            ) != 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let cpu = libc::setrlimit(
                libc::RLIMIT_CPU,
                &libc::rlimit {
                    rlim_cur: 30,
                    rlim_max: 31,
                },
            );
            if cpu != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child =
        Child::spawn(&mut command).context("Could not start the local Typst renderer.")?;
    let deadline = tokio::time::Instant::now() + RENDER_TIMEOUT;
    let status = loop {
        if tokio::fs::metadata(output)
            .await
            .map(|meta| meta.len() > MAX_PDF_BYTES)
            .unwrap_or(false)
            || tokio::fs::metadata(&log_path)
                .await
                .map(|meta| meta.len() > MAX_RENDER_LOG_BYTES as u64)
                .unwrap_or(false)
        {
            let _ = child.kill().await;
            bail!("Typst exceeded the 10 MiB PDF or 64 KiB log limit.");
        }
        #[cfg(target_os = "macos")]
        if let Some(pid) = child.id() {
            let rss = Command::new("/bin/ps")
                .args(["-o", "rss=", "-p", &pid.to_string()])
                .output()
                .await?;
            let kib = String::from_utf8_lossy(&rss.stdout)
                .trim()
                .parse::<u64>()
                .unwrap_or_default();
            if kib > 1024 * 1024 {
                let _ = child.kill().await;
                bail!("Typst exceeded the 1 GiB memory limit.");
            }
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            bail!("Document rendering exceeded its 30 second deadline.");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let stderr = tokio::fs::read(&log_path).await.unwrap_or_default();
    ensure!(
        status.success(),
        "Typst failed: {}",
        String::from_utf8_lossy(&stderr)
    );
    let size = tokio::fs::metadata(output).await?.len();
    ensure!(
        size > 0 && size <= MAX_PDF_BYTES,
        "Rendered PDF must be between 1 byte and 10 MiB."
    );
    Ok(size)
}

fn typst_string(value: &str) -> String {
    format!(
        "{}",
        serde_json::to_string(value).unwrap_or_else(|_| "\"{}\"".into())
    )
}

async fn require_renderer() -> Result<()> {
    let binary = std::env::var_os("KONAE_DOCUMENTS_TYPST_BIN").unwrap_or_else(|| "typst".into());
    let (status, stdout) = tokio::time::timeout(RENDER_TIMEOUT, async {
        let mut command = Command::new(binary);
        command
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = Child::spawn(&mut command)?;
        let mut stdout = Vec::new();
        child
            .take_stdout()
            .context("Typst has no version output stream.")?
            .take(MAX_VERSION_BYTES as u64 + 1)
            .read_to_end(&mut stdout)
            .await?;
        ensure!(stdout.len() <= MAX_VERSION_BYTES, "Typst version output exceeds 1 KiB.");
        Ok::<_, anyhow::Error>((child.wait().await?, stdout))
    })
    .await
    .context("Could not check the Documents Typst renderer within 30 seconds.")?
    .context("Documents is enabled, but Typst is unavailable. Install Typst 0.14.2 or set KONAE_DOCUMENTS_TYPST_BIN to its executable path.")?;
    let version = String::from_utf8_lossy(&stdout);
    ensure!(
        status.success()
            && version.split_whitespace().take(2).collect::<Vec<_>>()
                == ["typst", DEFAULT_TYPST_VERSION],
        "Documents needs Typst {}. Set KONAE_DOCUMENTS_TYPST_BIN to its executable path.",
        DEFAULT_TYPST_VERSION
    );
    Ok(())
}
