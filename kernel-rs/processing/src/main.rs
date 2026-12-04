use std::path::PathBuf;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let socket = std::env::var_os("KONAE_OCR_SOCKET")
        .map_or_else(|| PathBuf::from("/run/konae-ocr/ocr.sock"), PathBuf::from);
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--check")
    {
        return konae_processing::sidecar::UnixOcr::new(socket)
            .check()
            .await
            .map_err(|error| std::io::Error::other(format!("OCR sidecar unavailable: {error:?}")));
    }
    let scratch = std::env::var_os("KONAE_OCR_SCRATCH")
        .map_or_else(|| PathBuf::from("/tmp/konae-ocr"), PathBuf::from);
    let language = std::env::var("KONAE_OCR_LANGUAGES").unwrap_or_else(|_| "eng".into());
    konae_processing::ocr::check_tools(&language)
        .await
        .map_err(|error| {
            std::io::Error::other(format!("OCR tools or languages are unavailable: {error:?}"))
        })?;
    let listener = konae_processing::sidecar::listen(&socket).await?;
    konae_processing::sidecar::serve(listener, scratch).await
}
