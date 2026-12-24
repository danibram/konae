// The snapshot stores each host function as its position in this list. `build.rs` writes the snapshot
// with stubs, and the worker restores it with the functions of the same names in `host.rs`.
macro_rules! host_functions {
    ($use:ident) => {
        $use!(
            call, operation, body_read, resource_read, resource_close, resource_write, response_chunk, failure,
            now_ms, monotonic_ms, random_seed, encode, encode_into, decode, parse_url, set_url_part, percent_decode,
            clone_value, digest, import_key, export_key, sign, verify, random_bytes
        );
    };
}
