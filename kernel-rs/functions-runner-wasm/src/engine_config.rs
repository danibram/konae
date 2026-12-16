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
    let mut pool = wasmtime::PoolingAllocationConfig::new();
    pool.total_component_instances(1)
        .total_core_instances(8)
        .total_memories(4)
        .total_tables(8)
        .max_memory_size(256 << 20);
    // Wasmtime still zeroes the pages between requests. Keep the current
    // Starling snapshot's working set mapped and reuse slots across entries.
    #[cfg(target_os = "linux")]
    pool.max_unused_warm_slots(0)
        .pagemap_scan(wasmtime::Enabled::Auto)
        .linear_memory_keep_resident(10 << 20)
        .table_keep_resident(256 << 10);
    let mut config = wasmtime::Config::new();
    config
        .epoch_interruption(true)
        // JS errors carry their own frames. Omit the native-to-Wasm PC map
        // so more distinct entries fit in the worker's mapped byte budget.
        .generate_address_map(false)
        .memory_init_cow(cfg!(all(target_os = "linux", wasmtime_open_file)))
        .with_custom_code_memory(Some(std::sync::Arc::new(MprotectCodeMemory)))
        .allocation_strategy(wasmtime::InstanceAllocationStrategy::Pooling(pool));
    #[cfg(target_os = "macos")]
    config.native_unwind_info(false);
    config
}
