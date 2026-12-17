use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::sync::mpsc::SyncSender;

pub const COMPONENT_CRYPTO_INTERFACE: &str = "konae:worker/crypto";
pub const ALLOWED_COMPONENT_IMPORTS: [&str; 16] = [
    "konae:worker/host",
    COMPONENT_CRYPTO_INTERFACE,
    "wasi:cli/stderr@0.2.10",
    "wasi:cli/stderr@0.2.12",
    "wasi:clocks/monotonic-clock@0.2.10",
    "wasi:clocks/monotonic-clock@0.2.12",
    "wasi:clocks/wall-clock@0.2.10",
    "wasi:clocks/wall-clock@0.2.12",
    "wasi:io/error@0.2.10",
    "wasi:io/error@0.2.12",
    "wasi:io/poll@0.2.10",
    "wasi:io/poll@0.2.12",
    "wasi:io/streams@0.2.10",
    "wasi:io/streams@0.2.12",
    "wasi:random/random@0.2.10",
    "wasi:random/random@0.2.12",
];

pub const COMMAND_PIPE: &str = "KONAE_INTERNAL_FUNCTIONS_COMMAND_PIPE";
pub const REPLY_FD: &str = "KONAE_INTERNAL_FUNCTIONS_REPLY_FD";
pub const ABI: &str = "konae-functions-ipc/8";
pub const STRICT_WORKER_BOOTSTRAP: [u8; 4] = *b"KFS1";
const REPLY_MARKER: u8 = 0xfe;
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_OPERATION_BYTES: usize = 1024 * 1024;
pub const BODY_CHUNK_BYTES: usize = 64 * 1024;
pub const RESOURCE_HANDLE_LIMIT: usize = 16;
pub const RESOURCE_BYTE_LIMIT: usize = 64 * 1024 * 1024;
pub const FILES_OPEN: &str = "files.open";
pub const FILES_SAVE: &str = "files.save";
pub const FILES_SAVE_BEGIN: &str = "files.save.begin";
pub const FILES_SAVE_FINISH: &str = "files.save.finish";
pub const OCR_SCAN: &str = "ocr.scan";
pub const DOCUMENTS_RENDER: &str = "documents.render";

pub fn worker_function_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub fn select_worker_function<'a, T>(
    functions: &'a BTreeMap<String, T>,
    name: Option<&str>,
) -> Result<(&'a String, &'a T), &'static str> {
    match name {
        Some(name) => functions.get_key_value(name).ok_or("invalid_function_name"),
        None => functions.first_key_value().ok_or("invalid_init"),
    }
}

pub fn validate_bundles(bundles: &BTreeMap<String, String>) -> Result<(), &'static str> {
    let mut total = 0usize;
    for (name, source) in bundles {
        if !worker_function_name(name) {
            return Err("invalid_function_name");
        }
        if source.len() > 1024 * 1024 {
            return Err("bundle_too_large");
        }
        total = total.saturating_add(source.len());
    }
    if bundles.is_empty() || total > MAX_SOURCE_BYTES {
        return Err("bundle_too_large");
    }
    Ok(())
}

pub fn validate_worker_init(
    abi: &str,
    limits: &WorkerLimits,
    valid_payload: impl FnOnce() -> bool,
) -> Result<(), &'static str> {
    if abi != ABI {
        return Err("worker_protocol_mismatch");
    }
    if !limits.validate() || !valid_payload() {
        return Err("invalid_init");
    }
    Ok(())
}

