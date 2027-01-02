use anyhow::{Result, ensure};
use std::process::Command;

fn main() -> Result<()> {
    for input in std::env::args().skip(1) {
        let poppler = Command::new("pdftotext").args(["-layout", "-nopgbrk", &input, "-"]).output()?;
        ensure!(poppler.status.success(), "pdftotext failed");
        let markdown = anydoc::to_markdown(&input)?;
        for (engine, text) in [("Poppler", String::from_utf8(poppler.stdout)?), ("pdf-inspector", markdown)] {
            let ordered = |values: &[&str]| {
                let mut rest = text.as_str();
                values.iter().all(|value| match rest.split_once(value) {
                    Some((_, tail)) => {
                        rest = tail;
                        true
                    }
                    None => false,
                })
            };
            let invoice = ["Agua", "Luz", "Total"]
                .iter()
                .zip(["14.30", "28.10", "42.40"])
                .filter(|(label, price)| text.lines().any(|line| line.contains(**label) && line.contains(price)))
                .count();
            let columns = ordered(&["Norte", "Sur", "Este", "Oeste"]);
            let labels = ["Norte", "Sur", "Este", "Oeste"].iter().filter(|label| text.contains(**label)).count();
            println!("{engine} invoice_rows={invoice}/3 column_labels={labels}/4 column_order={columns}");
        }
    }
    Ok(())
}
