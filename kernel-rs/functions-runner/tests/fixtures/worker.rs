pub const HANDLER_THROW: &str = "export function handle(request) { if (new URL(request.url).pathname === '/throw') throw new Error('handler exploded'); return new Response('warm'); }";

pub const NAMED_BUNDLES: &[(&str, &str)] = &[
    ("orders", "export function handle() { return new Response('orders'); }"),
    ("users", "export function handle() { return new Response('users'); }"),
];

pub fn webcrypto_vectors() -> String {
    include_str!("webcrypto.js")
        .replace("__FIXTURE_KEYS__", include_str!("../../../../spikes/node-compat/test-jwks.json"))
}

pub const HELD_BYTES: usize = 32 << 20;

pub fn holds_memory(held: &str) -> String {
    format!(
        "export function handle(request) {{ if (new URL(request.url).pathname === '/hold') globalThis.held = {held}; return new Response(String(globalThis.held?.length ?? 0)); }}"
    )
}

#[cfg(target_os = "macos")]
pub fn resident_kib(pid: u32) -> usize {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // Sample the worker directly so measuring an invocation doesn't spawn another process.
    let result = unsafe { libc::proc_pid_rusage(pid as libc::pid_t, libc::RUSAGE_INFO_V4, usage.as_mut_ptr().cast()) };
    assert_eq!(result, 0, "worker RSS: {}", std::io::Error::last_os_error());
    unsafe { usage.assume_init().ri_resident_size as usize / 1024 }
}

#[cfg(not(target_os = "macos"))]
pub fn resident_kib(pid: u32) -> usize {
    let output = std::process::Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output().unwrap();
    String::from_utf8_lossy(&output.stdout).trim().parse().unwrap()
}

