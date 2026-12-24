//! The functions that the realm calls. They act for the request that runs now.
use crate::{engine::Memory, ipc::{Cancelled, Ipc}};
use konae_functions_executor::{
    protocol::{self, BODY_CHUNK_BYTES, Capability, ChildMessage, ParentMessage, ResourceRequest, WorkerLimits},
    webcrypto::{self, CryptoError, Keys},
};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::{
    cell::RefCell,
    sync::{Arc, LazyLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use url::{Position, Url, quirks};
use v8::{FunctionCallbackArguments as Args, Local, PinScope as Scope, ReturnValue as Out};

pub struct Request {
    ipc: &'static Ipc,
    capability: Capability,
    capability_json: String,
    operation_limit: u64,
    response_limit: usize,
    operations: u64,
    body_reads: u64,
    resources: u64,
    keys: Keys,
    pub response: Vec<u8>,
    pub failure: Option<(String, Option<String>)>,
}

thread_local!(static REQUEST: RefCell<Option<Request>> = const { RefCell::new(None) });
static ORIGIN: LazyLock<Instant> = LazyLock::new(Instant::now);

pub fn begin(ipc: &'static Ipc, capability: Capability, limits: &WorkerLimits) {
    LazyLock::force(&ORIGIN);
    REQUEST.set(Some(Request {
        ipc,
        capability_json: serde_json::to_string(&capability).unwrap(),
        capability,
        operation_limit: limits.operation_limit as u64,
        response_limit: limits.response_bytes,
        operations: 0,
        body_reads: 0,
        resources: 0,
        keys: Keys::default(),
        response: Vec::new(),
        failure: None,
    }));
}

pub fn end() -> Request {
    REQUEST.take().expect("a request is active")
}

/// Whether the Kernel has already acted on this request, so that running its script again could repeat an effect.
pub fn acted() -> bool {
    REQUEST.with_borrow(|request| request.as_ref().is_some_and(|request| request.operations + request.body_reads + request.resources > 0))
}

pub fn fail(code: &str, detail: Option<String>) {
    with(|request| request.fail(code, detail));
}

fn with<T>(run: impl FnOnce(&mut Request) -> T) -> T {
    REQUEST.with_borrow_mut(|request| run(request.as_mut().expect("a request is active")))
}

/// Why a host function gives no value. `Stopped` means that the script is about to be terminated.
enum Refusal {
    Stopped,
    Error(String),
}

impl From<Cancelled> for Refusal {
    fn from(_: Cancelled) -> Self {
        Self::Stopped
    }
}

#[derive(Deserialize)]
struct OperationReply<'a> {
    kind: &'a str,
    capability: Capability,
    sequence: u64,
    #[serde(borrow)]
    result: &'a RawValue,
}

impl Request {
    fn fail(&mut self, code: &str, detail: Option<String>) {
        self.failure.get_or_insert_with(|| (code.to_owned(), detail));
    }

    fn protocol_error(&mut self) -> Refusal {
        self.fail("worker_protocol_error", None);
        Refusal::Error("worker_protocol_error".into())
    }

    /// Returns `{"Ok":value}` or `{"Err":code}` as the Kernel wrote it.
    fn call(&mut self, operation: &str, args: &str) -> Result<String, Refusal> {
        self.operations += 1;
        if self.operations > self.operation_limit {
            self.fail("operation_limit", None);
        }
        if operation.len() > 128 || args.len() > protocol::MAX_OPERATION_BYTES {
            self.fail("operation_too_large", None);
        }
        if let Some((code, _)) = &self.failure {
            return Ok(serde_json::json!({ "Err": code }).to_string());
        }
        // `JSON.stringify` writes a lone surrogate as an escape that the Kernel's parser refuses.
        if args.contains("\\u") && serde_json::from_str::<Value>(args).is_err() {
            return Err(Refusal::Error("The action input is not valid Unicode.".into()));
        }
        let (capability, sequence) = (&self.capability_json, self.operations);
        let name = serde_json::to_string(operation).unwrap();
        let mut frame = Vec::with_capacity(args.len() + capability.len() + name.len() + 96);
        frame.extend_from_slice(&[0; 4]);
        for part in [
            r#"{"kind":"Operation","capability":"#, capability, r#","sequence":"#, &sequence.to_string(),
            r#","operation":"#, &name, r#","args":"#, args, "}",
        ] {
            frame.extend_from_slice(part.as_bytes());
        }
        let length = (frame.len() - 4) as u32;
        frame[..4].copy_from_slice(&length.to_be_bytes());
        self.ipc.write(&frame);
        let reply = self.ipc.answer()?;
        let result = match serde_json::from_slice::<OperationReply>(&reply) {
            Ok(reply) if reply.kind == "OperationResult" && reply.capability == self.capability && reply.sequence == sequence => {
                reply.result.get().to_owned()
            }
            _ => return Err(self.protocol_error()),
        };
        if !result.starts_with(r#"{"Ok":"#) {
            let Ok(Err(code)) = serde_json::from_str::<Result<Value, String>>(&result) else {
                return Err(self.protocol_error());
            };
            self.fail(&code, None);
            if code == "cancelled" || code == "deadline_exceeded" {
                self.ipc.cancel();
                return Err(Refusal::Stopped);
            }
        }
        Ok(result)
    }

    fn exchange(&mut self, message: &ChildMessage) -> Result<ParentMessage, Refusal> {
        self.ipc.send(message).map_err(|_| self.protocol_error())?;
        let frame = self.ipc.answer()?;
        protocol::decode_parent(frame).map_err(|_| self.protocol_error())
    }

    fn body(&mut self) -> Result<protocol::BodyChunk, Refusal> {
        self.body_reads += 1;
        let (capability, sequence) = (self.capability.clone(), self.body_reads);
        self.exchange(&ChildMessage::BodyRead { capability, sequence, maximum: BODY_CHUNK_BYTES })?
            .body_reply(&self.capability, sequence, BODY_CHUNK_BYTES)
            .filter(|(length, chunk)| *length == chunk.bytes.len() && (chunk.done || *length > 0))
            .map(|(_, chunk)| chunk)
            .ok_or_else(|| self.protocol_error())
    }

    fn resource(&mut self, handle: u32, request: ResourceRequest, bytes: Vec<u8>) -> Result<protocol::BodyChunk, Refusal> {
        if let Some((code, _)) = &self.failure {
            return Err(Refusal::Error(code.clone()));
        }
        self.resources += 1;
        let (capability, sequence) = (self.capability.clone(), self.resources);
        self.exchange(&ChildMessage::Resource { capability, sequence, handle, request, bytes })?
            .resource_reply(&self.capability, sequence, handle, request)
            .ok_or_else(|| self.protocol_error())
    }
}

fn text(scope: &mut Scope, args: &Args, index: i32) -> String {
    args.get(index).to_rust_string_lossy(scope)
}

fn string<'s>(scope: &mut Scope<'s, '_>, bytes: &[u8]) -> Option<Local<'s, v8::String>> {
    if bytes.is_ascii() {
        v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal)
    } else {
        v8::String::new_from_utf8(scope, bytes, v8::NewStringType::Normal)
    }
}

