use anyhow::{Result, ensure};
use konae_functions_executor::protocol::{self, FrameReader, ParentMessage};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, ErrorKind},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::FileTypeExt,
    },
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::Duration,
};

// Keep the same cancellation interval while the execution thread waits for host data.
const WAIT: Duration = Duration::from_millis(1);

pub(crate) enum Replies {
    Shared(Receiver<ParentMessage>),
    Direct(RefCell<ReplyPipe>),
}

impl Replies {
    pub(crate) fn open(
        receiver: Receiver<ParentMessage>,
        components: &BTreeMap<String, u32>,
    ) -> Result<Self> {
        let Some(value) = std::env::var_os(protocol::REPLY_FD) else {
            return Ok(Self::Shared(receiver));
        };
        let fd: i32 = value
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid reply descriptor"))?
            .parse()?;
        ensure!(
            fd > 2 && !components.values().any(|&component| component == fd as u32),
            "invalid reply descriptor"
        );
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        ensure!(
            flags >= 0 && flags & (libc::O_ACCMODE | libc::O_NONBLOCK) == libc::O_NONBLOCK,
            "expected a nonblocking, read-only reply descriptor"
        );
        // The supervisor transfers this descriptor once, separately from the components.
        let file = unsafe { File::from_raw_fd(fd) };
        ensure!(
            file.metadata()?.file_type().is_fifo(),
            "expected a reply pipe"
        );
        Ok(Self::Direct(RefCell::new(ReplyPipe {
            reader: BufReader::new(file),
            frame: FrameReader::default(),
        })))
    }

    pub(crate) fn is_direct(&self) -> bool {
        matches!(self, Self::Direct(_))
    }

    pub(crate) fn receive_command(&self) -> io::Result<Option<ParentMessage>> {
        match self {
            Self::Direct(pipe) => pipe.borrow_mut().poll_frame(1000),
            Self::Shared(_) => Err(ErrorKind::InvalidInput.into()),
        }
    }

    pub(crate) fn receive(&self) -> io::Result<Option<ParentMessage>> {
        match self {
            Self::Shared(rx) => match rx.recv_timeout(WAIT) {
                Ok(message) => Ok(Some(message)),
                Err(RecvTimeoutError::Disconnected) => Err(ErrorKind::UnexpectedEof.into()),
                Err(RecvTimeoutError::Timeout) => Ok(None),
            },
            Self::Direct(pipe) => pipe.borrow_mut().receive(),
        }
    }
}

// A late reply may span two invocations. Keep partial bytes with the pipe and check
// the request capability in the bridge before passing a complete reply to Wasm.
pub(crate) struct ReplyPipe {
    reader: BufReader<File>,
    frame: FrameReader,
}

impl ReplyPipe {
    fn receive(&mut self) -> io::Result<Option<ParentMessage>> {
        self.poll_frame(WAIT.as_millis() as i32)
    }

    fn poll_frame(&mut self, timeout_ms: i32) -> io::Result<Option<ParentMessage>> {
        if self.reader.buffer().is_empty() {
            let mut fd = libc::pollfd {
                fd: self.reader.get_ref().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            match unsafe { libc::poll(&mut fd, 1, timeout_ms) } {
                0 => return Ok(None),
                -1 => {
                    let err = io::Error::last_os_error();
                    if err.kind() == ErrorKind::Interrupted {
                        return Ok(None);
                    }
                    return Err(err);
                }
                _ if fd.revents & libc::POLLIN == 0 => return Err(ErrorKind::UnexpectedEof.into()),
                _ => {}
            }
        }
        match self.frame.try_read_json_parent(&mut self.reader) {
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) => {
                Ok(None)
            }
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::fd::OwnedFd};

    fn pipe() -> (ReplyPipe, io::PipeWriter) {
        let (reader, writer) = io::pipe().unwrap();
        let fd = reader.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0
        );
        let file = File::from(OwnedFd::from(reader));
        (
            ReplyPipe {
                reader: BufReader::new(file),
                frame: FrameReader::default(),
            },
            writer,
        )
    }

    fn reply(request: u64) -> Vec<u8> {
        protocol::encode_parent(&ParentMessage::OperationResult {
            capability: protocol::Capability {
                generation: "g".into(),
                request,
                token: request.to_string(),
            },
            sequence: 1,
            result: Ok(serde_json::json!([{"id": request}]).into()),
        })
        .unwrap()
    }

    #[test]
    fn idle_and_partial_reads_yield_to_cancellation_without_losing_bytes() {
        let (mut pipe, mut writer) = pipe();
        assert!(pipe.receive().unwrap().is_none());
        let first = reply(1);
        writer.write_all(&first[..8]).unwrap();
        assert!(pipe.receive().unwrap().is_none());
        writer.write_all(&first[8..]).unwrap();
        writer.write_all(&reply(2)).unwrap();
        drop(writer);
        for id in [1, 2] {
            let msg = pipe.receive().unwrap().unwrap();
            assert_eq!(msg.reply_capability().unwrap().request, id);
        }
        assert!(pipe.receive().is_err());
    }

    #[test]
    fn eof_inside_a_reply_is_fatal() {
        let (mut pipe, mut writer) = pipe();
        writer.write_all(&reply(1)[..6]).unwrap();
        drop(writer);
        assert!(pipe.receive().unwrap().is_none());
        assert!(pipe.receive().is_err());
    }
}
