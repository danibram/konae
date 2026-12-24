use std::io;

const PR_SET_NO_NEW_PRIVS: libc::c_int = 38;
const PR_SET_SECCOMP: libc::c_int = 22;
const CAP_VERSION_3: u32 = 0x2008_0522;
const SECCOMP_MODE_FILTER: libc::c_ulong = 2;
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JMP_JEQ_K: u16 = 0x15;
#[cfg(target_arch = "x86_64")]
const BPF_JMP_JGE_K: u16 = 0x35;
const BPF_RET_K: u16 = 0x06;

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SockFilter {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

#[repr(C)]
struct SockFprog {
    len: u16,
    filter: *const SockFilter,
}

fn clear_capabilities() -> io::Result<()> {
    let header = CapHeader {
        version: CAP_VERSION_3,
        pid: 0,
    };
    let data = [
        CapData {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
        CapData {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        },
    ];
    if unsafe { libc::syscall(libc::SYS_capset, &header, data.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn drop_privileges() -> io::Result<()> {
    clear_capabilities()?;
    if unsafe { libc::prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn stmt(code: u16, k: u32) -> SockFilter {
    SockFilter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> SockFilter {
    SockFilter { code, jt, jf, k }
}

fn deny_syscall(filter: &mut Vec<SockFilter>, syscall: libc::c_long) {
    filter.push(jump(BPF_JMP_JEQ_K, syscall as u32, 0, 1));
    filter.push(stmt(BPF_RET_K, SECCOMP_RET_ERRNO | libc::EPERM as u32));
}

/// Syscall numbers mean something else on another architecture and on x32, where they would pass the denials below.
fn seccomp_arch_filter() -> Vec<SockFilter> {
    #[cfg(target_arch = "aarch64")]
    let audit_arch = 0xc000_00b7;
    #[cfg(target_arch = "x86_64")]
    let audit_arch = 0xc000_003e;

    vec![
        stmt(BPF_LD_W_ABS, 4),
        jump(BPF_JMP_JEQ_K, audit_arch, 1, 0),
        stmt(BPF_RET_K, SECCOMP_RET_KILL_PROCESS),
        stmt(BPF_LD_W_ABS, 0),
        #[cfg(target_arch = "x86_64")]
        jump(BPF_JMP_JGE_K, 0x4000_0000, 0, 1),
        #[cfg(target_arch = "x86_64")]
        stmt(BPF_RET_K, SECCOMP_RET_KILL_PROCESS),
    ]
}

fn deny_network_syscalls(filter: &mut Vec<SockFilter>) {
    for syscall in [
        libc::SYS_socket,
        libc::SYS_connect,
        libc::SYS_bind,
        libc::SYS_listen,
        libc::SYS_accept,
        libc::SYS_accept4,
        libc::SYS_sendto,
        libc::SYS_recvfrom,
        libc::SYS_sendmsg,
        libc::SYS_recvmsg,
        libc::SYS_shutdown,
        libc::SYS_getsockname,
        libc::SYS_getpeername,
        libc::SYS_setsockopt,
        libc::SYS_getsockopt,
    ] {
        deny_syscall(filter, syscall);
    }
    filter.extend([
        jump(BPF_JMP_JEQ_K, libc::SYS_socketpair as u32, 0, 3),
        stmt(BPF_LD_W_ABS, 16),
        jump(BPF_JMP_JEQ_K, libc::AF_UNIX as u32, 1, 0),
        stmt(BPF_RET_K, SECCOMP_RET_ERRNO | libc::EPERM as u32),
        stmt(BPF_LD_W_ABS, 0),
    ]);
    for syscall in [
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
    ] {
        deny_syscall(filter, syscall);
    }
}

fn install_filter(filter: &[SockFilter]) -> io::Result<()> {
    let program = SockFprog {
        len: filter.len() as u16,
        filter: filter.as_ptr(),
    };
    if unsafe { libc::prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn worker_filter() -> Vec<SockFilter> {
    let mut filter = seccomp_arch_filter();
    deny_network_syscalls(&mut filter);
    filter.push(stmt(BPF_RET_K, SECCOMP_RET_ALLOW));
    filter
}

pub(crate) fn network_filter() -> impl Fn() -> io::Result<()> + Send + Sync {
    let filter = worker_filter();
    move || install_filter(&filter)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn denied_pair_position(filter: &[SockFilter], syscall: libc::c_long) -> usize {
        filter
            .windows(2)
            .position(|pair| {
                pair[0].code == BPF_JMP_JEQ_K
                    && pair[0].k == syscall as u32
                    && pair[0].jt == 0
                    && pair[0].jf == 1
                    && pair[1].code == BPF_RET_K
                    && pair[1].k == (SECCOMP_RET_ERRNO | libc::EPERM as u32)
            })
            .expect("syscall denial")
    }

    #[test]
    fn the_worker_filter_kills_another_architecture_and_x32() {
        let filter = worker_filter();
        #[cfg(target_arch = "x86_64")]
        let audit_arch = 0xc000_003e;
        #[cfg(target_arch = "aarch64")]
        let audit_arch = 0xc000_00b7;
        assert_eq!(filter[0].k, 4);
        assert_eq!((filter[1].k, filter[1].jt, filter[1].jf), (audit_arch, 1, 0));
        assert_eq!(filter[2].k, SECCOMP_RET_KILL_PROCESS);
        assert_eq!(filter[3].k, 0);
        #[cfg(target_arch = "x86_64")]
        {
            assert_eq!((filter[4].code, filter[4].k, filter[4].jt, filter[4].jf), (BPF_JMP_JGE_K, 0x4000_0000, 0, 1));
            assert_eq!(filter[5].k, SECCOMP_RET_KILL_PROCESS);
        }
    }

    #[test]
    fn the_worker_filter_denies_network_syscalls() {
        let filter = worker_filter();
        for syscall in [
            libc::SYS_socket,
            libc::SYS_connect,
            libc::SYS_bind,
            libc::SYS_listen,
            libc::SYS_accept4,
            libc::SYS_sendmsg,
            libc::SYS_recvmsg,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
        ] {
            denied_pair_position(&filter, syscall);
        }
    }

    #[test]
    fn network_filter_refuses_socket_creation_after_exec() {
        use std::{os::unix::process::CommandExt, process::Command};

        const PROBE: &str = "KONAE_TEST_NETWORK_FILTER";
        if std::env::var_os(PROBE).is_some() {
            let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
            assert_eq!(fd, -1);
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
            return;
        }
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env(PROBE, "1").args([
            "--exact",
            "sandbox::tests::network_filter_refuses_socket_creation_after_exec",
        ]);
        let filter = network_filter();
        unsafe {
            command.pre_exec(move || {
                drop_privileges()?;
                filter() });
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
    }
}
