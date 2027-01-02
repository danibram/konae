#[allow(dead_code)]
#[path = "../kernel-rs/kernel/src/schedule/grammar.rs"]
mod calendar_syntax;
#[allow(dead_code)]
#[path = "../kernel-rs/kernel/src/actions/sql.rs"]
mod sql;
#[path = "../kernel-rs/kernel/src/actions/sql_policy.rs"]
mod sql_policy;

#[path = "../kernel-rs/kernel/src/app_data/search/definitions.rs"]
mod search_definitions;
use sql::{lower_sql_identifier, quote_identifier};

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
unsafe extern "C" fn check_agent_limit(ptr: *mut u8, len: usize) -> bool {
    let input = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let source = std::str::from_utf8(input).expect("TextEncoder emits UTF-8");
    sql::agent_sql_has_bounded_limit(source)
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
        3 => records.extend(sql::referenced_names(&tokens).map(token_record)),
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
    [token.kind as u32, token.depth as u32, token.start as u32, token.end as u32, token.body_end as u32]
}

#[unsafe(no_mangle)]
unsafe extern "C" fn release_tokens(ptr: *mut TokenRecord, count: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, count)) });
}

#[unsafe(no_mangle)]
unsafe extern "C" fn check_text(ptr: *mut u8, len: usize, mode: u32) -> usize {
    let source = unsafe { std::slice::from_raw_parts(ptr.add(HEADER), len) };
    let text = std::str::from_utf8(source).expect("TextEncoder emits UTF-8");
    let result = match mode {
        0 => sql_policy::schema_refusal(text),
        1 | 2 => {
            let kind = if mode == 2 { "mutation" } else { "query" };
            sql_policy::check_statement("", kind, text).err().map(|(code, message)| format!("{code}\n{message}"))
        }
        3 => sql_policy::check_transform_words(text.split('\0').map(str::to_owned).collect()).err().map(str::to_owned),
        4 => calendar_syntax::CronFields::parse(text).map(|cron| cron.text),
        5 | 6 => calendar_syntax::schedule(if mode == 5 { "every" } else { "daily" }, text).err().map(|error| {
            let (code, message) = error.diagnostic("", text);
            format!("{code}\n{message}")
        }),
        7 | 8 => {
            let fields = text.split('\0').collect::<Vec<_>>();
            let [name, table, key, columns @ ..] = fields.as_slice() else {
                return 0;
            };
            if mode == 8 {
                return usize::from(search_definitions::valid_fields(name, table, key, columns));
            }
            Some(
                search_definitions::definitions(name, table, key, columns)
                    .into_iter()
                    .flat_map(|(name, sql)| [name, sql])
                    .collect::<Vec<_>>()
                    .join("\0"),
            )
        }
        9 => {
            let Some((position, statement)) = text.split_once('\0') else {
                return 0;
            };
            return usize::from(
                position.parse().is_ok_and(|position| sql::matches_search_predicate(statement, position)),
            );
        }
        _ => None,
    };
    result.map_or(0, |text| unsafe { write_result(ptr, text) })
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
