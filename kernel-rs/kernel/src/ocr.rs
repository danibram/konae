use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
};

use konae_functions_executor::{Budget, protocol::BODY_CHUNK_BYTES};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
};

use crate::{
    AppState, Deployment,
    files::{FileReads, OpenFile},
};

const MAX_INPUT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 512 * 1024;
const MAX_PAGES: u32 = 32;
const UNAVAILABLE: &str = "function.ocr-unavailable";
const INVALID: &str = "function.ocr-input";
const LIMITED: &str = "function.ocr-limit";
static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) async fn scan(
    state: &AppState,
    deployment: &Deployment,
    actor: &str,
    id: &str,
    language: Option<&str>,
    budget: &Budget,
) -> Result<Option<String>, String> {
    let files = FileReads::open(state, deployment).map_err(|error| error.code)?;
    let Some(file) = files
        .open_file(Some(actor), id, MAX_INPUT_BYTES)
        .await
        .map_err(|_| UNAVAILABLE)?
    else {
        return Ok(None);
    };
    scan_input(state, file, language, budget).await
}

pub(crate) async fn scan_input(
    state: &AppState,
    mut file: OpenFile,
    language: Option<&str>,
    budget: &Budget,
) -> Result<Option<String>, String> {
    if file.size > MAX_INPUT_BYTES {
        return Err(LIMITED.into());
    }
    let _slot = SLOTS.try_acquire().map_err(|_| LIMITED)?;
    let configured = std::env::var("KONAE_OCR_LANGUAGES").unwrap_or_else(|_| "eng".into());
    let language = language.unwrap_or(&configured);
    if language.len() > 64
        || !language.split('+').all(|tag| {
            !tag.is_empty()
                && tag
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return Err(INVALID.into());
    }
    let extension = match file.content_type.as_str() {
        "application/pdf" => "pdf",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/tiff" => "tiff",
        "image/webp" => "webp",
        _ => return Err(INVALID.into()),
    };
    let directory = state.data_root.join("transfers").join("ocr");
    tokio::fs::create_dir_all(&directory)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let directory = tokio::fs::canonicalize(directory)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let scratch = Scratch(directory.join(uuid::Uuid::new_v4().to_string()));
    tokio::fs::DirBuilder::new()
        .mode(0o700)
        .create(&scratch.0)
        .await
        .map_err(|_| UNAVAILABLE)?;
    let input = scratch.0.join(format!("source.{extension}"));
    let mut output = tokio::fs::File::create(&input)
        .await
        .map_err(|_| UNAVAILABLE)?;
    loop {
        budget.check().map_err(|error| error.code())?;
        let (bytes, done) = file
            .read_chunk(BODY_CHUNK_BYTES)
            .await
            .map_err(|_| UNAVAILABLE)?;
        output.write_all(&bytes).await.map_err(|_| UNAVAILABLE)?;
        if done {
            break;
        }
    }
    output.flush().await.map_err(|_| UNAVAILABLE)?;
    drop(output);
    if extension == "pdf" {
        pdf_text(&scratch.0, &input, language, budget)
            .await
            .map(Some)
    } else {
        image_text(&scratch.0, &input, language, budget)
            .await
            .map(Some)
    }
}

async fn pdf_text(
    directory: &Path,
    input: &Path,
    language: &str,
    budget: &Budget,
) -> Result<String, String> {
    let mut info = command("KONAE_OCR_PDFINFO_BIN", "pdfinfo", directory);
    info.arg(input);
    let info = text(info, budget).await?;
    let pages: u32 = info
        .lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|value| value.trim().parse().ok())
        .ok_or(INVALID)?;
    if pages == 0 || pages > MAX_PAGES {
        return Err(LIMITED.into());
    }
    let raster = directory.join("page");
    let image = raster.with_extension("png");
    let mut result = String::new();
    for page in 1..=pages {
        let page = page.to_string();
        let range = ["-f", &page, "-l", &page];
        let mut extract = command("KONAE_OCR_PDFTOTEXT_BIN", "pdftotext", directory);
        extract
            .args(range)
            .args(["-layout", "-nopgbrk"])
            .arg(input)
            .arg("-");
        let extracted = text(extract, budget).await?;
        let page_text = if extracted.trim().is_empty() {
            let mut render = command("KONAE_OCR_PDFTOPPM_BIN", "pdftoppm", directory);
            render
                .args(range)
                .args(["-scale-to", "2048", "-png", "-singlefile"])
                .arg(input)
                .arg(&raster);
            text(render, budget).await?;
            let recognized = image_text(directory, &image, language, budget).await?;
            tokio::fs::remove_file(&image)
                .await
                .map_err(|_| UNAVAILABLE)?;
            recognized
        } else {
            extracted
        };
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(page_text.trim());
        if result.len() > MAX_TEXT_BYTES {
            return Err(LIMITED.into());
        }
    }
    Ok(result)
}