fn bytes(value: Local<v8::Value>) -> Vec<u8> {
    let Ok(view) = Local::<v8::ArrayBufferView>::try_from(value) else { return Vec::new() };
    let mut bytes = vec![0; view.byte_length()];
    view.copy_contents(&mut bytes);
    bytes
}

/// `None` after it threw, when the bytes do not fit in the memory of the worker.
fn array<'s>(scope: &mut Scope<'s, '_>, bytes: &[u8]) -> Option<Local<'s, v8::Uint8Array>> {
    let buffer = if bytes.is_empty() {
        v8::ArrayBuffer::new(scope, 0)
    } else {
        let memory = scope.get_slot::<Arc<Memory>>().unwrap().clone();
        let store = memory.buffer(bytes).or_else(|| {
            scope.low_memory_notification();
            memory.buffer(bytes)
        });
        let Some(store) = store else {
            let message = string(scope, b"Array buffer allocation failed").unwrap();
            let error = v8::Exception::range_error(scope, message);
            scope.throw_exception(error);
            return None;
        };
        v8::ArrayBuffer::with_backing_store(scope, &store)
    };
    v8::Uint8Array::new(scope, buffer, 0, bytes.len())
}

fn throw_error(scope: &mut Scope, message: &str) {
    let message = string(scope, message.as_bytes()).unwrap();
    let error = v8::Exception::error(scope, message);
    scope.throw_exception(error);
}

