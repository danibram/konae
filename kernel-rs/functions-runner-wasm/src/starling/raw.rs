use anyhow::{Context, Result, ensure};
use std::{fs::File, os::fd::AsRawFd, ptr::NonNull};

pub(super) struct MappedComponent {
    ptr: NonNull<u8>,
    len: usize,
}
unsafe impl Send for MappedComponent {}
unsafe impl Sync for MappedComponent {}
impl MappedComponent {
    pub(super) fn map(file: &File, size: u64) -> Result<Self> {
        let len = usize::try_from(size).context("prepared component too large to map")?;
        let ptr =
            unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0) };
        ensure!(ptr != libc::MAP_FAILED, "mmap prepared component failed: {}", std::io::Error::last_os_error());
        Ok(Self { ptr: NonNull::new(ptr.cast()).context("null mmap address")?, len })
    }
    pub(super) fn as_non_null(&self) -> NonNull<[u8]> {
        NonNull::slice_from_raw_parts(self.ptr, self.len)
    }
}
impl Drop for MappedComponent {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}
