//! CPU per request of native QuickJS-ng when all its memory lives in one arena.
//! The arena is copied after the app module ran and restored before every request, so each request
//! starts in the exact state the module left. No JavaScript teardown runs.
use rquickjs_sys::*;
use std::{ffi::{CString, c_char, c_int, c_void}, ptr, time::Instant};

const ORIGIN: &str = "http://app.localhost/api/records/public";
const ARENA: usize = 64 << 20;
const PAGE: usize = 4096;
const CLASSES: usize = 32;

/// Allocator state sits at the start of the arena, so restoring the arena also restores the allocator.
#[repr(C)]
struct Heap { end: usize, limit: usize, free: [usize; CLASSES] }

const HEADER: usize = 16;
fn class(size: usize) -> (usize, usize) {
    // Four steps per power of two keeps waste under a quarter and the lookup branch-free.
    let size = size.max(16).next_multiple_of(16);
    let bits = (size - 1).ilog2() as usize;
    if size <= 64 { return (size / 16 - 1, size); }
    let step = 1 << (bits - 1);
    let rounded = size.next_multiple_of(step);
    let class = 4 + (bits - 6) * 2 + (rounded - (1 << bits)) / step - 1;
    (class, rounded)
}
unsafe extern "C" fn alloc(opaque: *mut c_void, size: size_t) -> *mut c_void {
    unsafe {
        let heap = &mut *(opaque as *mut Heap);
        let (class, rounded) = class(size as usize);
        if class < CLASSES && heap.free[class] != 0 {
            let block = heap.free[class];
            heap.free[class] = *(block as *const usize);
            return block as *mut c_void;
        }
        let block = heap.end + HEADER;
        if block + rounded > heap.limit { return ptr::null_mut(); }
        heap.end = block + rounded;
        *((block - HEADER) as *mut usize) = rounded;
        block as *mut c_void
    }
}
unsafe extern "C" fn free(opaque: *mut c_void, block: *mut c_void) {
    unsafe {
        if block.is_null() { return; }
        let heap = &mut *(opaque as *mut Heap);
        let (class, _) = class(*((block as usize - HEADER) as *const usize));
        if class >= CLASSES { return; }
        *(block as *mut usize) = heap.free[class];
        heap.free[class] = block as usize;
    }
}
unsafe extern "C" fn calloc(opaque: *mut c_void, count: size_t, size: size_t) -> *mut c_void {
    unsafe {
        let block = alloc(opaque, count * size);
        if !block.is_null() { ptr::write_bytes(block as *mut u8, 0, (count * size) as usize); }
        block
    }
}
unsafe extern "C" fn realloc(opaque: *mut c_void, block: *mut c_void, size: size_t) -> *mut c_void {
    unsafe {
        if block.is_null() { return alloc(opaque, size); }
        if size == 0 { free(opaque, block); return ptr::null_mut(); }
        let old = usable(block) as usize;
        if size as usize <= old { return block; }
        let next = alloc(opaque, size);
        if !next.is_null() { ptr::copy_nonoverlapping(block as *const u8, next as *mut u8, old); free(opaque, block); }
        next
    }
}
unsafe extern "C" fn usable(block: *const c_void) -> size_t {
    unsafe { if block.is_null() { 0 } else { *((block as usize - HEADER) as *const usize) as size_t } }
}

static mut ROWS: String = String::new();
static mut BODY: Vec<u8> = Vec::new();
const fn value(tag: i64, int: i32) -> JSValue { JSValue { u: JSValueUnion { int32: int }, tag } }
const UNDEFINED: JSValue = value(3, 0);

unsafe fn text(ctx: *mut JSContext, v: JSValue) -> String {
    unsafe {
        let mut length = 0;
        let p = JS_ToCStringLen2(ctx, &mut length, v, false);
        let s = String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, length as usize)).into_owned();
        JS_FreeCString(ctx, p);
        s
    }
}
unsafe fn string(ctx: *mut JSContext, s: &str) -> JSValue { unsafe { JS_NewStringLen(ctx, s.as_ptr() as *const c_char, s.len() as _) } }
unsafe fn bytes<'a>(ctx: *mut JSContext, v: JSValue) -> &'a [u8] {
    unsafe {
        let mut length = 0;
        let p = JS_GetUint8Array(ctx, &mut length, v);
        assert!(!p.is_null());
        std::slice::from_raw_parts(p, length as usize)
    }
}
#[allow(static_mut_refs)]
unsafe extern "C" fn host(ctx: *mut JSContext, _: JSValue, _: c_int, argv: *mut JSValue, magic: c_int) -> JSValue {
    unsafe {
        let arg = |n: usize| *argv.add(n);
        match magic {
            0 => string(ctx, &ROWS),
            1 => { BODY.extend_from_slice(bytes(ctx, arg(0))); value(1, 1) }
            2 => { eprintln!("fail {} {}", text(ctx, arg(0)), text(ctx, arg(1))); UNDEFINED }
            3 => { let s = text(ctx, arg(0)); JS_NewUint8ArrayCopy(ctx, s.as_ptr(), s.len() as _) }
            4 => { let b = bytes(ctx, arg(0)); JS_NewStringLen(ctx, b.as_ptr() as *const c_char, b.len() as _) }
            _ => string(ctx, &text(ctx, arg(0))),
        }
    }
}
unsafe fn fail(ctx: *mut JSContext) -> ! {
    unsafe {
        let error = JS_GetException(ctx);
        let stack = JS_GetPropertyStr(ctx, error, c"stack".as_ptr());
        panic!("{} {}", text(ctx, error), text(ctx, stack))
    }
}
unsafe fn drain(rt: *mut JSRuntime) { unsafe { let mut ctx = ptr::null_mut(); while JS_ExecutePendingJob(rt, &mut ctx) > 0 {} } }

