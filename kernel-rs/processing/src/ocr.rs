use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    time::{Instant, timeout_at},
};

use crate::{Adapter, Operation, ProcessingError as Error, ProcessingFuture, child::Child, scratch::Scratch};

pub const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_TEXT_BYTES: usize = 512 * 1024;
const MAX_PAGES: u32 = 32;

pub(crate) const MAX_SCAN_DURATION: Duration = Duration::from_secs(120);
const CHECK_DURATION: Duration = Duration::from_secs(5);
const PDF_INFO: (&str, &str) = ("KONAE_OCR_PDFINFO_BIN", "pdfinfo");
const PDF_TEXT: (&str, &str) = ("KONAE_OCR_PDFTOTEXT_BIN", "pdftotext");
const PDF_IMAGE: (&str, &str) = ("KONAE_OCR_PDFTOPPM_BIN", "pdftoppm");
const TESSERACT: (&str, &str) = ("KONAE_OCR_TESSERACT_BIN", "tesseract");

pub(crate) fn bounded_scan<'a, F>(
    deadline: Instant,
    scan: impl FnOnce(Instant) -> F + Send + 'a,
) -> ProcessingFuture<'a, String>
where
    F: Future<Output = Result<String, Error>> + Send + 'a,
{
    Box::pin(async move {
        let deadline = deadline.min(Instant::now() + MAX_SCAN_DURATION);
        timeout_at(deadline, scan(deadline)).await.map_err(|_| Error::Deadline)?
    })
}

pub fn default_language() -> String {
    std::env::var("KONAE_OCR_LANGUAGES").unwrap_or_else(|_| "eng".into())
}

pub(crate) fn supports_language(installed: &[String], language: &str) -> bool {
    language.split('+').all(|tag| installed.iter().any(|model| model == tag))
}

pub async fn check_tools(language: &str) -> Result<Vec<String>, Error> {
    let deadline = Instant::now() + CHECK_DURATION;
    let directory = Path::new("/");
    for tool in [PDF_INFO, PDF_TEXT, PDF_IMAGE] {
        let mut process = command(tool, directory);
        process.arg("-v");
        text(process, deadline).await?;
    }
    let mut process = command(TESSERACT, directory);
    process.arg("--list-langs");
    let available = text(process, deadline).await?;
    let installed =
        available.lines().skip(1).map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect::<Vec<_>>();
    if supports_language(&installed, language) { Ok(installed) } else { Err(Error::Unavailable) }
}

pub struct Scan;

impl Operation for Scan {
    const ID: &'static str = "ocr.scan/1";
    type Input = ScanInput;
    type Output = String;
    type Error = Error;
}

pub struct ScanInput {
    pub body: Pin<Box<dyn AsyncRead + Send>>,
    pub size: u64,
    pub content_type: String,
    pub language: String,
}

impl ScanInput {
    pub(crate) fn extension(&self) -> Result<&'static str, Error> {
        if self.size > MAX_INPUT_BYTES {
            return Err(Error::Limit);
        }
        if self.language.len() > 64
            || !self
                .language
                .split('+')
                .all(|tag| !tag.is_empty() && tag.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
        {
            return Err(Error::Invalid);
        }
        match self.content_type.as_str() {
            "application/pdf" => Ok("pdf"),
            "image/png" => Ok("png"),
            "image/jpeg" => Ok("jpg"),
            "image/tiff" => Ok("tiff"),
            "image/webp" => Ok("webp"),
            _ => Err(Error::Invalid),
        }
    }
}

pub struct LocalOcr {
    root: PathBuf,
    slots: Semaphore,
}

impl LocalOcr {
    pub fn new(root: PathBuf) -> Self {
        Self { root, slots: Semaphore::new(2) }
    }

    async fn scan(&self, input: ScanInput, deadline: Instant) -> Result<String, Error> {
        let extension = input.extension()?;
        let _slot = self.slots.acquire().await.map_err(|_| Error::Unavailable)?;
        let scratch = Scratch::create(&self.root).await.map_err(|_| Error::Unavailable)?;
        let source = scratch.path().join(format!("source.{extension}"));
        let mut output = tokio::fs::File::create(&source).await.map_err(|_| Error::Unavailable)?;
        let received =
            tokio::io::copy(&mut input.body.take(input.size + 1), &mut output).await.map_err(|_| Error::Unavailable)?;
        if received != input.size {
            return Err(Error::Invalid);
        }
        output.flush().await.map_err(|_| Error::Unavailable)?;
        drop(output);
        if extension == "pdf" {
            pdf_text(scratch.path(), &source, &input.language, deadline).await
        } else {
            image_text(scratch.path(), &source, &input.language, deadline).await
        }
    }
}

impl Adapter<Scan> for LocalOcr {
    fn execute(&self, input: ScanInput, deadline: Instant) -> ProcessingFuture<'_, String> {
        bounded_scan(deadline, |deadline| self.scan(input, deadline))
    }
}