async fn image_text(
    directory: &Path,
    input: &Path,
    language: &str,
    budget: &Budget,
) -> Result<String, String> {
    let mut recognize = command("KONAE_OCR_TESSERACT_BIN", "tesseract", directory);
    recognize.arg(input).args(["stdout", "-l", language]);
    text(recognize, budget)
        .await
        .map(|result| result.trim().to_owned())
}

fn command(variable: &str, executable: &str, directory: &Path) -> Command {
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
                let limit = libc::rlimit {
                    rlim_cur: maximum,
                    rlim_max: maximum,
                };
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
        .stderr(Stdio::null())
        .kill_on_drop(true);
    command
}

async fn text(mut command: Command, budget: &Budget) -> Result<String, String> {
    let deadline = tokio::time::Instant::from_std(budget.deadline());
    let result = tokio::time::timeout_at(deadline, async {
        budget.check().map_err(|error| error.code())?;
        let mut child = command.spawn().map_err(|_| UNAVAILABLE)?;
        let stdout = child.stdout.take().ok_or(UNAVAILABLE)?;
        let mut bytes = Vec::new();
        stdout
            .take(MAX_TEXT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() > MAX_TEXT_BYTES {
            return Err(LIMITED);
        }
        if !child.wait().await.map_err(|_| UNAVAILABLE)?.success() {
            return Err(UNAVAILABLE);
        }
        String::from_utf8(bytes).map_err(|_| UNAVAILABLE)
    })
    .await;
    result
        .map_err(|_| "deadline_exceeded".to_string())?
        .map_err(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::State, http::Request};
    use serde_json::json;

    #[tokio::test]
    #[ignore = "requires Typst and the Poppler executables"]
    async fn scans_an_authorized_pdf_through_files() {
        let root = std::env::temp_dir().join(format!("konae-ocr-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir(&root).await.unwrap();
        let scratch = Scratch(root);
        let (state, visitor) = crate::tests::login_test_state(&scratch.0, "public").await;
        let deployment = state
            .deployments
            .read()
            .await
            .values()
            .next()
            .unwrap()
            .clone();
        let (owner_headers, owner) =
            crate::tests::signed_in(&state, &deployment.id, &visitor, "owner@example.test");
        let (_, other) =
            crate::tests::signed_in(&state, &deployment.id, &visitor, "other@example.test");
        let pdf = scratch.0.join("sample.pdf");
        crate::documents::render(
            crate::documents::RenderInput {
                template: "The trail is open.".into(),
                resources: Default::default(),
                snapshot: json!({}),
                typst_version: crate::documents::DEFAULT_TYPST_VERSION.into(),
            },
            &pdf,
            &scratch.0.join("render"),
        )
        .await
        .unwrap();
        let data = tokio::fs::read(pdf).await.unwrap();
        let upload = json!({
            "name": "sample.pdf",
            "type": "application/pdf",
            "dataUrl": crate::encode_base64(&data),
        });
        let saved = crate::tests::response_json(
            crate::files::upload_file(
                State(state.clone()),
                owner_headers,
                Request::new(Body::from(upload.to_string())),
            )
            .await,
        )
        .await;
        let id = saved["result"]["id"].as_str().unwrap();
        let budget = Budget::new(std::time::Duration::from_secs(10));
        assert_eq!(
            scan(&state, &deployment, &owner, id, None, &budget)
                .await
                .unwrap(),
            Some("The trail is open.".into())
        );
        assert_eq!(
            scan(&state, &deployment, &other, id, None, &budget)
                .await
                .unwrap(),
            None
        );
    }
}
