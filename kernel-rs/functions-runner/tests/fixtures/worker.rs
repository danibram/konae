pub const HANDLER_THROW: &str = "export function handle(request) { if (new URL(request.url).pathname === '/throw') throw new Error('handler exploded'); return new Response('warm'); }";

pub const NAMED_BUNDLES: &[(&str, &str)] = &[
    (
        "orders",
        "export function handle() { return new Response('orders'); }",
    ),
    (
        "users",
        "export function handle() { return new Response('users'); }",
    ),
];

pub fn webcrypto_vectors() -> String {
    include_str!("webcrypto.js").replace(
        "__FIXTURE_KEYS__",
        include_str!("../../../../spikes/node-compat/test-jwks.json"),
    )
}

pub const HELD_BYTES: usize = 32 << 20;

pub fn holds_memory(held: &str) -> String {
    format!(
        "export function handle(request) {{ if (new URL(request.url).pathname === '/hold') globalThis.held = {held}; return new Response(String(globalThis.held?.length ?? 0)); }}"
    )
}

pub fn resident_kib(pid: u32) -> usize {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap()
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