async fn pdf_text(directory: &Path, input: &Path, language: &str, deadline: Instant) -> Result<String, Error> {
    let mut info = command(PDF_INFO, directory);
    info.arg(input);
    let info = read_document(info, deadline).await?;
    let pages: u32 = info
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|value| value.trim().parse().ok())
        .ok_or(Error::Invalid)?;
    if pages == 0 || pages > MAX_PAGES {
        return Err(Error::Limit);
    }
    let raster = directory.join("page");
    let image = raster.with_extension("png");
    let mut result = String::new();
    for page in 1..=pages {
        let page = page.to_string();
        let range = ["-f", &page, "-l", &page];
        let mut extract = command(PDF_TEXT, directory);
        extract.args(range).args(["-layout", "-nopgbrk"]).arg(input).arg("-");
        let extracted = read_document(extract, deadline).await?;
        let page_text = if extracted.trim().is_empty() {
            let mut render = command(PDF_IMAGE, directory);
            render.args(range).args(["-scale-to", "2048", "-png", "-singlefile"]).arg(input).arg(&raster);
            read_document(render, deadline).await?;
            let recognized = image_text(directory, &image, language, deadline).await?;
            tokio::fs::remove_file(&image).await.map_err(|_| Error::Unavailable)?;
            recognized
        } else {
            extracted
        };
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(page_text.trim());
        if result.len() > MAX_TEXT_BYTES {
            return Err(Error::Limit);
        }
    }
    Ok(result)
}

async fn image_text(directory: &Path, input: &Path, language: &str, deadline: Instant) -> Result<String, Error> {
    let mut recognize = command(TESSERACT, directory);
    recognize.arg(input).args(["stdout", "-l", language]);
    read_document(recognize, deadline).await.map(|result| result.trim().to_owned())
}

fn command((variable, executable): (&str, &str), directory: &Path) -> Command {
    let mut command = Command::new(std::env::var_os(variable).unwrap_or_else(|| executable.into()));
    #[cfg(unix)]
    unsafe {
        command.pre_exec(|| {
            for (resource, maximum) in [
                (libc::RLIMIT_CPU, 30),
                (libc::RLIMIT_FSIZE, 32 * 1024 * 1024),
                #[cfg(not(target_os = "macos"))]
                (libc::RLIMIT_AS, 1536 * 1024 * 1024),
            ] {
                let limit = libc::rlimit { rlim_cur: maximum, rlim_max: maximum };
                if libc::setrlimit(resource, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    command
        .current_dir(directory)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("LC_ALL", "C")
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

async fn text(command: Command, deadline: Instant) -> Result<String, Error> {
    output(command, deadline).await?.ok_or(Error::Unavailable)
}

async fn read_document(command: Command, deadline: Instant) -> Result<String, Error> {
    output(command, deadline).await?.ok_or(Error::Invalid)
}

async fn output(mut command: Command, deadline: Instant) -> Result<Option<String>, Error> {
    let result = tokio::time::timeout_at(deadline, async {
        let mut child = Child::spawn(&mut command).map_err(|_| Error::Unavailable)?;
        let stdout = child.take_stdout().ok_or(Error::Unavailable)?;
        let mut bytes = Vec::new();
        stdout.take(MAX_TEXT_BYTES as u64 + 1).read_to_end(&mut bytes).await.map_err(|_| Error::Unavailable)?;
        if bytes.len() > MAX_TEXT_BYTES {
            return Err(Error::Limit);
        }
        let status = child.wait().await.map_err(|_| Error::Unavailable)?;
        match status.code() {
            Some(0) => String::from_utf8(bytes).map(Some).map_err(|_| Error::Unavailable),
            Some(_) => Ok(None),
            None => Err(Error::Unavailable),
        }
    })
    .await;
    result.map_err(|_| Error::Deadline)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Command {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        shell
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[tokio::test]
    async fn a_document_the_tool_refuses_is_invalid_and_a_killed_tool_is_unavailable() {
        assert_eq!(read_document(shell("printf text"), deadline()).await.as_deref(), Ok("text"));
        assert_eq!(read_document(shell("exit 1"), deadline()).await, Err(Error::Invalid));
        assert_eq!(read_document(shell("kill -9 $$"), deadline()).await, Err(Error::Unavailable));
        assert_eq!(read_document(Command::new("/nonexistent"), deadline()).await, Err(Error::Unavailable));
        assert_eq!(text(shell("exit 1"), deadline()).await, Err(Error::Unavailable));
    }

    #[tokio::test]
    async fn a_scan_waits_for_a_slot_until_its_deadline() {
        let root = std::env::temp_dir().join(format!("konae-ocr-slots-{}", uuid::Uuid::new_v4()));
        let ocr = LocalOcr::new(root.clone());
        let scan = || ScanInput {
            body: Box::pin(tokio::io::empty()),
            size: 1,
            content_type: "image/png".into(),
            language: "eng".into(),
        };
        let held = ocr.slots.acquire_many(2).await.unwrap();
        assert_eq!(ocr.execute(scan(), Instant::now() + Duration::from_millis(50)).await, Err(Error::Deadline));
        let (waited, ()) = tokio::join!(ocr.execute(scan(), deadline()), async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(held);
        });
        assert_eq!(waited, Err(Error::Invalid));
        let _ = tokio::fs::remove_dir_all(root).await;
    }
}