pub fn operation_fits(operation: &str, args: &Value) -> bool {
    operation.len() <= 128
        && serde_json::to_vec(args).is_ok_and(|bytes| bytes.len() <= MAX_OPERATION_BYTES)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerLimits {
    pub heap_bytes: usize,
    pub response_bytes: usize,
    pub rss_bytes: usize,
    pub operation_limit: usize,
}
impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            heap_bytes: 64 * 1024 * 1024,
            response_bytes: MAX_REPLY_BYTES,
            rss_bytes: 256 * 1024 * 1024,
            operation_limit: 64,
        }
    }
}
impl WorkerLimits {
    pub fn validate(&self) -> bool {
        self.heap_bytes >= 1024 * 1024
            && self.heap_bytes <= self.rss_bytes
            && self.response_bytes > 0
            && self.response_bytes <= MAX_REPLY_BYTES
            && self.operation_limit > 0
            && self.operation_limit <= 4096
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
    #[serde(skip)]
    pub body: Vec<u8>,
    #[serde(default)]
    pub body_len: usize,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyChunk {
    pub bytes: Vec<u8>,
    pub done: bool,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum ResourceRequest {
    Read { maximum: usize },
    Close,
    Write,
}

impl ResourceRequest {
    pub fn validates_reply(self, bytes: &[u8], done: bool) -> bool {
        match self {
            Self::Read { maximum } => bytes.len() <= maximum && (done || !bytes.is_empty()),
            Self::Close | Self::Write => done && bytes.is_empty(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capability {
    pub generation: String,
    pub request: u64,
    pub token: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Deno,
    Starlingmonkey,
    Quickjs,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum ParentMessage {
    Init {
        abi: String,
        bundles: BTreeMap<String, String>,
        generation: String,
        limits: WorkerLimits,
    },
    InitPrepared {
        abi: String,
        generation: String,
        limits: WorkerLimits,
        components: BTreeMap<String, u32>,
    },
    Invoke {
        capability: Capability,
        function: String,
        input: Input,
    },
    Spin {
        capability: Capability,
    },
    // Internal delivery to a JSON consumer. Only OperationResult can cross the pipe.
    #[serde(skip)]
    OperationJson {
        capability: Capability,
        sequence: u64,
        json: String,
    },
    OperationResult {
        capability: Capability,
        sequence: u64,
        result: Result<crate::OperationOutput, String>,
    },
    Cancel {
        capability: Capability,
    },
    BodyChunk {
        capability: Capability,
        sequence: u64,
        body_len: usize,
        #[serde(default)]
        bytes: Vec<u8>,
        done: bool,
    },
    ResourceChunk {
        capability: Capability,
        sequence: u64,
        handle: u32,
        body_len: usize,
        #[serde(skip)]
        bytes: Vec<u8>,
        done: bool,
    },
}
impl ParentMessage {
    pub fn reply_capability(&self) -> Option<&Capability> {
        match self {
            Self::OperationJson { capability, .. }
            | Self::OperationResult { capability, .. }
            | Self::BodyChunk { capability, .. }
            | Self::ResourceChunk { capability, .. } => Some(capability),
            _ => None,
        }
    }

    pub fn operation_result(
        self,
        expected: &Capability,
        sequence: u64,
    ) -> Option<Result<Value, String>> {
        match self {
            Self::OperationResult {
                capability,
                sequence: received,
                result,
            } if &capability == expected && received == sequence => Some(result.map(crate::OperationOutput::into_value)),
            _ => None,
        }
    }

    pub fn body_reply(
        self,
        expected: &Capability,
        sequence: u64,
        maximum: usize,
    ) -> Option<(usize, BodyChunk)> {
        match self {
            Self::BodyChunk {
                capability,
                sequence: received,
                body_len,
                bytes,
                done,
            } if &capability == expected && received == sequence && bytes.len() <= maximum => {
                Some((body_len, BodyChunk { bytes, done }))
            }
            _ => None,
        }
    }

    pub fn resource_reply(
        self,
        expected: &Capability,
        sequence: u64,
        handle: u32,
        request: ResourceRequest,
    ) -> Option<BodyChunk> {
        match self {
            Self::ResourceChunk {
                capability,
                sequence: received,
                handle: received_handle,
                bytes,
                done,
                ..
            } if &capability == expected
                && received == sequence
                && received_handle == handle
                && request.validates_reply(&bytes, done) =>
            {
                Some(BodyChunk { bytes, done })
            }
            _ => None,
        }
    }
}

pub enum WorkerInterrupt {
    Cancel,
    OperationInterrupted,
}

pub fn dispatch_worker_messages(
    mut receive: impl FnMut() -> io::Result<ParentMessage>,
    replies: &SyncSender<ParentMessage>,
    mut command: impl FnMut(ParentMessage) -> bool,
    mut interrupt: impl FnMut(&Capability, WorkerInterrupt),
) {
    while let Ok(message) = receive() {
        let delivered = match &message {
            ParentMessage::OperationResult {
                capability, result, ..
            } => {
                if matches!(result, Err(code) if code == "cancelled" || code == "deadline_exceeded")
                {
                    interrupt(capability, WorkerInterrupt::OperationInterrupted);
                }
                replies.try_send(message).is_ok()
            }
            ParentMessage::OperationJson { .. }
            | ParentMessage::BodyChunk { .. }
            | ParentMessage::ResourceChunk { .. } => {
                replies.try_send(message).is_ok()
            }
            ParentMessage::Cancel { capability } => {
                interrupt(capability, WorkerInterrupt::Cancel);
                true
            }
            ParentMessage::Invoke { .. } | ParentMessage::Spin { .. } => command(message),
            ParentMessage::Init { .. } | ParentMessage::InitPrepared { .. } => false,
        };
        if !delivered {
            break;
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum ChildMessage {
    Ready {
        abi: String,
        generation: String,
        #[serde(default)]
        engine: Option<EngineKind>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        direct_replies: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        direct_commands: bool,
    },
    Operation {
        capability: Capability,
        sequence: u64,
        operation: String,
        args: Value,
    },
    BodyRead {
        capability: Capability,
        sequence: u64,
        maximum: usize,
    },
    Resource {
        capability: Capability,
        sequence: u64,
        handle: u32,
        request: ResourceRequest,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    Reply {
        capability: Capability,
        output: Output,
    },
    Failure {
        capability: Option<Capability>,
        code: String,
        detail: Option<String>,
    },
}

impl ChildMessage {
    pub fn from_invocation(
        capability: Capability,
        result: anyhow::Result<Output>,
        refusal: Option<String>,
        fallback: &'static str,
    ) -> Self {
        match result {
            Ok(output) if refusal.is_none() => Self::Reply { capability, output },
            outcome => {
                let error = outcome.err();
                let worker_error = error.as_ref().and_then(|cause| cause.downcast_ref::<crate::WorkerError>());
                let code = refusal.unwrap_or_else(|| {
                    worker_error.map_or(fallback, crate::WorkerError::code).to_owned() });
                Self::Failure {
                    capability: Some(capability),
                    code,
                    detail: worker_error.and_then(crate::WorkerError::detail).map(str::to_owned),
                }
            }
        }
    }
}

pub fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let mut frame = Vec::with_capacity(128);
    frame.extend_from_slice(&[0; 4]);
    serde_json::to_writer(&mut frame, message).map_err(io::Error::other)?;
    let len = frame.len() - 4;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::other("frame_too_large"));
    }
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(frame)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BinaryHeader<C> {
    kind: BinaryKind,
    capability: C,
    sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handle: Option<u32>,
    body_len: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    done: Option<bool>,
}

#[derive(Serialize, Deserialize)]
enum BinaryKind {
    BodyChunk,
    ResourceChunk,
    ResourceWrite,
}

pub fn encode_parent(message: &ParentMessage) -> io::Result<Vec<u8>> {
    let (capability, sequence, body_len, bytes, done) = match message {
        ParentMessage::BodyChunk { capability, sequence, body_len, bytes, done }
        | ParentMessage::ResourceChunk { capability, sequence, body_len, bytes, done, .. } =>
            (capability, sequence, body_len, bytes, done),
        _ => return encode(message),
    };
    let (kind, handle) = match message {
        ParentMessage::ResourceChunk { handle, .. } => (BinaryKind::ResourceChunk, Some(*handle)),
        _ => (BinaryKind::BodyChunk, None),
    };
    encode_binary(
        BinaryHeader {
            kind,
            capability,
            sequence: *sequence,
            handle,
            body_len: *body_len,
            done: Some(*done),
        },
        bytes,
    )
}

fn encode_binary(header: BinaryHeader<&Capability>, bytes: &[u8]) -> io::Result<Vec<u8>> {
    if bytes.len() > BODY_CHUNK_BYTES || header.body_len != bytes.len() {
        return Err(io::Error::other("frame_too_large"));
    }
    let header = serde_json::to_vec(&header).map_err(io::Error::other)?;
    let payload_len = 5 + header.len() + bytes.len();
    if header.len() > MAX_HEADER_BYTES {
        return Err(io::Error::other("frame_too_large"));
    }
    let mut frame = Vec::with_capacity(payload_len + 4);
    frame.extend_from_slice(&(payload_len as u32).to_be_bytes());
    frame.push(0xff);
    frame.extend_from_slice(&(header.len() as u32).to_be_bytes());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(bytes);
    Ok(frame)
}
// A cancellation can interrupt a frame. The grace period resumes at the same byte.
#[derive(Default)]
pub struct FrameReader {
    header: [u8; 5],
    header_read: usize,
    payload: Vec<u8>,
    payload_read: usize,
}

impl FrameReader {
    pub fn try_read_json_parent(
        &mut self,
        reader: &mut impl Read,
    ) -> io::Result<Option<ParentMessage>> {
        self.try_read(reader)?.map(decode_json_parent).transpose()
    }

    pub(crate) fn try_read_child(
        &mut self,
        reader: &mut impl Read,
    ) -> io::Result<Option<ChildMessage>> {
        self.try_read(reader)?.map(decode_child).transpose()
    }

    fn try_read(&mut self, reader: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
        if self.header_read < self.header.len() {
            self.header_read += read_some(reader, &mut self.header[self.header_read..])?;
            if self.header_read < 4 {
                return Ok(None);
            }
            let len = u32::from_be_bytes(self.header[..4].try_into().unwrap()) as usize;
            if len == 0 || len > MAX_FRAME_BYTES {
                return Err(io::Error::other("invalid_frame_length"));
            }
            if self.header_read == 4 {
                return Ok(None);
            }
            let marker = self.header[4];
            if (marker == 0xff && len > 5 + MAX_HEADER_BYTES + BODY_CHUNK_BYTES)
                || (marker == REPLY_MARKER && len > 5 + MAX_HEADER_BYTES + MAX_REPLY_BYTES)
            {
                return Err(invalid_binary_frame());
            }
            self.payload = vec![0; len];
            self.payload[0] = marker;
            self.payload_read = 1;
        }
        if self.payload_read < self.payload.len() {
            self.payload_read += read_some(reader, &mut self.payload[self.payload_read..])?;
            if self.payload_read < self.payload.len() {
                return Ok(None);
            }
        }
        self.header_read = 0;
        Ok(Some(std::mem::take(&mut self.payload)))
    }
}

fn read_some(reader: &mut impl Read, bytes: &mut [u8]) -> io::Result<usize> {
    match reader.read(bytes)? {
        0 => Err(io::ErrorKind::UnexpectedEof.into()),
        n => Ok(n),
    }
}

fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut frame = FrameReader::default();
    loop {
        match frame.try_read(reader) {
            Ok(Some(bytes)) => return Ok(bytes),
            Ok(None) => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

pub fn read<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> io::Result<T> {
    let bytes = read_frame(reader)?;
    if bytes.first() == Some(&0xff) {
        return Err(io::Error::other("binary_parent_frame"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
pub fn read_parent<R: Read>(reader: &mut R) -> io::Result<ParentMessage> {
    decode_parent(read_frame(reader)?)
}

// The Kernel writes the tag first. Other field orders use the ordinary decoder.
pub fn read_json_parent(reader: &mut impl Read) -> io::Result<ParentMessage> {
    decode_json_parent(read_frame(reader)?)
}

fn decode_json_parent(frame: Vec<u8>) -> io::Result<ParentMessage> {
    // Small replies cost less to decode once than to probe and then fall back.
    const MIN_ROW_FRAME_BYTES: usize = 2 * 1024;
    if frame.len() >= MIN_ROW_FRAME_BYTES
        && frame.starts_with(br#"{"kind":"OperationResult","#)
        && let Some(reply) = scalar_rows::decode(&frame)
    {
        return Ok(reply);
    }
    decode_parent(frame)
}

mod scalar_rows {
    use super::{Capability, ParentMessage};
    use serde::de::{Deserialize, Deserializer, Error, MapAccess, Visitor};

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply<'a> {
        kind: &'a str,
        capability: Capability,
        sequence: u64,
        result: Result<Vec<Row>, String>,
    }

    // Forward only unescaped strings, integers, booleans and null. Floats can round
    // when the ordinary decoder parses them and must go through that same conversion.
    struct Field;

    impl<'de> Deserialize<'de> for Field {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(Field)
        }
    }

    impl<'de> Visitor<'de> for Field {
        type Value = Self;

        fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("unescaped text, an integer, a boolean or null")
        }

        fn visit_borrowed_str<E: Error>(self, _: &'de str) -> Result<Self, E> {
            Ok(Field)
        }

        fn visit_u64<E: Error>(self, _: u64) -> Result<Self, E> {
            Ok(Field)
        }

        fn visit_i64<E: Error>(self, _: i64) -> Result<Self, E> {
            Ok(Field)
        }

        fn visit_bool<E: Error>(self, _: bool) -> Result<Self, E> {
            Ok(Field)
        }

        fn visit_unit<E: Error>(self) -> Result<Self, E> {
            Ok(Field)
        }
    }

    // A zero-sized row lets Serde check the array without allocating a row tree.
    // Escaped strings, other types and unsorted or duplicate keys use the Value decoder.
    struct Row;

    impl<'de> Deserialize<'de> for Row {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_map(Row)
        }
    }

    impl<'de> Visitor<'de> for Row {
        type Value = Self;

        fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
            out.write_str("a row of simple fields")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
            let mut last = None;
            while let Some(key) = map.next_key::<&str>()? {
                if last.is_some_and(|prior| prior >= key) {
                    return Err(M::Error::custom("unordered row"));
                }
                last = Some(key);
                map.next_value::<Field>()?;
            }
            Ok(Row)
        }
    }

    pub(super) fn decode(frame: &[u8]) -> Option<ParentMessage> {
        let reply: Reply = serde_json::from_slice(frame).ok()?;
        if reply.kind != "OperationResult" {
            return None;
        }
        reply.result.ok()?;
        // Only the final field can contain the validated row array. Forward its Ok wrapper.
        let text = std::str::from_utf8(frame).ok()?;
        let (_, json) = text.strip_suffix('}')?.split_once(r#","result":"#)?;
        if !json.starts_with(r#"{"Ok":["#) || !json.ends_with("]}") {
            return None;
        }
        Some(ParentMessage::OperationJson {
            capability: reply.capability,
            sequence: reply.sequence,
            json: json.to_owned(),
        })
    }
}

fn decode_parent(frame: Vec<u8>) -> io::Result<ParentMessage> {
    decode_message(
        frame,
        |message| matches!(message, ParentMessage::ResourceChunk { .. }),
        |header, bytes| match (header.kind, header.handle, header.done) {
            (BinaryKind::BodyChunk, None, Some(done)) => {
                Some(ParentMessage::BodyChunk {
                    capability: header.capability,
                    sequence: header.sequence,
                    body_len: header.body_len,
                    bytes,
                    done,
                })
            }
            (BinaryKind::ResourceChunk, Some(handle), Some(done)) if done || !bytes.is_empty() => {
                Some(ParentMessage::ResourceChunk {
                    capability: header.capability,
                    sequence: header.sequence,
                    handle,
                    body_len: header.body_len,
                    bytes,
                    done,
                })
            }
            _ => None,
        },
    )
}

fn decode_message<Message: serde::de::DeserializeOwned>(
    frame: Vec<u8>,
    binary_only: impl FnOnce(&Message) -> bool,
    from_binary: impl FnOnce(BinaryHeader<Capability>, Vec<u8>) -> Option<Message>,
) -> io::Result<Message> {
    if frame.first() == Some(&0xff) {
        let (header, bytes) = decode_binary(frame)?;
        return from_binary(header, bytes).ok_or_else(invalid_binary_frame);
    }
    let message = serde_json::from_slice(&frame).map_err(io::Error::other)?;
    if binary_only(&message) {
        return Err(invalid_binary_frame());
    }
    Ok(message)
}

fn invalid_binary_frame() -> io::Error {
    io::Error::other("invalid_binary_frame")
}

fn binary_header_end(frame: &[u8]) -> io::Result<usize> {
    let length = frame.get(1..5).ok_or_else(invalid_binary_frame)?.try_into().unwrap();
    let header_len = u32::from_be_bytes(length) as usize;
    if !(1..=MAX_HEADER_BYTES).contains(&header_len) || 5 + header_len > frame.len() {
        return Err(invalid_binary_frame());
    }
    Ok(5 + header_len)
}

fn decode_binary(mut frame: Vec<u8>) -> io::Result<(BinaryHeader<Capability>, Vec<u8>)> {
    let header_end = binary_header_end(&frame)?;
    let header: BinaryHeader<Capability> =
        serde_json::from_slice(&frame[5..header_end]).map_err(io::Error::other)?;
    let bytes = frame.split_off(header_end);
    if header.body_len != bytes.len() || bytes.len() > BODY_CHUNK_BYTES {
        return Err(invalid_binary_frame());
    }
    Ok((header, bytes))
}

pub fn read_child(reader: &mut impl Read) -> io::Result<ChildMessage> {
    decode_child(read_frame(reader)?)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyHeader<C, H> {
    capability: C,
    status: u16,
    headers: H,
    body_len: usize,
}

fn encode_reply(capability: &Capability, output: &Output) -> io::Result<Option<Vec<u8>>> {
    if output.body.len() > MAX_REPLY_BYTES {
        return Ok(None);
    }
    let header = ReplyHeader {
        capability,
        status: output.status,
        headers: &output.headers,
        body_len: output.body.len(),
    };
    let mut frame = Vec::with_capacity(512 + output.body.len());
    frame.extend_from_slice(&[0, 0, 0, 0, REPLY_MARKER, 0, 0, 0, 0]);
    serde_json::to_writer(&mut frame, &header).map_err(io::Error::other)?;
    let header_len = frame.len() - 9;
    // Escaping header values can push valid HTTP headers over the binary metadata limit.
    if header_len > MAX_HEADER_BYTES {
        return Ok(None);
    }
    let len = 5 + header_len + output.body.len();
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    frame[5..9].copy_from_slice(&(header_len as u32).to_be_bytes());
    frame.extend_from_slice(output.body.as_bytes());
    Ok(Some(frame))
}

fn decode_reply(mut frame: Vec<u8>) -> io::Result<ChildMessage> {
    let end = binary_header_end(&frame)?;
    let header: ReplyHeader<Capability, Vec<(String, String)>> =
        serde_json::from_slice(&frame[5..end]).map_err(io::Error::other)?;
    if header.body_len != frame.len() - end || header.body_len > MAX_REPLY_BYTES {
        return Err(invalid_binary_frame());
    }
    frame.copy_within(end.., 0);
    frame.truncate(header.body_len);
    let body = String::from_utf8(frame).map_err(|_| invalid_binary_frame())?;
    Ok(ChildMessage::Reply {
        capability: header.capability,
        output: Output { status: header.status, headers: header.headers, body },
    })
}

fn decode_child(frame: Vec<u8>) -> io::Result<ChildMessage> {
    if frame.first() == Some(&REPLY_MARKER) {
        return decode_reply(frame);
    }
    decode_message(
        frame,
        |message| matches!(message, ChildMessage::Resource { request: ResourceRequest::Write, .. }),
        |header, bytes| match (header.kind, header.handle, header.done) {
            (BinaryKind::ResourceWrite, Some(handle), None) if !bytes.is_empty() => {
                Some(ChildMessage::Resource {
                    capability: header.capability,
                    sequence: header.sequence,
                    handle,
                    request: ResourceRequest::Write,
                    bytes,
                })
            }
            _ => None,
        },
    )
}

pub fn write_child(writer: &mut impl Write, message: &ChildMessage) -> io::Result<()> {
    if let ChildMessage::Reply { capability, output } = message
        && let Some(frame) = encode_reply(capability, output)?
    {
        writer.write_all(&frame)?;
        return writer.flush();
    }
    if let ChildMessage::Resource {
        capability,
        sequence,
        handle,
        request: ResourceRequest::Write,
        bytes,
    } = message { if bytes.is_empty() { return Err(invalid_binary_frame());
        }
        let header = BinaryHeader {
            kind: BinaryKind::ResourceWrite,
            capability,
            sequence: *sequence,
            handle: Some(*handle),
            body_len: bytes.len(),
            done: None,
        };
        writer.write_all(&encode_binary(header, bytes)?)?;
        return writer.flush();
    }
    write(writer, message)
}

pub fn write<W: Write, T: Serialize>(writer: &mut W, message: &T) -> io::Result<()> {
    writer.write_all(&encode(message)?)?;
    writer.flush()
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn direct_delivery_requires_worker_acknowledgement_for_each_message_type() {
        for (replies, commands) in [(false, false), (true, false), (true, true)] {
            let ready = ChildMessage::Ready {
                abi: ABI.into(),
                generation: "g".into(),
                engine: Some(EngineKind::Starlingmonkey),
                direct_replies: replies,
                direct_commands: commands,
            };
            let frame = encode(&ready).unwrap();
            let wire: Value = serde_json::from_slice(&frame[4..]).unwrap();
            assert_eq!(wire.get("direct_replies"), replies.then_some(&Value::Bool(true)));
            assert_eq!(wire.get("direct_commands"), commands.then_some(&Value::Bool(true)));
            let decoded = read_child(&mut frame.as_slice()).unwrap();
            assert!(matches!(decoded,
                ChildMessage::Ready { direct_replies, direct_commands, .. }
                    if direct_replies == replies && direct_commands == commands
            ));
        }
    }

    #[test]
    fn json_frames_prefix_the_exact_serialized_byte_count() {
        let value = serde_json::json!({"rows": ["café", "🍉", "\n\0\\\"", "a".repeat(8192)]});
        let expected = serde_json::to_vec(&value).unwrap();
        let frame = encode(&value).unwrap();
        assert_eq!(&frame[..4], &(expected.len() as u32).to_be_bytes());
        assert_eq!(&frame[4..], expected);
        let at_limit = "x".repeat(MAX_FRAME_BYTES - 2);
        assert_eq!(encode(&at_limit).unwrap().len(), MAX_FRAME_BYTES + 4);
        assert_eq!(encode(&(at_limit + "x")).unwrap_err().to_string(), "frame_too_large");
    }

    #[test]
    fn init_invoke_and_failure_round_trip() {
        let init = ParentMessage::Init {
            abi: ABI.into(),
            bundles: BTreeMap::from([
                ("orders".into(), "export function handle() {}".into()),
                ("users".into(), "export function handle() {}".into()),
            ]),
            generation: "generation".into(),
            limits: WorkerLimits::default(),
        };
        let decoded: ParentMessage = read(&mut Cursor::new(encode(&init).unwrap())).unwrap();
        assert_eq!(serde_json::to_value(init).unwrap(), serde_json::to_value(decoded).unwrap());

        let invoke = ParentMessage::Invoke {
            capability: Capability { generation: "generation".into(), request: 1, token: "token".into(), },
            function: "users".into(),
            input: Input {
                url: "http://example.test".into(),
                method: "GET".into(),
                headers: vec![],
                body: vec![],
                body_len: 0,
                actor: "".into(),
                operations: Vec::new(),
            },
        };
        let decoded: ParentMessage = read(&mut Cursor::new(encode(&invoke).unwrap())).unwrap();
        let ParentMessage::Invoke { input,.. } = &decoded else { panic!("unexpected message"); };
        assert!(input.operations.is_empty());
        assert!(serde_json::to_value(input).unwrap().get("operations").is_none());
        assert_eq!(serde_json::to_value(invoke).unwrap(), serde_json::to_value(decoded).unwrap());

        let failure = ChildMessage::Failure {
            capability: None,
            code: "handler_error".into(),
            detail: Some("TypeError: failed".into()),
        };
        let decoded: ChildMessage = read(&mut Cursor::new(encode(&failure).unwrap())).unwrap();
        assert_eq!(serde_json::to_value(failure).unwrap(), serde_json::to_value(decoded).unwrap());
    }

    #[test]
    fn worker_routes_replies_and_interrupts_before_accepting_more_commands() {
        let capability = Capability { generation: "g".into(), request: 1, token: "t".into(), };
        let messages = [
            ParentMessage::Spin { capability: capability.clone(), },
            ParentMessage::OperationResult { capability: capability.clone(), sequence: 1, result: Err("deadline_exceeded".into()), },
            ParentMessage::Cancel { capability: capability.clone(), },
            ParentMessage::BodyChunk { capability: capability.clone(), sequence: 2, body_len: 1, bytes: vec![42], done: false, },
            ParentMessage::Init {
                abi: ABI.into(),
                bundles: BTreeMap::new(),
                generation: "g".into(),
                limits: WorkerLimits::default(),
            },
            ParentMessage::Spin { capability: capability.clone(), },
        ];
        let bytes: Vec<u8> = messages.iter().flat_map(|message| encode_parent(message).unwrap()).collect();
        let (replies, read_reply) = std::sync::mpsc::sync_channel(2);
        let events = std::cell::RefCell::new(Vec::new());
        let mut input = Cursor::new(bytes);
        dispatch_worker_messages(|| read_parent(&mut input), &replies, |command| { assert!(matches!(command, ParentMessage::Spin {.. }));
                events.borrow_mut().push("spin");
                true }, |received, reason| { assert_eq!(received, &capability);
                match reason {
                    WorkerInterrupt::OperationInterrupted => {
                        assert!(read_reply.try_recv().is_err());
                        events.borrow_mut().push("operation interrupted");
                    }
                    WorkerInterrupt::Cancel => events.borrow_mut().push("cancel"),
                }
            },
        );
        assert_eq!(events.into_inner(), ["spin", "operation interrupted", "cancel"]);
        assert_eq!(read_reply.try_recv().unwrap().operation_result(&capability, 1), Some(Err("deadline_exceeded".into())));
        let (length, chunk) = read_reply.try_recv().unwrap().body_reply(&capability, 2, 1).unwrap();
        assert_eq!((length, chunk.bytes, chunk.done), (1, vec![42], false));
    }

    #[test]
    fn rejects_oversized_frame_before_reading_payload() {
        let bytes = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
        let mut reader = Cursor::new(bytes);
        assert!(read::<_, ParentMessage>(&mut reader).is_err());
        assert_eq!(reader.position(), 4);
    }

    #[test]
    fn rejects_truncated_frame_and_unknown_fields() {
        let mut short = Cursor::new([0, 0, 0, 8, b'{']);
        assert!(read::<_, ParentMessage>(&mut short).is_err());
        let data = br#"{"kind":"Cancel","capability":{"generation":"g","request":1,"token":"t"},"actor":"owner"}"#;
        let mut bytes = (data.len() as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(data);
        assert!(read::<_, ParentMessage>(&mut Cursor::new(bytes)).is_err());
    }

    #[test]
    fn preserves_operation_error_and_capability_on_roundtrip() {
        let capability = Capability { generation: "worker-1".into(), request: 2, token: "request-2".into(), };
        let message = ParentMessage::OperationResult {
            capability: capability.clone(),
            sequence: 3,
            result: Err("idempotency_conflict".into()),
        };
        let decoded: ParentMessage = read(&mut Cursor::new(encode(&message).unwrap())).unwrap();
        match decoded {
            ParentMessage::OperationResult {
                capability: actual,
                sequence,
                result,
            } => {
                assert_eq!(actual, capability);
                assert_eq!(sequence, 3);
                assert_eq!(result.unwrap_err(), "idempotency_conflict");
            }
            _ => panic!("unexpected frame"),
        }
    }

    #[test]
    fn body_chunk_uses_bounded_binary_payload_and_rejects_malformed_length() {
        let message = ParentMessage::BodyChunk {
            capability: Capability { generation: "worker-1".into(), request: 1, token: "token".into(), },
            sequence: 1,
            body_len: BODY_CHUNK_BYTES,
            bytes: vec![0xff; BODY_CHUNK_BYTES],
            done: false,
        };
        let frame = encode_parent(&message).unwrap();
        assert_eq!(frame[4], 0xff);
        let decoded = read_parent(&mut Cursor::new(frame)).unwrap();
        match decoded {
            ParentMessage::BodyChunk {
                body_len, bytes,.. } => { assert_eq!(body_len, BODY_CHUNK_BYTES);
                assert_eq!(bytes, vec![0xff; BODY_CHUNK_BYTES]);
            }
            _ => panic!("unexpected message"),
        }
        let malformed = encode_parent(&ParentMessage::BodyChunk {
            capability: Capability { generation: "worker-1".into(), request: 1, token: "token".into(), },
            sequence: 1,
            body_len: 1,
            bytes: vec![0],
            done: false,
        }).unwrap();
        let mut malformed = malformed;
        let header_len = u32::from_be_bytes(malformed[5..9].try_into().unwrap()) as usize;
        let header_end = 9 + header_len;
        let header = std::str::from_utf8(&malformed[9..header_end]).unwrap();
        let broken = header.replace("\"body_len\":1", "\"body_len\":2");
        assert_ne!(broken, header);
        malformed[9..header_end].copy_from_slice(broken.as_bytes());
        assert!(read_parent(&mut Cursor::new(malformed)).is_err());
    }

    #[test]
    fn body_chunk_may_finish_with_bytes_and_still_refuses_an_oversized_frame() {
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into(), };
        let message = ParentMessage::BodyChunk {
            capability: capability.clone(),
            sequence: 4,
            body_len: 3,
            bytes: vec![1, 2, 3],
            done: true,
        };
        let decoded = read_parent(&mut Cursor::new(encode_parent(&message).unwrap())).unwrap();
        let ParentMessage::BodyChunk { sequence, bytes, done,.. } = decoded else { panic!("unexpected message"); };
        assert_eq!(sequence, 4);
        assert_eq!(bytes, [1, 2, 3]);
        assert!(done);
        assert!(
            encode_parent(&ParentMessage::BodyChunk {
                capability,
                sequence: 5,
                body_len: BODY_CHUNK_BYTES + 1,
                bytes: vec![0; BODY_CHUNK_BYTES + 1],
                done: true,
            }).is_err());
    }

    #[test]
    fn resource_final_chunk_carries_bytes_and_handle_in_a_binary_frame() {
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into(), };
        let message = ParentMessage::ResourceChunk {
            capability: capability.clone(),
            sequence: 2,
            handle: 7,
            body_len: 3,
            bytes: vec![0, 0xff, 0x80],
            done: true,
        };
        let frame = encode_parent(&message).unwrap();
        assert_eq!(frame[4], 0xff);
        assert_eq!(&frame[frame.len() - 3..], &[0, 0xff, 0x80]);
        let decoded = read_parent(&mut Cursor::new(frame)).unwrap();
        let ParentMessage::ResourceChunk {
            capability: received,
            sequence,
            handle,
            body_len,
            bytes,
            done,
        } = decoded else { panic!("unexpected message");
        };
        assert_eq!((received, sequence, handle, body_len), (capability, 2, 7, 3));
        assert_eq!(bytes, [0, 0xff, 0x80]);
        assert!(done);
        assert!(read_parent(&mut Cursor::new(encode(&message).unwrap())).is_err());
    }

    fn reply(body: String, value: &str) -> ChildMessage {
        ChildMessage::Reply {
            capability: Capability {
                generation: "worker-1".into(),
                request: 17,
                token: "secret".into(),
            },
            output: Output {
                status: 201,
                headers: vec![("x-note".into(), value.into()), ("x-note".into(), "α".into())],
                body,
            },
        }
    }

    #[test]
    fn replies_keep_their_utf8_bytes_and_match_the_json_decoder() {
        for body in [
            String::new(),
            "a\0\n\r\"\\🐟".repeat(9000),
            "é".repeat(MAX_REPLY_BYTES / 2),
        ] {
            let message = reply(body.clone(), "quote\"\\");
            let mut frame = Vec::new();
            write_child(&mut frame, &message).unwrap();
            assert_eq!(frame[4], REPLY_MARKER);
            assert!(frame.ends_with(body.as_bytes()));
            assert!(read_json_parent(&mut frame.as_slice()).is_err());
            let expected = encode(&message).unwrap();
            let received = read_child(&mut frame.as_slice()).unwrap();
            assert_eq!(encode(&received).unwrap(), expected);
            let legacy = read_child(&mut expected.as_slice()).unwrap();
            assert_eq!(encode(&legacy).unwrap(), expected);
        }
    }

    #[test]
    fn escaped_metadata_can_fall_back_without_changing_header_limits() {
        let message = reply("ok".into(), &"\\".repeat(MAX_HEADER_BYTES / 2));
        let mut frame = Vec::new();
        write_child(&mut frame, &message).unwrap();
        assert_eq!(frame, encode(&message).unwrap());
        assert_eq!(encode(&read_child(&mut frame.as_slice()).unwrap()).unwrap(), frame);
    }

    #[test]
    fn reply_frames_reject_invalid_lengths_metadata_and_utf8() {
        let mut valid = Vec::new();
        write_child(&mut valid, &reply("ok".into(), "abc")).unwrap();
        let mut wrong_size = valid.clone();
        let size = (wrong_size.len() as u32 - 5).to_be_bytes();
        wrong_size[..4].copy_from_slice(&size);
        assert!(read_child(&mut wrong_size.as_slice()).is_err());
        let mut bad_utf8 = valid.clone();
        *bad_utf8.last_mut().unwrap() = 0xff;
        assert!(read_child(&mut bad_utf8.as_slice()).is_err());
        for len in [0, 1, valid.len(), MAX_HEADER_BYTES + 1, u32::MAX as usize] {
            let mut frame = valid.clone();
            frame[5..9].copy_from_slice(&(len as u32).to_be_bytes());
            assert!(read_child(&mut frame.as_slice()).is_err());
        }
        let mut wrong_kind = valid;
        wrong_kind[4] = 0xff;
        assert!(read_child(&mut wrong_kind.as_slice()).is_err());
        let mut frame = FrameReader::default();
        let mut prefix = ((6 + MAX_HEADER_BYTES + MAX_REPLY_BYTES) as u32).to_be_bytes().to_vec();
        prefix.push(REPLY_MARKER);
        assert!(frame.try_read_child(&mut prefix.as_slice()).is_err());
        assert!(frame.payload.is_empty());
    }

    #[test]
    fn reply_metadata_requires_a_capability_and_a_bounded_body() {
        let message = reply(String::new(), "note");
        let mut frame = Vec::new();
        write_child(&mut frame, &message).unwrap();
        let fields: Value = serde_json::from_slice(&frame[9..]).unwrap();
        let mut missing = fields.clone();
        missing.as_object_mut().unwrap().remove("capability");
        let mut extra = fields.clone();
        extra["sequence"] = 1.into();
        let mut oversized = fields;
        oversized["body_len"] = (MAX_REPLY_BYTES + 1).into();
        for metadata in [missing, extra, oversized] {
            let bytes = serde_json::to_vec(&metadata).unwrap();
            let body_len = metadata["body_len"].as_u64().unwrap() as usize;
            let len = 5 + bytes.len() + body_len;
            let mut frame = (len as u32).to_be_bytes().to_vec();
            frame.push(REPLY_MARKER);
            frame.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
            frame.extend_from_slice(&bytes);
            frame.resize(4 + len, b'x');
            assert!(read_child(&mut frame.as_slice()).is_err());
        }
    }

    #[test]
    fn worker_init_rejects_the_previous_ipc_version() {
        assert_eq!(
            validate_worker_init("konae-functions-ipc/7", &WorkerLimits::default(), || true),
            Err("worker_protocol_mismatch")
        );
    }

    #[test]
    fn frame_reader_resumes_at_every_split_and_stops_before_the_next_message() {
        struct Pending;
        impl Read for Pending {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
        }

        let ready = ChildMessage::Ready {
            abi: ABI.into(),
            generation: "worker-1".into(),
            engine: None,
            direct_replies: false,
            direct_commands: false,
        };
        let resource = ChildMessage::Resource {
            capability: Capability {
                generation: "worker-1".into(),
                request: 1,
                token: "token".into(),
            },
            sequence: 3,
            handle: 7,
            request: ResourceRequest::Write,
            bytes: vec![0, 0xff, 0x80],
        };
        let mut bytes = Vec::new();
        write_child(&mut bytes, &ready).unwrap();
        write_child(&mut bytes, &resource).unwrap();
        write_child(&mut bytes, &reply("résumé\n".into(), "value")).unwrap();
        for split in 1..bytes.len() {
            let mut reader = FrameReader::default();
            let mut received = Vec::new();
            for mut part in [&bytes[..split], &bytes[split..]] {
                while !part.is_empty() {
                    let mut available = (&mut part).chain(Pending);
                    match reader.try_read_child(&mut available) {
                        Ok(Some(message)) => write_child(&mut received, &message).unwrap(),
                        Ok(None) => {}
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => panic!("split {split} failed with {e}"),
                    }
                }
            }
            assert_eq!(received, bytes, "split {split}");
        }
    }

    #[test]
    fn frame_reader_rejects_bad_lengths_before_allocating_the_payload() {
        for size in [0, MAX_FRAME_BYTES + 1, 6 + MAX_HEADER_BYTES + BODY_CHUNK_BYTES] {
            let mut frame = FrameReader::default();
            let mut bytes = (size as u32).to_be_bytes().to_vec();
            if size > 0 && size <= MAX_FRAME_BYTES {
                bytes.push(0xff);
            }
            assert!(frame.try_read_child(&mut bytes.as_slice()).is_err());
            assert!(frame.payload.is_empty());
        }
    }

    #[test]
    fn worker_writes_use_the_binary_transport_and_obey_the_chunk_limit() {
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into(), };
        let bytes = vec![0xff; BODY_CHUNK_BYTES];
        let message = |bytes| ChildMessage::Resource {
            capability: capability.clone(),
            sequence: 3,
            handle: 7,
            request: ResourceRequest::Write,
            bytes,
        };
        let message_at_limit = message(bytes.clone());
        let mut frame = Vec::new();
        write_child(&mut frame, &message_at_limit).unwrap();
        assert_eq!(frame[4], 0xff);
        assert_eq!(&frame[frame.len() - bytes.len()..], bytes);
        assert!(read_parent(&mut Cursor::new(&frame)).is_err());
        let ChildMessage::Resource {
            capability: received,
            sequence: 3,
            handle: 7,
            request: ResourceRequest::Write,
            bytes: received_bytes,
        } = read_child(&mut Cursor::new(frame)).unwrap() else { panic!("unexpected message");
        };
        assert_eq!(received, capability);
        assert_eq!(received_bytes, bytes);
        assert!(read_child(&mut Cursor::new(encode(&message_at_limit).unwrap())).is_err());
        assert!(write_child(&mut Vec::new(), &message(vec![0; BODY_CHUNK_BYTES + 1])).is_err());
    }

    #[test]
    fn operation_budget_counts_json_escaping_and_all_fields() {
        let single = serde_json::json!({"name":"orders.update","input":{"note":"\0".repeat(100_000)}});
        assert!(operation_fits("action", &single));
        let multiple = serde_json::json!({"name":"orders.update","input":{"first":"\0".repeat(100_000),"second":"\0".repeat(100_000)}});
        assert!(!operation_fits("action", &multiple));
        let too_large = serde_json::json!({"value":"x".repeat(MAX_OPERATION_BYTES)});
        assert!(!operation_fits("action", &too_large));
    }
}