fn throw_type_error(scope: &mut Scope, message: &str) {
    let message = string(scope, message.as_bytes()).unwrap();
    let error = v8::Exception::type_error(scope, message);
    scope.throw_exception(error);
}

fn answer<T>(scope: &mut Scope, result: Result<T, Refusal>) -> Option<T> {
    match result {
        Ok(value) => return Some(value),
        Err(Refusal::Stopped) => throw_error(scope, "cancelled"),
        Err(Refusal::Error(message)) => throw_error(scope, &message),
    }
    None
}

pub fn call(scope: &mut Scope, args: Args, mut out: Out) {
    let input = text(scope, &args, 0);
    let result = with(|request| request.call("action", &input));
    if let Some(reply) = answer(scope, result) {
        out.set(string(scope, reply.as_bytes()).unwrap().into());
    }
}

pub fn operation(scope: &mut Scope, args: Args, mut out: Out) {
    let (name, input) = (text(scope, &args, 0), text(scope, &args, 1));
    let result = with(|request| request.call(&name, &input));
    if let Some(reply) = answer(scope, result) {
        out.set(string(scope, reply.as_bytes()).unwrap().into());
    }
}

fn chunk(scope: &mut Scope, result: Result<protocol::BodyChunk, Refusal>, mut out: Out) {
    if let Some(chunk) = answer(scope, result) {
        let Some(bytes) = array(scope, &chunk.bytes) else { return };
        let done = v8::Boolean::new(scope, chunk.done);
        out.set(v8::Array::new_with_elements(scope, &[bytes.into(), done.into()]).into());
    }
}

pub fn body_read(scope: &mut Scope, _: Args, out: Out) {
    let result = with(Request::body);
    chunk(scope, result, out);
}

pub fn resource_read(scope: &mut Scope, args: Args, out: Out) {
    let handle = args.get(0).uint32_value(scope).unwrap_or(0);
    let result = with(|request| request.resource(handle, ResourceRequest::Read { maximum: BODY_CHUNK_BYTES }, Vec::new()));
    chunk(scope, result, out);
}

pub fn resource_close(scope: &mut Scope, args: Args, _: Out) {
    let handle = args.get(0).uint32_value(scope).unwrap_or(0);
    let result = with(|request| request.resource(handle, ResourceRequest::Close, Vec::new()));
    answer(scope, result);
}

pub fn resource_write(scope: &mut Scope, args: Args, _: Out) {
    let handle = args.get(0).uint32_value(scope).unwrap_or(0);
    let bytes = bytes(args.get(1));
    let result = with(|request| {
        if bytes.is_empty() || bytes.len() > BODY_CHUNK_BYTES {
            return Err(request.protocol_error());
        }
        request.resource(handle, ResourceRequest::Write, bytes)
    });
    answer(scope, result);
}