pub fn resident_kib_within(pid: u32, limit_kib: usize) -> usize {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    loop {
        let kib = resident_kib(pid);
        if kib <= limit_kib || std::time::Instant::now() >= deadline {
            return kib;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub const MODULE_CLIENTS: &str = include_str!("module_clients.js");
pub const MODULE_SAVE: &str = include_str!("module_save.js");

struct EmptyBody;
impl konae_functions_executor::RequestBody for EmptyBody {
    fn read_chunk(&self, _: usize) -> Result<konae_functions_executor::RequestBodyChunk, String> {
        Ok(konae_functions_executor::RequestBodyChunk::new(Vec::new(), true))
    }

    fn complete(&self) -> bool {
        true
    }
}

pub fn verify_module_clients(
    worker: &mut konae_functions_executor::Worker,
    mut input: konae_functions_executor::Input,
    timeout: std::time::Duration,
) {
    use konae_functions_executor::{
        Budget, InvocationResources, RequestBodyChunk, error_detail,
        protocol::{BODY_CHUNK_BYTES, FILES_OPEN},
    };
    use serde_json::{Value, json};
    use std::{cell::RefCell, sync::Arc};

    #[derive(Default)]
    struct Resources {
        reads: RefCell<Vec<u32>>,
        closes: RefCell<Vec<u32>>,
    }
    impl InvocationResources for Resources {
        fn read(&self, handle: u32, maximum: usize) -> Result<RequestBodyChunk, String> {
            assert_eq!(handle, 7);
            assert_eq!(maximum, BODY_CHUNK_BYTES);
            let mut reads = self.reads.borrow_mut();
            reads.push(handle);
            Ok(match reads.len() {
                1 => RequestBodyChunk::new(vec![0, 0xff], false),
                2 => RequestBodyChunk::new(vec![0x80], true),
                _ => panic!("read past EOF"),
            })
        }
        fn close(&self, handle: u32) {
            self.closes.borrow_mut().push(handle);
        }
    }

    let resources = Resources::default();
    input.operations.push(FILES_OPEN.into());
    let reply = worker
        .invoke_with_resources(
            "orders",
            input,
            Arc::new(EmptyBody),
            &resources,
            &Budget::new(timeout),
            &mut |operation, args| {
                if operation == "action" {
                    assert_eq!(
                        args,
                        json!({"name": "verify", "input": {
                            "id": "read", "name": "file.bin", "type": "application/octet-stream",
                            "size": 3, "bytes": [0, 0xff, 0x80],
                        }})
                    );
                    assert_eq!(&*resources.closes.borrow(), &[7, 8]);
                    return Ok(json!({"verified": true}));
                }
                assert_eq!(operation, FILES_OPEN);
                let id = args["id"].as_str().unwrap();
                let handle = match id {
                    "missing" => return Ok(Value::Null),
                    "read" => 7,
                    "cancel" => 8,
                    "drop" => 9,
                    _ => panic!("unexpected file id"),
                };
                Ok(json!({"handle": handle, "id": id, "name": "file.bin",
                "type": "application/octet-stream", "size": 3}))
            },
        )
        .unwrap_or_else(|error| panic!("{error:#}; detail={:?}", error_detail(&error)));
    assert_eq!(serde_json::from_str::<Value>(&reply.body).unwrap(), json!({"verified": true}));
    assert_eq!(&*resources.reads.borrow(), &[7, 7]);
    assert_eq!(&*resources.closes.borrow(), &[7, 8, 9]);
}

pub fn verify_module_save(
    worker: &mut konae_functions_executor::Worker,
    mut input: konae_functions_executor::Input,
    timeout: std::time::Duration,
) {
    use konae_functions_executor::{
        Budget, InvocationResources, RequestBodyChunk, error_detail,
        protocol::{BODY_CHUNK_BYTES, DOCUMENTS_RENDER, FILES_SAVE, FILES_SAVE_BEGIN, FILES_SAVE_FINISH, OCR_SCAN},
    };
    use serde_json::{Value, json};
    use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

    #[derive(Default)]
    struct Resources {
        staged: RefCell<BTreeMap<u32, Vec<u8>>>,
        closed: RefCell<Vec<u32>>,
    }
    impl InvocationResources for Resources {
        fn read(&self, handle: u32, _: usize) -> Result<RequestBodyChunk, String> {
            assert_eq!(handle, 5);
            Ok(RequestBodyChunk::new(b"%PDF".to_vec(), true))
        }

        fn write(&self, handle: u32, bytes: &[u8]) -> Result<(), String> {
            assert!((1..=BODY_CHUNK_BYTES).contains(&bytes.len()));
            self.staged.borrow_mut().get_mut(&handle).unwrap().extend_from_slice(bytes);
            Ok(())
        }

        fn close(&self, handle: u32) {
            if handle != 5 {
                self.staged.borrow_mut().remove(&handle).unwrap();
            }
            self.closed.borrow_mut().push(handle);
        }
    }

    let resources = Resources::default();
    let mut next = 0;
    input.method = "POST".into();
    input.operations = vec![FILES_SAVE.into(), OCR_SCAN.into(), DOCUMENTS_RENDER.into()];
    let reply = worker
        .invoke_with_resources(
            "orders",
            input,
            Arc::new(EmptyBody),
            &resources,
            &Budget::new(timeout),
            &mut |operation, args| match operation {
                FILES_SAVE_BEGIN => {
                    if args["name"] == "text" {
                        assert_eq!(
                            args,
                            json!({"name":"text", "idempotencyKey":"text-key",
                            "type":"text/plain", "folder":"notes", "visibility":"private",
                            "to":"reports", "input":{"period":"2026-12"}})
                        );
                    }
                    next += 1;
                    resources.staged.borrow_mut().insert(next, Vec::new());
                    Ok(json!({"handle": next}))
                }
                FILES_SAVE_FINISH => {
                    let handle = args["handle"].as_u64().unwrap() as u32;
                    let staged = resources.staged.borrow();
                    let bytes = &staged[&handle];
                    match handle {
                        1 => assert_eq!(bytes, format!("{}𐍈!", "x".repeat(21844)).as_bytes()),
                        2 => {
                            assert_eq!(bytes.len(), BODY_CHUNK_BYTES + 2);
                            assert_eq!(bytes[0], 0xff);
                            assert_eq!(bytes[bytes.len() - 1], 0x80);
                        }
                        3 => assert_eq!(bytes, &[0, 0xff, 0x80]),
                        _ => panic!("An invalid stream must not be published"),
                    }
                    Ok(json!({"id": format!("saved-{handle}")}))
                }
                OCR_SCAN if args["id"] == "missing" => {
                    assert_eq!(args, json!({"id": "missing"}));
                    Ok(Value::Null)
                }
                OCR_SCAN => {
                    assert_eq!(args, json!({"id": "saved-1", "language": "eng"}));
                    assert!(resources.staged.borrow().is_empty());
                    Ok(json!("words"))
                }
                DOCUMENTS_RENDER => {
                    assert_eq!(
                        args,
                        json!({"template":"statement", "snapshot":{"total":17},
                        "name":"statement.pdf", "resources":{"logo":"saved-1"}})
                    );
                    Ok(json!({"handle":5, "id":"render-1", "name":"statement.pdf",
                        "type":"application/pdf", "size":4}))
                }
                _ => panic!("unexpected operation {operation}"),
            },
        )
        .unwrap_or_else(|error| panic!("{error:#}; detail={:?}", error_detail(&error)));
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({"scan":"words","missing":null,"pdf":"%PDF"})
    );
    assert_eq!(&*resources.closed.borrow(), &[1, 2, 3, 4, 5]);
}
