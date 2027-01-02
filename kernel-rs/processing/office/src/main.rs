use anydoc::Format;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{Cursor, Read},
    path::Path,
};

fn check_package(bytes: &[u8]) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    ensure!(archive.len() <= 2048);
    let mut remaining = 128 * 1024 * 1024u64;
    for index in 0..archive.len() {
        let file = archive.by_index(index)?;
        ensure!(file.enclosed_name().is_some() && !file.is_symlink() && !file.encrypted());
        ensure!(!file.name().to_ascii_lowercase().ends_with("vbaproject.bin"));
        let size = file.size();
        ensure!(size <= remaining && size <= 32 * 1024 * 1024);
        let actual = std::io::copy(&mut file.take(size + 1), &mut std::io::sink())?;
        ensure!(actual == size);
        remaining -= actual;
    }
    Ok(())
}

fn main() -> Result<()> {
    let name = std::env::args().nth(1).context("Missing document")?;
    let path = Path::new(&name);
    let format = Format::from_path(path).context("Unsupported format")?;
    ensure!(fs::metadata(path)?.len() <= 64 * 1024 * 1024);
    let bytes = fs::read(path)?;
    match format {
        Format::Csv | Format::Rtf => (),
        Format::Docx | Format::Excel | Format::Pptx | Format::Odt | Format::Ods | Format::Odp | Format::Epub => {
            check_package(&bytes)?
        }
        _ => anyhow::bail!("Unsupported format"),
    }
    let markdown = anydoc::to_markdown_bytes(&bytes, format)?;
    ensure!(markdown.len() <= 512 * 1024);
    let mut images = 0;
    for asset in anydoc::to_document(&bytes, format)?.assets {
        if !asset.media_type.starts_with("image/") {
            continue;
        }
        ensure!(matches!(asset.media_type.as_str(), "image/png" | "image/jpeg" | "image/webp" | "image/tiff"));
        images += 1;
        ensure!(images <= 32 && asset.bytes.len() <= 16 * 1024 * 1024);
        fs::write(format!("image-{images}"), asset.bytes)?;
    }
    println!("{}", serde_json::json!({"markdown":markdown,"images":images}));
    Ok(())
}
