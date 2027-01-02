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

pub const ABI: &str = "konae-functions-ipc/8";
// Keep InitPrepared readable by IPC/7 until the runner has checked the ABI.
pub const INTERRUPT_FD_ENV: &str = "KONAE_INTERNAL_FUNCTIONS_INTERRUPT_FD";
pub const STRICT_WORKER_BOOTSTRAP: [u8; 4] = *b"KFS1";
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_REPLY_HEADER_BYTES: usize = 128 * 1024;
const WARM_RECEIVE_BYTES: usize = 64 * 1024;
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
    !name.is_empty()
        && name.len() <= 64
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
    operation.len() <= 128 && serde_json::to_vec(args).is_ok_and(|bytes| bytes.len() <= MAX_OPERATION_BYTES)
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
            response_bytes: 2 * 1024 * 1024,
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
            && self.response_bytes <= 2 * 1024 * 1024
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
        #[serde(skip)]
        arrived: Option<BodyChunk>,
    },
    Spin {
        capability: Capability,
    },
    OperationResult {
        capability: Capability,
        sequence: u64,
        result: Result<Value, String>,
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
            Self::OperationResult { capability, .. }
            | Self::BodyChunk { capability, .. }
            | Self::ResourceChunk { capability, .. } => Some(capability),
            _ => None,
        }
    }

    pub fn operation_result(self, expected: &Capability, sequence: u64) -> Option<Result<Value, String>> {
        match self {
            Self::OperationResult { capability, sequence: received, result }
                if &capability == expected && received == sequence =>
            {
                Some(result)
            }
            _ => None,
        }
    }

    pub fn body_reply(self, expected: &Capability, sequence: u64, maximum: usize) -> Option<(usize, BodyChunk)> {
        match self {
            Self::BodyChunk { capability, sequence: received, body_len, bytes, done }
                if &capability == expected && received == sequence && bytes.len() <= maximum =>
            {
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
            Self::ResourceChunk { capability, sequence: received, handle: received_handle, bytes, done, .. }
                if &capability == expected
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
    input: &mut impl Read,
    replies: &SyncSender<ParentMessage>,
    mut command: impl FnMut(ParentMessage) -> bool,
    mut interrupt: impl FnMut(&Capability, WorkerInterrupt),
) {
    while let Ok(message) = read_parent(input) {
        let delivered = match &message {
            ParentMessage::OperationResult { capability, result, .. } => {
                if matches!(result, Err(code) if code == "cancelled" || code == "deadline_exceeded") {
                    interrupt(capability, WorkerInterrupt::OperationInterrupted);
                }
                replies.try_send(message).is_ok()
            }
            ParentMessage::BodyChunk { .. } | ParentMessage::ResourceChunk { .. } => replies.try_send(message).is_ok(),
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
                let code =
                    refusal.unwrap_or_else(|| worker_error.map_or(fallback, crate::WorkerError::code).to_owned());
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
    let mut frame = Vec::with_capacity(512);
    frame.extend_from_slice(&[0; 4]);
    serde_json::to_writer(&mut frame, message).map_err(io::Error::other)?;
    let length = frame.len() - 4;
    if length == 0 || length > MAX_FRAME_BYTES {
        return Err(io::Error::other("frame_too_large"));
    }
    frame[..4].copy_from_slice(&(length as u32).to_be_bytes());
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InvokeHeader<Text, Owner, Call> {
    capability: Owner,
    function: Text,
    input: Call,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_done: Option<bool>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyHeader<Owner, Headers> {
    capability: Owner,
    status: u16,
    headers: Headers,
}

const CHUNK_MARKER: u8 = 0xff;
const INVOKE_MARKER: u8 = 0xfe;
const REPLY_MARKER: u8 = 0xfd;
const ENVELOPE_PREFIX_BYTES: usize = 5;

pub fn encode_parent(message: &ParentMessage) -> io::Result<Vec<u8>> {
    let (kind, capability, sequence, handle, body_len, bytes, done) = match message {
        ParentMessage::Invoke { capability, function, input, arrived } => {
            let header =
                InvokeHeader { capability, function, input, body_done: arrived.as_ref().map(|chunk| chunk.done) };
            let bytes = arrived.as_ref().map_or(&[][..], |chunk| &chunk.bytes);
            if bytes.len() > BODY_CHUNK_BYTES {
                return Err(io::Error::other("frame_too_large"));
            }
            return seal(INVOKE_MARKER, &header, bytes);
        }
        ParentMessage::BodyChunk { capability, sequence, body_len, bytes, done } => {
            (BinaryKind::BodyChunk, capability, sequence, None, body_len, bytes, done)
        }
        ParentMessage::ResourceChunk { capability, sequence, handle, body_len, bytes, done } => {
            (BinaryKind::ResourceChunk, capability, sequence, Some(*handle), body_len, bytes, done)
        }
        _ => return encode(message),
    };
    encode_binary(
        BinaryHeader { kind, capability, sequence: *sequence, handle, body_len: *body_len, done: Some(*done) },
        bytes,
    )
}

fn encode_binary(header: BinaryHeader<&Capability>, bytes: &[u8]) -> io::Result<Vec<u8>> {
    if bytes.len() > BODY_CHUNK_BYTES || header.body_len != bytes.len() {
        return Err(io::Error::other("frame_too_large"));
    }
    let frame = seal(CHUNK_MARKER, &header, bytes)?;
    if frame.len() > 4 + ENVELOPE_PREFIX_BYTES + MAX_HEADER_BYTES + bytes.len() {
        return Err(io::Error::other("frame_too_large"));
    }
    Ok(frame)
}

fn seal(marker: u8, header: &impl Serialize, payload: &[u8]) -> io::Result<Vec<u8>> {
    const HEADER_START: usize = 4 + ENVELOPE_PREFIX_BYTES;
    let mut frame = Vec::with_capacity(HEADER_START + 512 + payload.len());
    frame.extend_from_slice(&[0, 0, 0, 0, marker, 0, 0, 0, 0]);
    serde_json::to_writer(&mut frame, header).map_err(io::Error::other)?;
    let header_len = (frame.len() - HEADER_START) as u32;
    frame.extend_from_slice(payload);
    let length = frame.len() - 4;
    if length > MAX_FRAME_BYTES {
        return Err(io::Error::other("frame_too_large"));
    }
    frame[..4].copy_from_slice(&(length as u32).to_be_bytes());
    frame[5..HEADER_START].copy_from_slice(&header_len.to_be_bytes());
    Ok(frame)
}

fn open<Header: serde::de::DeserializeOwned>(mut frame: Vec<u8>, header_limit: usize) -> io::Result<(Header, Vec<u8>)> {
    let length = frame.get(1..ENVELOPE_PREFIX_BYTES).ok_or_else(invalid_binary_frame)?;
    let header_len = u32::from_be_bytes(length.try_into().unwrap()) as usize;
    if !(1..=header_limit).contains(&header_len) || ENVELOPE_PREFIX_BYTES + header_len > frame.len() {
        return Err(invalid_binary_frame());
    }
    let payload = frame.split_off(ENVELOPE_PREFIX_BYTES + header_len);
    let header = serde_json::from_slice(&frame[ENVELOPE_PREFIX_BYTES..]).map_err(io::Error::other)?;
    Ok((header, payload))
}
fn frame_length(prefix: [u8; 4]) -> io::Result<usize> {
    let len = u32::from_be_bytes(prefix) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(io::Error::other("invalid_frame_length"));
    }
    Ok(len)
}
fn check_marker(marker: u8, len: usize) -> io::Result<()> {
    if marker == CHUNK_MARKER && len > ENVELOPE_PREFIX_BYTES + MAX_HEADER_BYTES + BODY_CHUNK_BYTES {
        return Err(invalid_binary_frame());
    }
    Ok(())
}
/// Takes the first frame from bytes that arrive in pieces. `None` until all of it is there.
pub(crate) fn take_frame(received: &mut Vec<u8>) -> io::Result<Option<Vec<u8>>> {
    let Some((prefix, rest)) = received.split_first_chunk() else { return Ok(None) };
    let len = frame_length(*prefix)?;
    if let Some(marker) = rest.first() {
        check_marker(*marker, len)?;
    }
    if rest.len() < len {
        return Ok(None);
    }
    let frame = rest[..len].to_vec();
    received.drain(..4 + len);
    received.shrink_to(WARM_RECEIVE_BYTES);
    Ok(Some(frame))
}
fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut prefix = [0; 4];
    reader.read_exact(&mut prefix)?;
    let mut marker = [0];
    let len = frame_length(prefix)?;
    reader.read_exact(&mut marker)?;
    check_marker(marker[0], len)?;
    let mut bytes = vec![0; len];
    bytes[0] = marker[0];
    reader.read_exact(&mut bytes[1..])?;
    Ok(bytes)
}

pub fn read<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> io::Result<T> {
    let bytes = read_frame(reader)?;
    if bytes.first() == Some(&CHUNK_MARKER) {
        return Err(io::Error::other("binary_parent_frame"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
pub fn read_parent<R: Read>(reader: &mut R) -> io::Result<ParentMessage> {
    let frame = read_frame(reader)?;
    if frame.first() == Some(&INVOKE_MARKER) {
        return decode_invoke(frame);
    }
    decode_message(
        frame,
        |message| matches!(message, ParentMessage::ResourceChunk { .. } | ParentMessage::Invoke { .. }),
        |header, bytes| match (header.kind, header.handle, header.done) {
            (BinaryKind::BodyChunk, None, Some(done)) => Some(ParentMessage::BodyChunk {
                capability: header.capability,
                sequence: header.sequence,
                body_len: header.body_len,
                bytes,
                done,
            }),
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

fn decode_invoke(frame: Vec<u8>) -> io::Result<ParentMessage> {
    let (header, bytes): (InvokeHeader<String, Capability, Input>, _) = open(frame, MAX_FRAME_BYTES)?;
    let arrived = match header.body_done {
        Some(done) if bytes.len() <= BODY_CHUNK_BYTES && (done || !bytes.is_empty()) => Some(BodyChunk { bytes, done }),
        None if bytes.is_empty() => None,
        _ => return Err(invalid_binary_frame()),
    };
    Ok(ParentMessage::Invoke { capability: header.capability, function: header.function, input: header.input, arrived })
}

fn decode_reply(frame: Vec<u8>) -> io::Result<ChildMessage> {
    let (header, body): (ReplyHeader<Capability, Vec<(String, String)>>, _) = open(frame, MAX_REPLY_HEADER_BYTES)?;
    Ok(ChildMessage::Reply {
        capability: header.capability,
        output: Output {
            status: header.status,
            headers: header.headers,
            body: String::from_utf8(body).map_err(|_| invalid_binary_frame())?,
        },
    })
}

fn decode_message<Message: serde::de::DeserializeOwned>(
    frame: Vec<u8>,
    binary_only: impl FnOnce(&Message) -> bool,
    from_binary: impl FnOnce(BinaryHeader<Capability>, Vec<u8>) -> Option<Message>,
) -> io::Result<Message> {
    if frame.first() == Some(&CHUNK_MARKER) {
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

fn decode_binary(frame: Vec<u8>) -> io::Result<(BinaryHeader<Capability>, Vec<u8>)> {
    let (header, bytes): (BinaryHeader<Capability>, _) = open(frame, MAX_HEADER_BYTES)?;
    if header.body_len != bytes.len() || bytes.len() > BODY_CHUNK_BYTES {
        return Err(invalid_binary_frame());
    }
    Ok((header, bytes))
}

pub fn read_child(reader: &mut impl Read) -> io::Result<ChildMessage> {
    decode_child(read_frame(reader)?)
}

pub(crate) fn decode_child(frame: Vec<u8>) -> io::Result<ChildMessage> {
    if frame.first() == Some(&REPLY_MARKER) {
        return decode_reply(frame);
    }
    decode_message(
        frame,
        |message| {
            matches!(
                message,
                ChildMessage::Resource { request: ResourceRequest::Write, .. } | ChildMessage::Reply { .. }
            )
        },
        |header, bytes| match (header.kind, header.handle, header.done) {
            (BinaryKind::ResourceWrite, Some(handle), None) if !bytes.is_empty() => Some(ChildMessage::Resource {
                capability: header.capability,
                sequence: header.sequence,
                handle,
                request: ResourceRequest::Write,
                bytes,
            }),
            _ => None,
        },
    )
}

pub fn write_child(writer: &mut impl Write, message: &ChildMessage) -> io::Result<()> {
    writer.write_all(&encode_child(message)?)?;
    writer.flush()
}

pub fn encode_child(message: &ChildMessage) -> io::Result<Vec<u8>> {
    match message {
        ChildMessage::Reply { capability, output } => {
            let header = ReplyHeader { capability, status: output.status, headers: &output.headers };
            seal(REPLY_MARKER, &header, output.body.as_bytes())
        }
        ChildMessage::Resource { capability, sequence, handle, request: ResourceRequest::Write, bytes } => {
            if bytes.is_empty() {
                return Err(invalid_binary_frame());
            }
            let header = BinaryHeader {
                kind: BinaryKind::ResourceWrite,
                capability,
                sequence: *sequence,
                handle: Some(*handle),
                body_len: bytes.len(),
                done: None,
            };
            encode_binary(header, bytes)
        }
        _ => encode(message),
    }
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
    fn frames_that_arrive_in_pieces_come_out_whole() {
        let mut stream = Vec::new();
        for body in ["one", "two!"] {
            stream.extend((body.len() as u32).to_be_bytes());
            stream.extend(body.as_bytes());
        }
        let (mut received, mut frames) = (Vec::new(), Vec::new());
        for byte in stream {
            received.push(byte);
            frames.extend(take_frame(&mut received).unwrap());
        }
        assert_eq!(frames, [b"one".to_vec(), b"two!".to_vec()]);
        assert!(received.is_empty());
        for refused in [vec![0, 0, 0, 0], vec![0xff; 5], [&(1u32 << 20).to_be_bytes()[..], &[0xff]].concat()] {
            assert!(take_frame(&mut refused.clone()).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_large_frame_leaves_a_small_receive_buffer() {
        let body = vec![b' '; 1024 * 1024];
        let mut received = [&(body.len() as u32).to_be_bytes()[..], &body, b"next"].concat();
        assert_eq!(take_frame(&mut received).unwrap().unwrap(), body);
        assert_eq!(received, b"next");
        assert!(received.capacity() <= WARM_RECEIVE_BYTES, "{} bytes kept", received.capacity());
    }

    #[test]
    fn a_reply_header_is_bounded_apart_from_its_body() {
        let reply = |value: String| {
            encode_child(&ChildMessage::Reply {
                capability: Capability { generation: "worker-1".into(), request: 1, token: "token".into() },
                output: Output {
                    status: 200,
                    headers: vec![("x-value".into(), value)],
                    body: "x".repeat(MAX_REPLY_HEADER_BYTES),
                },
            })
            .unwrap()
        };
        assert!(read_child(&mut Cursor::new(reply("\u{1}".repeat(MAX_HEADER_BYTES)))).is_ok());
        assert!(read_child(&mut Cursor::new(reply("x".repeat(MAX_REPLY_HEADER_BYTES)))).is_err());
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
            capability: Capability { generation: "generation".into(), request: 1, token: "token".into() },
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
            arrived: None,
        };
        let decoded = read_parent(&mut Cursor::new(encode_parent(&invoke).unwrap())).unwrap();
        let ParentMessage::Invoke { input, .. } = &decoded else {
            panic!("unexpected message");
        };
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
    fn requests_and_replies_carry_their_bodies_outside_the_json_header() {
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into() };
        let invoke = |arrived| ParentMessage::Invoke {
            capability: capability.clone(),
            function: "orders".into(),
            input: Input {
                url: "http://example.test/\"\n".into(),
                method: "POST".into(),
                headers: vec![("accept".into(), "text/plain".into())],
                body: vec![],
                body_len: 0,
                actor: "alice".into(),
                operations: Vec::new(),
            },
            arrived,
        };
        let raw = vec![0, b'\n', 0xff, b'"'];
        for (bytes, done) in [(raw.clone(), true), (raw.clone(), false), (Vec::new(), true)] {
            let frame = encode_parent(&invoke(Some(BodyChunk { bytes: bytes.clone(), done }))).unwrap();
            assert!(frame.ends_with(&bytes));
            let ParentMessage::Invoke { input, arrived: Some(chunk), .. } =
                read_parent(&mut Cursor::new(frame)).unwrap()
            else {
                panic!("expected a body");
            };
            assert_eq!((chunk.bytes, chunk.done, input.url.as_str()), (bytes, done, "http://example.test/\"\n"));
        }
        assert!(encode_parent(&invoke(Some(BodyChunk { bytes: vec![0; BODY_CHUNK_BYTES + 1], done: true }))).is_err());
        assert!(
            read_parent(&mut Cursor::new(
                encode_parent(&invoke(Some(BodyChunk { bytes: vec![], done: false }))).unwrap()
            ))
            .is_err()
        );
        assert!(read_parent(&mut Cursor::new(encode(&invoke(None)).unwrap())).is_err());

        let mut unannounced = encode_parent(&invoke(None)).unwrap();
        unannounced.push(1);
        let length = (unannounced.len() - 4) as u32;
        unannounced[..4].copy_from_slice(&length.to_be_bytes());
        assert!(read_parent(&mut Cursor::new(unannounced)).is_err());

        let body = "line\n\"quoted\" 🦊";
        let reply = ChildMessage::Reply {
            capability: capability.clone(),
            output: Output {
                status: 201,
                headers: vec![("content-type".into(), "text/plain".into())],
                body: body.into(),
            },
        };
        let mut frame = encode_child(&reply).unwrap();
        assert!(frame.ends_with(body.as_bytes()));
        let ChildMessage::Reply { capability: received, output } = read_child(&mut Cursor::new(&frame)).unwrap() else {
            panic!("expected a reply");
        };
        assert_eq!((received, output.status, output.body.as_str()), (capability, 201, body));
        *frame.last_mut().unwrap() = 0xff;
        assert!(read_child(&mut Cursor::new(frame)).is_err());
        assert!(read_child(&mut Cursor::new(encode(&reply).unwrap())).is_err());
    }

    #[test]
    fn worker_routes_replies_and_interrupts_before_accepting_more_commands() {
        let capability = Capability { generation: "g".into(), request: 1, token: "t".into() };
        let messages = [
            ParentMessage::Spin { capability: capability.clone() },
            ParentMessage::OperationResult {
                capability: capability.clone(),
                sequence: 1,
                result: Err("deadline_exceeded".into()),
            },
            ParentMessage::Cancel { capability: capability.clone() },
            ParentMessage::BodyChunk {
                capability: capability.clone(),
                sequence: 2,
                body_len: 1,
                bytes: vec![42],
                done: false,
            },
            ParentMessage::Init {
                abi: ABI.into(),
                bundles: BTreeMap::new(),
                generation: "g".into(),
                limits: WorkerLimits::default(),
            },
            ParentMessage::Spin { capability: capability.clone() },
        ];
        let bytes: Vec<u8> = messages.iter().flat_map(|message| encode_parent(message).unwrap()).collect();
        let (replies, read_reply) = std::sync::mpsc::sync_channel(2);
        let events = std::cell::RefCell::new(Vec::new());
        dispatch_worker_messages(
            &mut Cursor::new(bytes),
            &replies,
            |command| {
                assert!(matches!(command, ParentMessage::Spin { .. }));
                events.borrow_mut().push("spin");
                true
            },
            |received, reason| {
                assert_eq!(received, &capability);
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
        assert_eq!(
            read_reply.try_recv().unwrap().operation_result(&capability, 1),
            Some(Err("deadline_exceeded".into()))
        );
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
        let capability = Capability { generation: "worker-1".into(), request: 2, token: "request-2".into() };
        let message = ParentMessage::OperationResult {
            capability: capability.clone(),
            sequence: 3,
            result: Err("idempotency_conflict".into()),
        };
        let decoded: ParentMessage = read(&mut Cursor::new(encode(&message).unwrap())).unwrap();
        match decoded {
            ParentMessage::OperationResult { capability: actual, sequence, result } => {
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
            capability: Capability { generation: "worker-1".into(), request: 1, token: "token".into() },
            sequence: 1,
            body_len: BODY_CHUNK_BYTES,
            bytes: vec![0xff; BODY_CHUNK_BYTES],
            done: false,
        };
        let frame = encode_parent(&message).unwrap();
        assert_eq!(frame[4], 0xff);
        let decoded = read_parent(&mut Cursor::new(frame)).unwrap();
        match decoded {
            ParentMessage::BodyChunk { body_len, bytes, .. } => {
                assert_eq!(body_len, BODY_CHUNK_BYTES);
                assert_eq!(bytes, vec![0xff; BODY_CHUNK_BYTES]);
            }
            _ => panic!("unexpected message"),
        }
        let malformed = encode_parent(&ParentMessage::BodyChunk {
            capability: Capability { generation: "worker-1".into(), request: 1, token: "token".into() },
            sequence: 1,
            body_len: 1,
            bytes: vec![0],
            done: false,
        })
        .unwrap();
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
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into() };
        let message = ParentMessage::BodyChunk {
            capability: capability.clone(),
            sequence: 4,
            body_len: 3,
            bytes: vec![1, 2, 3],
            done: true,
        };
        let decoded = read_parent(&mut Cursor::new(encode_parent(&message).unwrap())).unwrap();
        let ParentMessage::BodyChunk { sequence, bytes, done, .. } = decoded else {
            panic!("unexpected message");
        };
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
            })
            .is_err()
        );
    }

    #[test]
    fn resource_final_chunk_carries_bytes_and_handle_in_a_binary_frame() {
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into() };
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
        let ParentMessage::ResourceChunk { capability: received, sequence, handle, body_len, bytes, done } = decoded
        else {
            panic!("unexpected message");
        };
        assert_eq!((received, sequence, handle, body_len), (capability, 2, 7, 3));
        assert_eq!(bytes, [0, 0xff, 0x80]);
        assert!(done);
        assert!(read_parent(&mut Cursor::new(encode(&message).unwrap())).is_err());
    }

    #[test]
    fn worker_writes_use_the_binary_transport_and_obey_the_chunk_limit() {
        let capability = Capability { generation: "worker-1".into(), request: 1, token: "token".into() };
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
        } = read_child(&mut Cursor::new(frame)).unwrap()
        else {
            panic!("unexpected message");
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
