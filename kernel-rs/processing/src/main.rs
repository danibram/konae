use std::path::PathBuf;

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let socket = std::env::var_os("KONAE_OCR_SOCKET")
        .map_or_else(|| PathBuf::from("/run/konae-ocr/ocr.sock"), PathBuf::from);
    let language = konae_processing::ocr::default_language();
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--check")
    {
        return konae_processing::sidecar::UnixOcr::new(socket, language)
            .check()
            .await
            .map_err(|error| std::io::Error::other(format!("OCR sidecar unavailable: {error:?}")));
    }
    let scratch = std::env::var_os("KONAE_OCR_SCRATCH")
        .map_or_else(|| PathBuf::from("/tmp/konae-ocr"), PathBuf::from);
    let installed = konae_processing::ocr::check_tools(&language)
        .await
        .map_err(|error| {
            std::io::Error::other(format!("OCR tools or languages are unavailable: {error:?}"))
        })?;
    let listener = konae_processing::sidecar::listen(&socket).await?;
    konae_processing::sidecar::serve(listener, scratch, installed).await
}