#[allow(static_mut_refs)]
unsafe fn request(rt: *mut JSRuntime, ctx: *mut JSContext, url: &str) {
    unsafe {
        BODY.clear();
        let input = format!(r#"{{"url":"{url}","method":"GET","headers":[["accept","application/json"]],"actor":"","operations":[]}}"#);
        let global = JS_GetGlobalObject(ctx);
        let invoke = JS_GetPropertyStr(ctx, global, c"__invoke".as_ptr());
        let mut argv = [string(ctx, &input)];
        let promise = JS_Call(ctx, invoke, UNDEFINED, 1, argv.as_mut_ptr());
        if promise.tag == 6 { fail(ctx) }
        drain(rt);
        let reply = text(ctx, JS_PromiseResult(ctx, promise));
        assert!(reply.starts_with(r#"{"status":200"#), "{reply}");
    }
}
fn cpu() -> f64 {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    time.tv_sec as f64 * 1e6 + time.tv_nsec as f64 / 1e3
}

#[allow(static_mut_refs)]
fn main() { unsafe {
    let args: Vec<String> = std::env::args().collect();
    let [_, source, mode, count] = &args[..] else { panic!("usage: quickjs-arena-probe BUNDLES fresh|reuse|reset COUNT") };
    let count: usize = count.parse().unwrap();
    ROWS = serde_json::json!({"Ok": (0..20).map(|n| serde_json::json!({
        "id": format!("seed-{n:04}"), "value": format!("app0-00-{n:04}-{}", "a".repeat(96)),
    })).collect::<Vec<_>>()}).to_string();
    let expected = ROWS[6..ROWS.len() - 1].to_owned();

    let base = libc::mmap(ptr::null_mut(), ARENA, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) as usize;
    *(base as *mut Heap) = Heap { end: base + size_of::<Heap>().next_multiple_of(16), limit: base + ARENA, free: [0; CLASSES] };
    let functions = JSMallocFunctions { js_calloc: Some(calloc), js_malloc: Some(alloc), js_free: Some(free), js_realloc: Some(realloc), js_malloc_usable_size: Some(usable) };
    let rt = JS_NewRuntime2(&functions, base as *mut c_void);
    JS_SetMaxStackSize(rt, 512 << 10);
    JS_SetGCThreshold(rt, 8 << 20);
    let ctx = JS_NewContext(rt);
    let global = JS_GetGlobalObject(ctx);
    let bridge = JS_NewObject(ctx);
    for (magic, name) in ["action", "chunk", "fail", "encode", "decode", "href"].iter().enumerate() {
        let name = CString::new(*name).unwrap();
        let function = JS_NewCFunction2(ctx, Some(std::mem::transmute(host as *const c_void)), name.as_ptr(), 2, JSCFunctionEnum_JS_CFUNC_generic_magic, magic as c_int);
        JS_SetPropertyStr(ctx, bridge, name.as_ptr(), function);
    }
    JS_SetPropertyStr(ctx, global, c"__host".as_ptr(), bridge);
    let code = source.split(',').map(|p| std::fs::read_to_string(p).unwrap()).collect::<Vec<_>>().join("\n;\n");
    let length = code.len();
    let code = CString::new(code).unwrap();
    if JS_Eval(ctx, code.as_ptr(), length as _, c"app.js".as_ptr(), 0).tag == 6 { fail(ctx) }
    drain(rt);
    JS_RunGC(rt);

    let used = (*(base as *const Heap)).end - base;
    let image = std::slice::from_raw_parts(base as *const u8, used).to_vec();
    let reset = || ptr::copy_nonoverlapping(image.as_ptr(), base as *mut u8, used);
    if mode == "leaks" {
        for _ in 0..2 { reset(); request(rt, ctx, "http://app.localhost/api/leaks"); println!("{}", String::from_utf8_lossy(&BODY)); }
        return;
    }
    request(rt, ctx, ORIGIN);
    let dirty = (0..used).step_by(PAGE).filter(|&at| {
        let end = (at + PAGE).min(used);
        image[at..end] != *std::slice::from_raw_parts((base + at) as *const u8, end - at)
    }).count();
    let grown = (*(base as *const Heap)).end - base - used;
    reset();
    let run = |n: usize| for _ in 0..n {
        if mode != "reuse" { reset(); }
        if mode == "reset" { continue; }
        request(rt, ctx, ORIGIN);
        assert_eq!(BODY, expected.as_bytes());
    };
    run(count / 5);
    let mut samples: Vec<f64> = (0..5).map(|_| { let start = cpu(); run(count); (cpu() - start) / count as f64 }).collect();
    let wall = Instant::now(); run(count); let wall = wall.elapsed().as_secs_f64() * 1e6 / count as f64;
    samples.sort_by(f64::total_cmp);
    println!("{mode:6} image={:5}KiB dirty={dirty:3}/{} pages grown={}KiB cpu={:6.1}us range={:.0}-{:.0} wall={wall:.1}us", used / 1024, used.div_ceil(PAGE), grown / 1024, samples[2], samples[0], samples[4]);
} }
