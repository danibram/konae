use crate::{
    InvocationResources, RequestBodyChunk,
    protocol::{BODY_CHUNK_BYTES, RESOURCE_BYTE_LIMIT, RESOURCE_HANDLE_LIMIT, ResourceRequest},
};
use serde_json::Value;
use std::collections::BTreeMap;

const MESSAGE_LIMIT: u64 = 16_384;

enum Handle {
    Reader { remaining: u64 },
    Writer,
    Closed,
}

#[derive(Default)]
struct TransferBudget {
    bytes: usize,
    messages: u64,
}

impl TransferBudget {
    fn charge_message(&mut self) -> Result<(), String> {
        if self.messages >= MESSAGE_LIMIT {
            return Err("resource_message_limit".into());
        }
        self.messages += 1;
        Ok(())
    }

    fn remaining(&self) -> usize {
        RESOURCE_BYTE_LIMIT - self.bytes
    }
}

pub(super) struct Streams<'a> {
    provider: Option<&'a dyn InvocationResources>,
    handles: BTreeMap<u32, Handle>,
    open: usize,
    reads: TransferBudget,
    writes: TransferBudget,
    sequence: u64,
}

impl<'a> Streams<'a> {
    pub fn new(provider: Option<&'a dyn InvocationResources>) -> Self {
        Self {
            provider,
            handles: BTreeMap::new(),
            open: 0,
            reads: TransferBudget::default(),
            writes: TransferBudget::default(),
            sequence: 0,
        }
    }

    pub fn opened(&mut self, value: &Value) -> Result<(), String> {
        let handle = self.register(value, Handle::Reader { remaining: 0 })?;
        let size = value["size"].as_u64().ok_or("worker_protocol_error")?;
        if ["id", "name", "type"]
            .iter()
            .any(|key| !value[*key].is_string())
        {
            return Err("worker_protocol_error".into());
        }
        self.handles
            .insert(handle, Handle::Reader { remaining: size });
        Ok(())
    }

    pub fn began(&mut self, value: &Value) -> Result<(), String> {
        self.register(value, Handle::Writer)?;
        Ok(())
    }

    fn register(&mut self, value: &Value, entry: Handle) -> Result<u32, String> {
        let handle = payload_handle(value)?;
        if self.handles.contains_key(&handle) {
            return Err("worker_protocol_error".into());
        }
        self.handles.insert(handle, entry);
        self.open += 1;
        if self.open > RESOURCE_HANDLE_LIMIT {
            return Err("resource_handle_limit".into());
        }
        Ok(handle)
    }

    pub fn writer(&self, args: &Value) -> Result<u32, String> {
        let handle = payload_handle(args)?;
        if !matches!(self.handles.get(&handle), Some(Handle::Writer)) {
            return Err("worker_protocol_error".into());
        }
        Ok(handle)
    }

    pub fn finished(&mut self, handle: u32) {
        if let Some(provider) = self.provider {
            self.close(handle, provider);
        }
    }

    pub fn exchange(
        &mut self,
        sequence: u64,
        handle: u32,
        request: ResourceRequest,
        bytes: &[u8],
    ) -> Result<RequestBodyChunk, String> {
        if sequence != self.sequence + 1 {
            return Err("worker_protocol_error".into());
        }
        self.sequence = sequence;
        let provider = self.provider.ok_or("worker_protocol_error")?;
        match (request, self.handles.get_mut(&handle)) {
            (ResourceRequest::Read { maximum }, Some(Handle::Reader { remaining })) => {
                if maximum == 0 || maximum > BODY_CHUNK_BYTES {
                    return Err("worker_protocol_error".into());
                }
                self.reads.charge_message()?;
                let budget = self.reads.remaining();
                if budget == 0 && *remaining != 0 {
                    return Err("resource_byte_limit".into());
                }
                let capacity = maximum.min(budget.max(1));
                let chunk = provider.read(handle, capacity)?;
                if chunk.bytes.len() > capacity
                    || chunk.bytes.len() as u64 > *remaining
                    || (!chunk.done && chunk.bytes.is_empty())
                {
                    return Err("resource_invalid_chunk".into());
                }
                *remaining -= chunk.bytes.len() as u64;
                self.reads.bytes += chunk.bytes.len();
                if chunk.done {
                    if *remaining != 0 {
                        return Err("resource_invalid_chunk".into());
                    }
                    self.close(handle, provider);
                }
                Ok(chunk)
            }
            (ResourceRequest::Write, Some(Handle::Writer)) => {
                if bytes.is_empty() || bytes.len() > BODY_CHUNK_BYTES {
                    return Err("worker_protocol_error".into());
                }
                self.writes.charge_message()?;
                if bytes.len() > self.writes.remaining() {
                    return Err("resource_byte_limit".into());
                }
                provider.write(handle, bytes)?;
                self.writes.bytes += bytes.len();
                Ok(RequestBodyChunk::new(Vec::new(), true))
            }
            (ResourceRequest::Close, Some(Handle::Reader { .. } | Handle::Writer)) => {
                self.close(handle, provider);
                Ok(RequestBodyChunk::new(Vec::new(), true))
            }
            _ => Err("worker_protocol_error".into()),
        }
    }

