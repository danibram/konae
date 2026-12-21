/// Each component defines one linear memory. The worker's address space limit
/// must hold a 4 GiB reservation for each of them.
pub const MAX_LOADED_COMPONENTS: u32 = 8;

struct MprotectCodeMemory;

impl wasmtime::CustomCodeMemory for MprotectCodeMemory {
    fn required_alignment(&self) -> usize {
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
    }

    fn publish_executable(&self, ptr: *const u8, len: usize) -> wasmtime::Result<()> {
        if len == 0 {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        unsafe {
            unsafe extern "C" {
                fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
            }
            sys_icache_invalidate(ptr.cast_mut().cast(), len);
        }
        let rc = unsafe {
            libc::mprotect(ptr.cast_mut().cast(), len, libc::PROT_READ | libc::PROT_EXEC) };
        wasmtime::ensure!(rc == 0, "mprotect(PROT_READ|PROT_EXEC) failed: {}", std::io::Error::last_os_error());
        Ok(())
    }

    fn unpublish_executable(&self, ptr: *const u8, len: usize) -> wasmtime::Result<()> {
        if len == 0 {
            return Ok(());
        }
        let rc = unsafe { libc::mprotect(ptr.cast_mut().cast(), len, libc::PROT_READ) };
        wasmtime::ensure!(rc == 0, "mprotect(PROT_READ) failed: {}", std::io::Error::last_os_error());
        Ok(())
    }
}

pub fn starling() -> wasmtime::Config {
    let scan = cfg!(target_os = "linux")
        && wasmtime::PoolingAllocationConfig::is_pagemap_scan_available();
    starling_with_scan(scan)
}

fn starling_with_scan(scan: bool) -> wasmtime::Config {
    // Resetting a whole file-backed image costs more than copying it.
    let copy_on_write = scan && cfg!(wasmtime_open_file);
    let mut pool = wasmtime::PoolingAllocationConfig::new();
    pool.total_component_instances(1)
        .total_core_instances(8)
        .total_memories(MAX_LOADED_COMPONENTS)
        .total_tables(8)
        .max_memory_size(256 << 20);
    // Wasmtime still resets the pages between requests. A slot keeps its image
    // mapped, so copy-on-write gives each loaded component its own slot and
    // keeps few written pages in each, because all slots share one RSS limit. The
    // copying path has no image to keep and reuses one warm slot for all.
    #[cfg(target_os = "linux")]
    pool.max_unused_warm_slots(if copy_on_write { MAX_LOADED_COMPONENTS } else { 0 })
        .pagemap_scan(if scan { wasmtime::Enabled::Auto } else { wasmtime::Enabled::No })
        .linear_memory_keep_resident(if copy_on_write { 2 << 20 } else { 10 << 20 })
        .table_keep_resident(256 << 10);
    let mut config = wasmtime::Config::new();
    config
        .epoch_interruption(true)
        // JS errors carry their own frames. Omit the native-to-Wasm PC map
        // so more distinct entries fit in the worker's mapped byte budget.
        .generate_address_map(false)
        .memory_init_cow(copy_on_write)
        .with_custom_code_memory(Some(std::sync::Arc::new(MprotectCodeMemory)))
        .allocation_strategy(wasmtime::InstanceAllocationStrategy::Pooling(pool));
    #[cfg(target_os = "macos")]
    config.native_unwind_info(false);
    config
}

#[test]
fn copy_on_write_requires_page_scanning_and_an_open_file() {
    for scan in [false, true] {
        let engine = wasmtime::Engine::new(&starling_with_scan(scan)).unwrap();
        assert_eq!(engine.get_memory_init_cow(), scan && cfg!(wasmtime_open_file));
    }
}
