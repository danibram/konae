use anyhow::{Context, Result, ensure};
use std::{env, fs, path::Path};
use wirm::wasmparser::{DataKind, Parser, Payload};

fn main() -> Result<()> {
    let inputs: Vec<_> = env::args_os().skip(1).collect();
    ensure!(!inputs.is_empty(), "Pass one or more prepared .wasm files");
    println!("component\tdata_section\tactive_segments\tcopied_bytes\tnonzero_bytes");
    for input in inputs {
        let path = Path::new(&input);
        let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
        let mut section = 0;
        for payload in Parser::new(0).parse_all(&bytes) {
            let Payload::DataSection(data) = payload? else {
                continue;
            };
            section += 1;
            let mut segments = 0;
            let mut copied = 0;
            let mut nonzero = 0;
            for item in data {
                let item = item?;
                if matches!(item.kind, DataKind::Active { .. }) {
                    segments += 1;
                    copied += item.data.len();
                    nonzero += item.data.iter().filter(|&&b| b != 0).count();
                }
            }
            println!(
                "{}\t{section}\t{segments}\t{copied}\t{nonzero}",
                path.display()
            );
        }
    }
    Ok(())
}
