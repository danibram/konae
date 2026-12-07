use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

const MAX_LINE: usize = 48 * 1024 * 1024;
const MAX_OUTPUT: usize = 8192;

#[derive(Default)]
pub(super) struct Console {
    buffered: Vec<u8>,
    seq: u64,
    id: Option<String>,
    result: Option<Value>,
}

impl Console {
    pub(super) async fn next(
        &mut self,
        reader: &mut (impl AsyncBufRead + Unpin),
    ) -> Result<Option<Value>> {
        loop {
            let buffer = reader.fill_buf().await?;
            if buffer.is_empty() {
                ensure!(
                    self.buffered.is_empty(),
                    "The CLI ended during a JSONL record."
                );
                return Ok(None);
            }
            let newline = buffer.iter().position(|byte| *byte == b'\n');
            let count = newline.unwrap_or(buffer.len());
            ensure!(
                self.buffered.len() + count <= MAX_LINE,
                "The CLI JSONL record exceeded its byte limit."
            );
            self.buffered.extend_from_slice(&buffer[..count]);
            reader.consume(count + usize::from(newline.is_some()));
            if newline.is_some() {
                let message = serde_json::from_slice(&self.buffered)
                    .context("The CLI emitted invalid JSONL.")?;
                self.buffered.clear();
                return Ok(Some(message));
            }
        }
    }

    pub(super) fn receive(&mut self, message: Value) -> Result<Option<Value>> {
        self.seq += 1;
        ensure!(
            message["v"] == 1 && message["seq"] == self.seq && self.result.is_none(),
            "The CLI JSONL sequence is invalid."
        );
        let id = string(&message, "buildId", 128)?;
        ensure!(
            self.id.get_or_insert_with(|| id.to_owned()) == id,
            "The CLI changed its build ID."
        );
        let event = match message["kind"].as_str() {
            Some("phase") => json!({ "kind":"phase", "phase":string(&message, "phase", 64)? }),
            Some("output") => {
                let stream = string(&message, "stream", 6)?;
                ensure!(
                    matches!(stream, "stdout" | "stderr"),
                    "Unknown CLI output stream."
                );
                json!({ "kind":"output", "stream":stream, "text":string(&message, "text", MAX_OUTPUT)? })
            }
            Some("diagnostic") => {
                let mut event = json!({
                    "kind":"diagnostic",
                    "phase":string(&message, "phase", 64)?,
                    "code":string(&message, "code", 128)?,
                    "severity":string(&message, "severity", 16)?,
                    "message":string(&message, "message", 4096)?,
                });
                if let Some(path) = message["path"]
                    .as_str()
                    .filter(|path| crate::sources::holds(path))
                {
                    event["path"] = json!(path);
                    for field in ["line", "column"] {
                        if let Some(value) = message[field].as_u64().filter(|value| *value > 0) {
                            event[field] = json!(value);
                        }
                    }
                }
                event
            }
            Some("result") => {
                ensure!(
                    message["lastSeq"] == self.seq,
                    "The CLI reported a different terminal sequence."
                );
                self.result = Some(message);
                return Ok(None);
            }
            _ => anyhow::bail!("The CLI emitted an unknown JSONL record."),
        };
        Ok(Some(event))
    }

    pub(super) fn finish(self, status: std::process::ExitStatus) -> Result<Value> {
        let result = self
            .result
            .context("The CLI did not emit a terminal record.")?;
        let expected = match result["status"].as_str() {
            Some("succeeded") => 0,
            Some("failed") => 1,
            Some("cancelled") => 130,
            _ => anyhow::bail!("Unknown CLI terminal status."),
        };
        ensure!(
            status.code() == Some(expected),
            "The CLI terminal status differs from its exit code."
        );
        Ok(result)
    }
}

pub(super) fn string<'a>(message: &'a Value, field: &str, max: usize) -> Result<&'a str> {
    message[field]
        .as_str()
        .filter(|value| value.len() <= max)
        .with_context(|| format!("Invalid CLI field {field}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use tokio::io::{AsyncWriteExt, BufReader, duplex};

    fn record(seq: u64, kind: &str) -> Value {
        json!({"v":1, "buildId":"fixture", "seq":seq, "kind":kind})
    }

    #[tokio::test]
    async fn framed_output_preserves_utf8_and_rejects_an_incomplete_record() {
        let (mut writer, reader) = duplex(1024);
        let mut reader = BufReader::with_capacity(2, reader);
        let mut console = Console::default();
        let mut output = record(1, "output");
        output["text"] = json!("café");
        output["stream"] = json!("stderr");
        writer
            .write_all(format!("{output}\n{{").as_bytes())
            .await
            .unwrap();
        writer.shutdown().await.unwrap();
        let observed = console.next(&mut reader).await.unwrap().unwrap();
        let event = console.receive(observed).unwrap().unwrap();
        assert_eq!(event["text"], "café");
        assert!(console.next(&mut reader).await.is_err());
    }

    #[test]
    fn result_requires_consistent_exit_and_one_terminal() {
        let mut result = record(1, "result");
        result["status"] = json!("succeeded");
        result["lastSeq"] = json!(1);
        let mut console = Console::default();
        console.receive(result.clone()).unwrap();
        assert!(console.receive(record(2, "phase")).is_err());
        assert!(
            console
                .finish(std::process::ExitStatus::from_raw(1 << 8))
                .is_err()
        );

        let mut console = Console::default();
        console.receive(result.clone()).unwrap();
        assert_eq!(
            console
                .finish(std::process::ExitStatus::from_raw(0))
                .unwrap(),
            result
        );
    }
}