pub fn response_chunk(_: &mut Scope, args: Args, mut out: Out) {
    let Ok(view) = Local::<v8::ArrayBufferView>::try_from(args.get(0)) else { return out.set_bool(false) };
    out.set_bool(with(|request| {
        let start = request.response.len();
        let end = start + view.byte_length();
        if end > request.response_limit {
            request.fail("response_too_large", None);
            return false;
        }
        request.response.resize(end, 0);
        view.copy_contents(&mut request.response[start..]);
        true
    }));
}

pub fn failure(scope: &mut Scope, args: Args, _: Out) {
    let code = text(scope, &args, 0);
    let detail = args.get(1).is_string().then(|| text(scope, &args, 1));
    fail(&code, detail);
}

pub fn now_ms(_: &mut Scope, _: Args, mut out: Out) {
    out.set_double(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |time| time.as_millis() as f64));
}

pub fn monotonic_ms(_: &mut Scope, _: Args, mut out: Out) {
    out.set_double(ORIGIN.elapsed().as_micros() as f64 / 1000.0);
}

pub fn random_seed(scope: &mut Scope, _: Args, mut out: Out) {
    match webcrypto::random_bytes(8) {
        Ok(seed) => out.set(v8::BigInt::new_from_u64(scope, u64::from_le_bytes(seed.try_into().unwrap())).into()),
        Err(_) => throw_error(scope, "no entropy"),
    }
}

pub fn encode(scope: &mut Scope, args: Args, mut out: Out) {
    let text = text(scope, &args, 0);
    if let Some(bytes) = array(scope, text.as_bytes()) {
        out.set(bytes.into());
    }
}

pub fn encode_into(scope: &mut Scope, args: Args, mut out: Out) {
    let Ok(view) = Local::<v8::Uint8Array>::try_from(args.get(1)) else {
        return throw_type_error(scope, "Expected a Uint8Array");
    };
    let (text, room) = (text(scope, &args, 0), view.byte_length());
    let mut written = 0;
    let mut read = 0;
    for character in text.chars() {
        if written + character.len_utf8() > room {
            break;
        }
        written += character.len_utf8();
        read += character.len_utf16();
    }
    if written > 0 {
        let buffer = view.buffer(scope).unwrap();
        let start = unsafe { buffer.data().unwrap().as_ptr().cast::<u8>().add(view.byte_offset()) };
        unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), start, written) };
    }
    let (read, written) = (v8::Number::new(scope, read as f64), v8::Number::new(scope, written as f64));
    out.set(v8::Array::new_with_elements(scope, &[read.into(), written.into()]).into());
}

pub fn decode(scope: &mut Scope, args: Args, mut out: Out) {
    let bytes = bytes(args.get(0));
    let (fatal, keep_mark) = (args.get(1).is_true(), args.get(2).is_true());
    let content = if keep_mark { &bytes[..] } else { bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes) };
    if fatal && std::str::from_utf8(content).is_err() {
        return throw_type_error(scope, "Invalid UTF-8");
    }
    match string(scope, content) {
        Some(text) => out.set(text.into()),
        None => throw_error(scope, "The text is too long."),
    }
}

fn set_url(scope: &mut Scope, url: &Url, offsets: Local<v8::Value>, mut out: Out) {
    use Position::*;
    let offsets = Local::<v8::Uint32Array>::try_from(offsets).unwrap();
    let positions = [
        AfterScheme, BeforeUsername, AfterUsername, BeforePassword, AfterPassword, BeforeHost, AfterHost, BeforePort, AfterPort,
        BeforePath, AfterPath, AfterQuery,
    ];
    let data = offsets.buffer(scope).unwrap().data().unwrap().cast::<u32>();
    for (index, position) in positions.into_iter().enumerate() {
        unsafe { data.add(index).write(url[..position].len() as u32) };
    }
    out.set(string(scope, url.as_str().as_bytes()).unwrap().into());
}

