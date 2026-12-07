#[allow(dead_code)]
#[path = "../kernel-rs/kernel/src/actions/sql.rs"]
mod sql;

const HEADER: usize = size_of::<u32>();
type TokenRecord = [u32; 5];

#[unsafe(no_mangle)]
pub extern "C" fn allocate(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len + HEADER].into_boxed_slice()).cast()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn release(ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len + HEADER)) });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check(ptr: *mut u8, len: usize) -> usize {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    let Some(reason) = sql::editor_query_reason(source) else {
        return 0;
    };
    unsafe { ptr.cast::<u32>().write_unaligned(reason.as_ptr() as u32) };
    reason.len()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn scan(ptr: *mut u8, len: usize) -> usize {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    let records: Box<[TokenRecord]> = sql::sql_tokens(source)
        .into_iter()
        .map(|token| {
            [
                token.kind as u32,
                token.depth as u32,
                token.start as u32,
                token.end as u32,
                token.body_end as u32,
            ]
        })
        .collect();
    let count = records.len();
    let records = Box::into_raw(records);
    unsafe { ptr.cast::<u32>().write_unaligned(records.cast::<TokenRecord>() as u32) };
    count
}

#[unsafe(no_mangle)]
unsafe extern "C" fn release_tokens(ptr: *mut TokenRecord, count: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, count)) });
}
