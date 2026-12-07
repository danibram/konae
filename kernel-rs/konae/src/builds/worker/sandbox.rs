use std::{
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    process::Command,
    time::{Instant, sleep},
};
use uuid::Uuid;

const CGROUP_ROOT: &str = "/sys/fs/cgroup";
const BWRAP: &str = "/usr/bin/bwrap";
const WORKSPACE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const WORKSPACE_INODES: u64 = 131_072;
const LIMITS: [(&str, &str); 5] = [
    ("cpu.max", "100000 100000"),
    ("memory.max", "2147483648"),
    ("memory.swap.max", "0"),
    ("memory.oom.group", "1"),
    ("pids.max", "128"),
];

pub(super) struct Sandbox {
    pub(super) scratch: PathBuf,
    cgroups: PathBuf,
    cli: PathBuf,
    toolchain: PathBuf,
    _lock: File,
}

pub(super) struct JobSandbox<'a> {
    pub(super) mount: PathBuf,
    pub(super) work: PathBuf,
    pub(super) sources: PathBuf,
    cgroup: PathBuf,
    sandbox: &'a Sandbox,
}

fn path_arg(path: &Path) -> Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

fn mount(target: &Path, kind: Option<&str>, flags: libc::c_ulong, options: &str) -> Result<()> {
    let path = path_arg(target)?;
    let kind = kind.map(CString::new).transpose()?;
    let filesystem = kind.as_ref().map_or(std::ptr::null(), |name| name.as_ptr());
    let options = CString::new(options)?;
    // The syscall only reads the C strings for the duration of this call.
    if unsafe {
        libc::mount(
            filesystem,
            path.as_ptr(),
            filesystem,
            flags,
            options.as_ptr().cast(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error()).context(format!("Mount {}", target.display()));
    }
    Ok(())
}

fn make_private(path: &Path) -> Result<()> {
    let target = path_arg(path)?;
    if unsafe {
        libc::mount(
            target.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            libc::MS_BIND,
            std::ptr::null(),
        )
    } != 0
    {
        return Err(io::Error::last_os_error()).context("Bind the worker scratch directory");
    }
    mount(path, None, libc::MS_PRIVATE, "")
}

fn unmount(path: &Path) -> Result<()> {
    let target = path_arg(path)?;
    if unsafe { libc::umount(target.as_ptr()) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINVAL) {
            return Err(error).with_context(|| format!("Unmount {}", path.display()));
        }
    }
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

pub(super) fn lock(root: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(root.join("builds/worker.lock"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error()).context("The build store already has a worker");
    }
    Ok(file)
}

fn configured_path(key: &str) -> Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os(key).with_context(|| format!("Set {key}."))?);
    ensure!(path.is_absolute(), "{key} must name an absolute path.");
    Ok(path.canonicalize()?)
}

fn owned_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir()
            && metadata.mode() & 0o777 == 0o700
            && metadata.uid() == unsafe { libc::geteuid() },
        "{} must be a private directory owned by the worker.",
        path.display()
    );
    Ok(())
}

fn delegated_cgroup() -> Result<PathBuf> {
    let member = fs::read_to_string("/proc/self/cgroup")?;
    let relative = member
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .filter(|value| !value.is_empty())
        .context("The worker requires a dedicated cgroup v2 subtree.")?;
    let mut group = Path::new(CGROUP_ROOT).join(relative);
    if group.file_name() == Some(OsStr::new("konae-supervisor")) {
        group.pop();
    } else {
        let supervisor = group.join("konae-supervisor");
        fs::create_dir_all(&supervisor)?;
        fs::write(
            supervisor.join("cgroup.procs"),
            std::process::id().to_string(),
        )?;
    }
    ensure!(
        group != Path::new(CGROUP_ROOT),
        "The cgroup root cannot be delegated to the worker."
    );
    ensure!(
        fs::read_to_string(group.join("cgroup.procs"))?
            .trim()
            .is_empty(),
        "The worker cgroup contains other processes."
    );
    fs::write(group.join("cgroup.subtree_control"), "+cpu +memory +pids")?;
    Ok(group)
}

impl Sandbox {
    pub(super) fn open(lock: File) -> Result<Self> {
        ensure!(
            unsafe { libc::geteuid() } != 0,
            "Run the worker as the Konae service user."
        );
        let scratch = configured_path("KONAE_BUILD_WORK_DIR")?;
        owned_directory(&scratch)?;
        let cli = configured_path("KONAE_BUILD_CLI")?;
        let toolchain = configured_path("KONAE_BUILD_TOOLCHAIN_DIR")?;
        ensure!(
            cli.is_file() && toolchain.is_dir(),
            "The CLI or toolchain path is invalid."
        );
        make_private(&scratch)?;
        let cgroups = delegated_cgroup()?;
        Ok(Self {
            scratch,
            cgroups,
            cli,
            toolchain,
            _lock: lock,
        })
    }

    pub(super) async fn reset(&self) -> Result<()> {
        for entry in fs::read_dir(&self.cgroups)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() && job_name(&entry.file_name()) {
                stop_group(&entry.path()).await?;
                fs::remove_dir(entry.path())?;
            }
        }
        for entry in fs::read_dir(&self.scratch)? {
            let entry = entry?;
            ensure!(
                entry.file_type()?.is_dir() && job_name(&entry.file_name()),
                "Unexpected file in the dedicated worker scratch directory."
            );
            unmount(&entry.path())?;
            fs::remove_dir(entry.path())?;
        }
        Ok(())
    }

    pub(super) fn allocate(&self, id: Uuid) -> Result<JobSandbox<'_>> {
        let name = format!("job-{id}");
        let target = self.scratch.join(&name);
        let cgroup = self.cgroups.join(name);
        let sources = target.join("snapshot");
        let work = target.join("work");
        fs::create_dir(&cgroup)?;
        let sandbox = JobSandbox {
            mount: target,
            work,
            sources,
            cgroup,
            sandbox: self,
        };
        sandbox.configure()?;
        Ok(sandbox)
    }
}