pub fn parse_url(scope: &mut Scope, args: Args, out: Out) {
    let input = text(scope, &args, 0);
    let url = if args.get(1).is_undefined() {
        Url::parse(&input)
    } else {
        let base = text(scope, &args, 1);
        Url::parse(&base).and_then(|base| base.join(&input))
    };
    if let Ok(url) = url {
        set_url(scope, &url, args.get(2), out);
    }
}

pub fn set_url_part(scope: &mut Scope, args: Args, out: Out) {
    let (part, value) = (text(scope, &args, 1), text(scope, &args, 2));
    let Ok(mut url) = Url::parse(&text(scope, &args, 0)) else { return };
    // The standard ignores a value that a part cannot take.
    let _ = match part.as_str() {
        "protocol" => quirks::set_protocol(&mut url, &value),
        "username" => quirks::set_username(&mut url, &value),
        "password" => quirks::set_password(&mut url, &value),
        "host" => quirks::set_host(&mut url, &value),
        "hostname" => quirks::set_hostname(&mut url, &value),
        "port" => quirks::set_port(&mut url, &value),
        "pathname" => Ok(quirks::set_pathname(&mut url, &value)),
        "search" => Ok(quirks::set_search(&mut url, &value)),
        _ => Ok(quirks::set_hash(&mut url, &value)),
    };
    set_url(scope, &url, args.get(3), out);
}

pub fn percent_decode(scope: &mut Scope, args: Args, mut out: Out) {
    let text = text(scope, &args, 0);
    let mut decoded = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = |byte: u8| (byte as char).to_digit(16);
        rest = match (first, tail) {
            (b'%', [high, low, after @ ..]) if hex(*high).is_some() && hex(*low).is_some() => {
                decoded.push((hex(*high).unwrap() * 16 + hex(*low).unwrap()) as u8);
                after
            }
            _ => {
                decoded.push(*first);
                tail
            }
        };
    }
    out.set(string(scope, &decoded).unwrap().into());
}

struct Cloning(RefCell<Option<String>>);

impl v8::ValueSerializerImpl for Cloning {
    fn throw_data_clone_error<'s>(&self, scope: &mut Scope<'s, '_>, message: Local<'s, v8::String>) {
        *self.0.borrow_mut() = Some(message.to_rust_string_lossy(scope));
        let error = v8::Exception::error(scope, message);
        scope.throw_exception(error);
    }
}

struct Restoring;
impl v8::ValueDeserializerImpl for Restoring {}

/// Returns `[copy]` or `[undefined, refusal]`. A getter that throws while V8 reads the value throws through.
pub fn clone_value(scope: &mut Scope, args: Args, mut out: Out) {
    use v8::{ValueDeserializerHelper, ValueSerializerHelper};
    let context = scope.get_current_context();
    let transfer = Local::<v8::Array>::try_from(args.get(1)).unwrap();
    let mut buffers = Vec::new();
    let mut refusal = None;
    for index in 0..transfer.length() {
        match transfer.get_index(scope, index).map(Local::<v8::ArrayBuffer>::try_from) {
            Some(Ok(buffer)) if buffer.is_detachable() && !buffer.was_detached() => buffers.push(buffer),
            _ => refusal = Some("Value not transferable".to_owned()),
        }
    }
    let mut copy = None;
    if refusal.is_none() {
        v8::tc_scope!(let scope, scope);
        let serializer = v8::ValueSerializer::new(scope, Box::new(Cloning(RefCell::new(None))));
        serializer.write_header();
        for (index, buffer) in buffers.iter().enumerate() {
            serializer.transfer_array_buffer(index as u32, *buffer);
        }
        if serializer.write_value(context, args.get(0)) == Some(true) {
            let data = serializer.release();
            let deserializer = v8::ValueDeserializer::new(scope, Box::new(Restoring), &data);
            for (index, buffer) in buffers.iter().enumerate() {
                let moved = v8::ArrayBuffer::with_backing_store(scope, &buffer.get_backing_store());
                buffer.detach(None);
                deserializer.transfer_array_buffer(index as u32, moved);
            }
            if deserializer.read_header(context) == Some(true) {
                copy = deserializer.read_value(context);
            }
        }
        if copy.is_none() {
            refusal = Some(scope.message().map_or("The value could not be cloned".into(), |message| {
                message.get(scope).to_rust_string_lossy(scope)
            }));
            scope.reset();
        }
    }
    let undefined = v8::undefined(scope).into();
    let refusal = refusal.map_or(undefined, |text| string(scope, text.as_bytes()).unwrap().into());
    out.set(v8::Array::new_with_elements(scope, &[copy.unwrap_or(undefined), refusal]).into());
}