    fn close(&mut self, handle: u32, provider: &dyn InvocationResources) {
        provider.close(handle);
        self.handles.insert(handle, Handle::Closed);
        self.open -= 1;
    }
}

fn payload_handle(value: &Value) -> Result<u32, String> {
    value["handle"]
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .ok_or_else(|| "worker_protocol_error".into())
}

impl Drop for Streams<'_> {
    fn drop(&mut self) {
        if let Some(provider) = self.provider {
            for (&handle, entry) in &self.handles {
                if !matches!(entry, Handle::Closed) {
                    provider.close(handle);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Provider {
        closed: RefCell<Vec<u32>>,
        capacity: Cell<usize>,
        writes: RefCell<Vec<(u32, Vec<u8>)>>,
    }

    impl InvocationResources for Provider {
        fn read(&self, _handle: u32, maximum: usize) -> Result<RequestBodyChunk, String> {
            self.capacity.set(maximum);
            Ok(RequestBodyChunk::new(vec![0xff; maximum], true))
        }

        fn close(&self, handle: u32) {
            self.closed.borrow_mut().push(handle);
        }

        fn write(&self, handle: u32, bytes: &[u8]) -> Result<(), String> {
            self.writes.borrow_mut().push((handle, bytes.to_vec()));
            Ok(())
        }
    }

    fn opened(handle: u32, size: usize) -> Value {
        json!({"handle": handle, "id": "test", "name": "test.bin", "type": "application/octet-stream", "size": size})
    }

    #[test]
    fn closes_once_at_eof_cancel_or_invocation_end() {
        let provider = Provider::default();
        let mut streams = Streams::new(Some(&provider));
        streams.opened(&opened(1, 3)).unwrap();
        streams.opened(&opened(2, 1)).unwrap();
        streams.opened(&opened(3, 10)).unwrap();
        let read = ResourceRequest::Read { maximum: 3 };
        assert_eq!(
            streams.exchange(1, 4, read, &[]).err().as_deref(),
            Some("worker_protocol_error")
        );
        let chunk = streams.exchange(2, 1, read, &[]).unwrap();
        assert!(chunk.done);
        assert_eq!(chunk.bytes, [0xff; 3]);
        streams.exchange(3, 2, ResourceRequest::Close, &[]).unwrap();
        assert_eq!(
            streams.opened(&opened(1, 3)).unwrap_err(),
            "worker_protocol_error"
        );
        assert_eq!(&*provider.closed.borrow(), &[1, 2]);
        drop(streams);
        assert_eq!(&*provider.closed.borrow(), &[1, 2, 3]);
    }

    #[test]
    fn bounds_resource_reads_independently_of_operation_count() {
        let provider = Provider::default();
        let mut streams = Streams::new(Some(&provider));
        streams.reads.bytes = RESOURCE_BYTE_LIMIT - 1;
        streams.opened(&opened(1, 1)).unwrap();
        let read = ResourceRequest::Read {
            maximum: BODY_CHUNK_BYTES,
        };
        streams.exchange(1, 1, read, &[]).unwrap();
        assert_eq!(provider.capacity.get(), 1);
        streams.opened(&opened(2, 1)).unwrap();
        assert_eq!(
            streams.exchange(2, 2, read, &[]).err().as_deref(),
            Some("resource_byte_limit")
        );
        streams.reads.messages = MESSAGE_LIMIT;
        assert_eq!(
            streams.exchange(3, 2, read, &[]).err().as_deref(),
            Some("resource_message_limit"),
        );
    }

    #[test]
    fn writes_only_to_live_writers_and_counts_write_bytes_separately() {
        let provider = Provider::default();
        let mut streams = Streams::new(Some(&provider));
        streams.reads.bytes = RESOURCE_BYTE_LIMIT;
        streams.reads.messages = MESSAGE_LIMIT;
        streams.writes.bytes = RESOURCE_BYTE_LIMIT - 2;
        streams.opened(&opened(1, 3)).unwrap();
        let writer = json!({"handle": 2});
        streams.began(&writer).unwrap();
        streams.began(&json!({"handle": 3})).unwrap();
        assert_eq!(streams.writer(&writer).unwrap(), 2);
        let write = ResourceRequest::Write;
        assert_eq!(
            streams.exchange(1, 1, write, &[3]).err().as_deref(),
            Some("worker_protocol_error"),
        );
        let ack = streams.exchange(2, 2, write, &[0, 0xff]).unwrap();
        assert!(ack.done && ack.bytes.is_empty());
        assert_eq!(
            streams.exchange(3, 2, write, &[3]).err().as_deref(),
            Some("resource_byte_limit"),
        );
        streams.finished(2);
        assert!(streams.writer(&writer).is_err());
        assert_eq!(&*provider.writes.borrow(), &[(2, vec![0, 0xff])]);
        drop(streams);
        assert_eq!(&*provider.closed.borrow(), &[2, 1, 3]);
    }
}
