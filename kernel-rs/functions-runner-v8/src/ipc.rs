//! Frames between the Kernel and this worker. The JavaScript thread reads the input, except while a
//! script runs for long. Then the watcher reads, so that a cancellation can stop the script.
use konae_functions_executor::protocol::{self, Capability, ChildMessage, ParentMessage};
use std::{
    fs::File,
    io::{self, BufReader, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    thread::{self, Thread},
    time::Duration,
};

const TICK: Duration = Duration::from_millis(5);
const QUIET_TICKS: u32 = 100;

struct Input {
    pipe: BufReader<File>,
    /// A frame that the watcher read and that belongs to the JavaScript thread.
    early: Option<Vec<u8>>,
    active: Option<(Capability, v8::IsolateHandle)>,
}

pub struct Ipc {
    input: Mutex<Input>,
    /// The request whose script runs now, or 0.
    running: AtomicU64,
    cancelled: AtomicBool,
    watcher: OnceLock<Thread>,
    parked: AtomicBool,
}

pub struct Cancelled;

impl Input {
    fn readable(&self, wait: Duration) -> bool {
        if self.early.is_some() || !self.pipe.buffer().is_empty() {
            return true;
        }
        let mut poll = libc::pollfd { fd: self.pipe.get_ref().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let milliseconds = wait.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
        (unsafe { libc::poll(&mut poll, 1, milliseconds) }) > 0
    }

    /// The next frame that is not a cancellation, or `Cancelled` when it stops the active request.
    fn frame(&mut self) -> Result<Vec<u8>, Cancelled> {
        loop {
            let frame = self.early.take().unwrap_or_else(|| {
                // The Kernel closed the pipe or broke the protocol, so this worker has no more work.
                protocol::read_frame(&mut self.pipe).unwrap_or_else(|_| std::process::exit(70))
            });
            if !frame.starts_with(br#"{"kind":"Cancel""#) {
                return Ok(frame);
            }
            let Ok(ParentMessage::Cancel { capability }) = protocol::decode_parent(frame) else { std::process::exit(70) };
            if self.active.as_ref().is_some_and(|(active, _)| *active == capability) {
                return Err(Cancelled);
            }
        }
    }
}

impl Ipc {
    pub fn open() -> &'static Self {
        Box::leak(Box::new(Self {
            input: Mutex::new(Input {
                pipe: BufReader::with_capacity(64 * 1024, unsafe { File::from_raw_fd(0) }),
                early: None,
                active: None,
            }),
            running: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            watcher: OnceLock::new(),
            parked: AtomicBool::new(false),
        }))
    }

    fn input(&self) -> MutexGuard<'_, Input> {
        self.input.lock().unwrap()
    }

    pub fn read_exact(&self, bytes: &mut [u8]) -> io::Result<()> {
        self.input().pipe.read_exact(bytes)
    }

    pub fn read(&self) -> io::Result<ParentMessage> {
        match self.input().frame() {
            Ok(frame) => protocol::decode_parent(frame),
            Err(Cancelled) => unreachable!("no request is active"),
        }
    }

    pub fn idle_for(&self, wait: Duration) -> bool {
        !self.input().readable(wait)
    }

    pub fn write(&self, frame: &[u8]) {
        let mut output = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(1) });
        if output.write_all(frame).is_err() {
            std::process::exit(70);
        }
    }

    pub fn send(&self, message: &ChildMessage) -> io::Result<()> {
        let mut frame = Vec::new();
        protocol::write_child(&mut frame, message)?;
        self.write(&frame);
        Ok(())
    }

    pub fn begin(&'static self, capability: &Capability, isolate: v8::IsolateHandle) {
        self.input().active = Some((capability.clone(), isolate));
        self.watcher.get_or_init(|| thread::spawn(|| self.watch()).thread().clone());
        self.resume(capability.request);
    }

    /// Scripts run again. The watcher sleeps for good after a while without them.
    fn resume(&self, request: u64) {
        self.running.store(request, SeqCst);
        if self.parked.load(SeqCst) && self.parked.swap(false, SeqCst) {
            self.watcher.get().unwrap().unpark();
        }
    }

    /// Ends the process with an answer to the request, because its script cannot be stopped.
    pub fn abandon(&self, code: &str) -> ! {
        let capability = self.input().active.take().map(|(capability, _)| capability);
        let _ = self.send(&ChildMessage::Failure { capability, code: code.into(), detail: None });
        unsafe { libc::_exit(70) }
    }

    /// Returns whether the request was cancelled. The isolate can run scripts again afterwards.
    pub fn end(&self) -> bool {
        self.running.store(0, SeqCst);
        if let Some((_, isolate)) = self.input().active.take() {
            isolate.cancel_terminate_execution();
        }
        self.cancelled.swap(false, SeqCst)
    }

    /// Waits for the Kernel's answer while the script is stopped inside a host function.
    pub fn answer(&self) -> Result<Vec<u8>, Cancelled> {
        self.stopped(|input| input.frame())
    }

    pub fn sleep(&self, wait: Duration) -> Result<(), Cancelled> {
        self.stopped(|input| {
            if input.readable(wait) {
                input.frame()?;
                // Only a cancellation may arrive while the script waits for a timer.
                std::process::exit(70);
            }
            Ok(())
        })
    }

    fn stopped<T>(&self, run: impl FnOnce(&mut Input) -> Result<T, Cancelled>) -> Result<T, Cancelled> {
        let request = self.running.swap(0, SeqCst);
        let result = if self.cancelled.load(SeqCst) { Err(Cancelled) } else { run(&mut self.input()) };
        if result.is_err() {
            self.interrupt(&self.input());
        }
        self.resume(request);
        result
    }

    fn interrupt(&self, input: &Input) {
        self.cancelled.store(true, SeqCst);
        if let Some((_, isolate)) = &input.active {
            isolate.terminate_execution();
        }
    }

    pub fn cancel(&self) {
        self.interrupt(&self.input());
    }

    fn watch(&self) {
        let (mut seen, mut quiet) = (0, 0);
        loop {
            if quiet < QUIET_TICKS {
                thread::park_timeout(TICK);
            } else {
                self.parked.store(true, SeqCst);
                if self.running.load(SeqCst) == 0 {
                    thread::park();
                }
                self.parked.store(false, SeqCst);
                quiet = 0;
            }
            let running = self.running.load(SeqCst);
            quiet = if running == seen { quiet + 1 } else { 0 };
            if running != 0 && running == seen {
                quiet = 0;
                let mut input = self.input();
                while self.running.load(SeqCst) == running && input.early.is_none() && input.readable(Duration::ZERO) {
                    match input.frame() {
                        Ok(frame) => input.early = Some(frame),
                        Err(Cancelled) => {
                            self.interrupt(&input);
                            break;
                        }
                    }
                }
            }
            seen = running;
        }
    }
}