fn throw_crypto(scope: &mut Scope, code: CryptoError) {
    let message = v8::String::new(scope, "Web Crypto operation failed.").unwrap();
    let error = v8::Exception::error(scope, message);
    let key = v8::String::new(scope, "payload").unwrap();
    let code = v8::String::new(scope, code).unwrap();
    error.cast::<v8::Object>().set(scope, key.into(), code.into());
    scope.throw_exception(error);
}

fn crypto_bytes(scope: &mut Scope, result: Result<Vec<u8>, CryptoError>, mut out: Out) {
    match result {
        Ok(bytes) => {
            if let Some(bytes) = array(scope, &bytes) {
                out.set(bytes.into());
            }
        }
        Err(code) => throw_crypto(scope, code),
    }
}

pub fn digest(scope: &mut Scope, args: Args, out: Out) {
    let result = webcrypto::digest(&text(scope, &args, 0), &bytes(args.get(1)));
    crypto_bytes(scope, result, out);
}

pub fn random_bytes(scope: &mut Scope, args: Args, out: Out) {
    let result = webcrypto::random_bytes(args.get(0).uint32_value(scope).unwrap_or(0));
    crypto_bytes(scope, result, out);
}

pub fn import_key(scope: &mut Scope, args: Args, mut out: Out) {
    let (options, material) = (text(scope, &args, 0), bytes(args.get(1)));
    match with(|request| request.keys.import(&options, material)) {
        Ok(record) => out.set(string(scope, record.as_bytes()).unwrap().into()),
        Err(code) => throw_crypto(scope, code),
    }
}

pub fn export_key(scope: &mut Scope, args: Args, out: Out) {
    let (id, format) = (args.get(0).uint32_value(scope).unwrap_or(0), text(scope, &args, 1));
    let result = with(|request| request.keys.export(id, &format));
    crypto_bytes(scope, result, out);
}

pub fn sign(scope: &mut Scope, args: Args, out: Out) {
    let (id, algorithm, hash) = (args.get(0).uint32_value(scope).unwrap_or(0), text(scope, &args, 1), text(scope, &args, 2));
    let salt = args.get(3).uint32_value(scope).unwrap_or(0);
    let data = bytes(args.get(4));
    let result = with(|request| request.keys.sign(id, &algorithm, &hash, salt, &data));
    crypto_bytes(scope, result, out);
}

pub fn verify(scope: &mut Scope, args: Args, mut out: Out) {
    let (id, algorithm, hash) = (args.get(0).uint32_value(scope).unwrap_or(0), text(scope, &args, 1), text(scope, &args, 2));
    let salt = args.get(3).uint32_value(scope).unwrap_or(0);
    let (data, signature) = (bytes(args.get(4)), bytes(args.get(5)));
    match with(|request| request.keys.verify(id, &algorithm, &hash, salt, &data, &signature)) {
        Ok(valid) => out.set_bool(valid),
        Err(code) => throw_crypto(scope, code),
    }
}

macro_rules! references {
    ($($name:ident),*) => {
        pub fn references() -> Vec<v8::ExternalReference> {
            use v8::MapFnTo;
            vec![$(v8::ExternalReference { function: $name.map_fn_to() }),*]
        }
    };
}
host_functions!(references);
