#[allow(dead_code)]
#[path = "../kernel-rs/kernel/src/actions/sql.rs"]
mod sql;
#[path = "../kernel-rs/kernel/src/actions/sql_policy.rs"]
mod sql_policy;

const HEADER: usize = size_of::<u32>();
type TokenRecord = [u32; 5];
const STATEMENT_END: TokenRecord = [4, 0, 0, 0, 0];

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
    let Some(reason) = sql::unbounded_query_reason(source) else {
        return 0;
    };
    unsafe { ptr.cast::<u32>().write_unaligned(reason.as_ptr() as u32) };
    reason.len()
}

#[unsafe(no_mangle)]
unsafe extern "C" fn scan(ptr: *mut u8, len: usize, mode: u32) -> usize {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    let tokens = sql::sql_tokens(source);
    let mut records = Vec::with_capacity(tokens.len());
    match mode {
        0 => records.extend(tokens.iter().map(token_record)),
        2 => {
            if let Some(columns) = sql::page_column_tokens(&tokens) {
                records.extend(columns.map(token_record));
                records.push(STATEMENT_END);
            }
        }
        _ => {
            for range in sql_policy::statement_ranges(&tokens) {
                records.extend(tokens[range].iter().map(token_record));
                records.push(STATEMENT_END);
            }
        }
    }
    let count = records.len();
    let records = Box::into_raw(records.into_boxed_slice());
    unsafe { ptr.cast::<u32>().write_unaligned(records.cast::<TokenRecord>() as u32) };
    count
}

fn token_record(token: &sql::SqlTok) -> TokenRecord {
    [
        token.kind as u32,
        token.depth as u32,
        token.start as u32,
        token.end as u32,
        token.body_end as u32,
    ]
}

#[unsafe(no_mangle)]
unsafe extern "C" fn release_tokens(ptr: *mut TokenRecord, count: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, count)) });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_schema(ptr: *mut u8, len: usize) -> usize {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    let Some(refusal) = sql_policy::schema_refusal(source) else {
        return 0;
    };
    unsafe { write_result(ptr, refusal) }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_action(ptr: *mut u8, len: usize, mutation: u32) -> usize {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    let kind = if mutation != 0 { "mutation" } else { "query" };
    match sql_policy::check_statement("", kind, source) {
        Ok(()) => 0,
        Err((code, message)) => unsafe { write_result(ptr, format!("{code}\n{message}")) },
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_transform(ptr: *mut u8, len: usize) -> usize {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    match sql_policy::check_transform_words(source.split('\0').map(str::to_owned).collect()) {
        Ok(()) => 0,
        Err(message) => unsafe { write_result(ptr, message.to_owned()) },
    }
}

unsafe fn write_result(input: *mut u8, result: String) -> usize {
    let result = result.into_bytes().into_boxed_slice();
    let len = result.len();
    let result = Box::into_raw(result);
    unsafe { input.cast::<u32>().write_unaligned(result.cast::<u8>() as u32) };
    len
}

#[unsafe(no_mangle)]
unsafe extern "C" fn release_text(ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}