fn job_name(name: &OsStr) -> bool {
    name.to_str()
        .and_then(|name| name.strip_prefix("job-"))
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

async fn stop_group(cgroup: &Path) -> Result<()> {
    fs::write(cgroup.join("cgroup.kill"), "1")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !fs::read_to_string(cgroup.join("cgroup.events"))?
        .lines()
        .any(|line| line == "populated 0")
    {
        ensure!(
            Instant::now() < deadline,
            "Build cgroup still holds processes after termination."
        );
        sleep(Duration::from_millis(25)).await;
    }
    Ok(())
}

impl JobSandbox<'_> {
    fn configure(&self) -> Result<()> {
        for (file, value) in LIMITS {
            let path = self.cgroup.join(file);
            fs::write(&path, value)?;
            ensure!(
                fs::read_to_string(&path)?.trim() == value,
                "The cgroup did not apply {file}."
            );
        }
        fs::write(self.cgroup.join("cgroup.kill"), "1")?;
        private_dir(&self.mount)?;
        mount(
            &self.mount,
            Some("tmpfs"),
            libc::MS_NODEV | libc::MS_NOSUID | libc::MS_NOEXEC,
            &format!("mode=0700,size={WORKSPACE_BYTES},nr_inodes={WORKSPACE_INODES}"),
        )?;
        let target = path_arg(&self.mount)?;
        let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
        if unsafe { libc::statfs(target.as_ptr(), stats.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error()).context("Read the build tmpfs quota");
        }
        let stats = unsafe { stats.assume_init() };
        ensure!(
            stats.f_type == libc::TMPFS_MAGIC
                && stats.f_blocks * stats.f_bsize as u64 == WORKSPACE_BYTES
                && stats.f_files == WORKSPACE_INODES,
            "The build filesystem did not apply its quotas."
        );
        private_dir(&self.sources)?;
        private_dir(&self.work)?;
        for name in ["tmp", "home", "npm"] {
            private_dir(&self.work.join(name))?;
        }
        Ok(())
    }

    pub(super) fn command(&self, args: &[&str]) -> Result<Command> {
        let mut cmd = Command::new(BWRAP);
        cmd.env_clear().kill_on_drop(true);
        cmd.args([
            "--unshare-user",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-net",
            "--unshare-cgroup",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
            "--cap-drop",
            "ALL",
            "--hostname",
            "konae-build",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--remount-ro",
            "/dev",
            "--remount-ro",
            "/proc",
        ]);
        for entry in ["/lib", "/lib64", "/usr/lib", "/usr/lib64"] {
            if Path::new(entry).is_dir() {
                cmd.args(["--ro-bind", entry, entry]);
            }
        }
        let ca = "/etc/ssl/certs/ca-certificates.crt";
        if Path::new(ca).is_file() {
            cmd.args(["--ro-bind", ca, ca]);
        }
        cmd.arg("--ro-bind")
            .arg(&self.sandbox.cli)
            .arg("/cli/konae")
            .arg("--ro-bind")
            .arg(&self.sandbox.toolchain)
            .arg("/toolchain")
            .arg("--bind")
            .arg(&self.work)
            .arg("/work")
            .arg("--bind")
            .arg(self.work.join("tmp"))
            .arg("/tmp");
        if self.sources.join("app").is_dir() {
            cmd.arg("--ro-bind")
                .arg(self.sources.join("app"))
                .arg("/work/app")
                .arg("--ro-bind")
                .arg(self.sources.join("konae.json"))
                .arg("/work/konae.json");
        }
        cmd.args([
            "--remount-ro",
            "/",
            "--chdir",
            "/work",
            "--clearenv",
            "--setenv",
            "HOME",
            "/work/home",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--setenv",
            "TMPDIR",
            "/tmp",
            "--setenv",
            "KONAE_CACHE_DIR",
            "/toolchain",
            "--setenv",
            "KONAE_BUILD_CACHE_DIR",
            "/work/npm",
            "--setenv",
            "KONAE_BUILD_TOOLCHAIN_OFFLINE",
            "1",
            "--setenv",
            "KONAE_BUILD_REGISTRY_SOCKET",
            "/work/npm.sock",
            "--",
            "/cli/konae",
        ])
        .args(args);
        let procs = OpenOptions::new()
            .write(true)
            .open(self.cgroup.join("cgroup.procs"))?;
        // Join the limited cgroup before bubblewrap or any sandbox code can run.
        unsafe {
            cmd.pre_exec(move || {
                if libc::write(procs.as_raw_fd(), c"0".as_ptr().cast(), 1) != 1 {
                    return Err(io::Error::last_os_error());
                }
                if libc::prctl(
                    libc::PR_CAP_AMBIENT,
                    libc::PR_CAP_AMBIENT_CLEAR_ALL,
                    0,
                    0,
                    0,
                ) != 0
                    || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                let core = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::setrlimit(libc::RLIMIT_CORE, &core) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(cmd)
    }

    pub(super) async fn stop(&self) -> Result<()> {
        stop_group(&self.cgroup).await
    }

    pub(super) fn cleanup(self) -> Result<()> {
        unmount(&self.mount)?;
        fs::remove_dir(&self.mount)?;
        fs::remove_dir(&self.cgroup)?;
        Ok(())
    }
}
