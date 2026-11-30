use std::fs::{self, DirBuilder, Permissions};
use std::io::{self, Read as _};
use std::os::unix::fs::{
    DirBuilderExt as _, FileTypeExt as _, MetadataExt as _, PermissionsExt as _,
};
use std::os::unix::io::AsRawFd as _;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::{bail, ensure, Context as _};
use async_channel::Sender;

use super::{serve_connection, write_request, InstanceRequest, ACK};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_CONCURRENT_CONNECTIONS: usize = 8;
const BIND_ATTEMPTS: usize = 5;
const STALE_CONFIRM_ATTEMPTS: usize = 3;
const STALE_RETRY_DELAY: Duration = Duration::from_millis(10);
const FORWARD_ATTEMPTS: usize = 40;
const FORWARD_RETRY_DELAY: Duration = Duration::from_millis(25);

pub(super) struct Guard {
    socket_path: PathBuf,
    socket_dev: u64,
    socket_ino: u64,
    shutdown: Arc<AtomicBool>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if socket_matches(&self.socket_path, self.socket_dev, self.socket_ino) {
            // Wake the blocking `accept()` loop so the listener thread exits cleanly.
            let _ = UnixStream::connect(&self.socket_path);
            if socket_matches(&self.socket_path, self.socket_dev, self.socket_ino) {
                let _ = fs::remove_file(&self.socket_path);
            }
        }
    }
}

pub(super) fn acquire(
    request: &InstanceRequest,
    sender: Sender<InstanceRequest>,
) -> anyhow::Result<Option<Guard>> {
    acquire_at(&default_socket_path(), request, sender)
}

pub(super) fn acquire_at(
    socket_path: &Path,
    request: &InstanceRequest,
    sender: Sender<InstanceRequest>,
) -> anyhow::Result<Option<Guard>> {
    let parent = socket_path
        .parent()
        .context("single-instance socket path has no parent directory")?;
    ensure_private_ipc_dir(parent)?;

    for _ in 0..BIND_ATTEMPTS {
        if let Ok(meta) = fs::symlink_metadata(socket_path) {
            ensure!(
                !meta.file_type().is_symlink(),
                "refusing to use symlink at single-instance socket path {}",
                socket_path.display()
            );
        }

        match UnixListener::bind(socket_path) {
            Ok(listener) => {
                fs::set_permissions(socket_path, Permissions::from_mode(0o600))
                    .context("failed to restrict single-instance socket permissions")?;
                let meta = fs::symlink_metadata(socket_path)
                    .context("failed to inspect single-instance socket")?;
                let shutdown = Arc::new(AtomicBool::new(false));
                let listener_shutdown = Arc::clone(&shutdown);
                thread::Builder::new()
                    .name("lumia-instance-listener".into())
                    .spawn(move || listen(listener, sender, listener_shutdown))
                    .context("failed to start instance listener")?;
                return Ok(Some(Guard {
                    socket_path: socket_path.to_path_buf(),
                    socket_dev: meta.dev(),
                    socket_ino: meta.ino(),
                    shutdown,
                }));
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                match forward_or_detect_stale(socket_path, request)? {
                    ForwardOutcome::Forwarded => return Ok(None),
                    ForwardOutcome::Stale => remove_stale_socket(socket_path)?,
                }
            }
            Err(error) => {
                return Err(error).context("failed to acquire single-instance socket");
            }
        }
    }

    bail!("failed to acquire or connect to single-instance socket")
}

fn current_euid() -> libc::uid_t {
    unsafe { libc::geteuid() }
}

pub(super) fn default_socket_path() -> PathBuf {
    let uid = current_euid();

    #[cfg(not(target_os = "macos"))]
    {
        if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && dir_is_private_to_uid(path, uid))
        {
            return runtime_dir.join("lumia").join("instance.sock");
        }
        std::env::temp_dir()
            .join(format!("lumia-ipc-{uid}"))
            .join("instance.sock")
    }

    #[cfg(target_os = "macos")]
    {
        let base = std::env::var_os("TMPDIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join(format!("lumia-ipc-{uid}")).join("instance.sock")
    }
}

#[cfg(not(target_os = "macos"))]
fn dir_is_private_to_uid(dir: &Path, uid: libc::uid_t) -> bool {
    fs::symlink_metadata(dir)
        .ok()
        .is_some_and(|meta| !meta.file_type().is_symlink() && meta.is_dir() && meta.uid() == uid)
}

pub(super) fn ensure_private_ipc_dir(dir: &Path) -> anyhow::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to create single-instance directory {}",
                    dir.display()
                )
            });
        }
    }

    let uid = current_euid();
    let meta = fs::symlink_metadata(dir)
        .with_context(|| format!("failed to stat single-instance directory {}", dir.display()))?;
    ensure!(
        !meta.file_type().is_symlink(),
        "single-instance directory {} must not be a symlink",
        dir.display()
    );
    ensure!(
        meta.is_dir(),
        "single-instance path {} is not a directory",
        dir.display()
    );
    ensure!(
        meta.uid() == uid,
        "single-instance directory {} is not owned by current user",
        dir.display()
    );

    if (meta.mode() & 0o777) != 0o700 {
        fs::set_permissions(dir, Permissions::from_mode(0o700)).with_context(|| {
            format!(
                "failed to set 0700 permissions on single-instance directory {}",
                dir.display()
            )
        })?;
        let recheck = fs::symlink_metadata(dir)?;
        ensure!(
            !recheck.file_type().is_symlink()
                && recheck.is_dir()
                && recheck.uid() == uid
                && (recheck.mode() & 0o077) == 0,
            "single-instance directory {} failed post-chmod security check",
            dir.display()
        );
    }

    Ok(())
}

fn remove_stale_socket(socket_path: &Path) -> anyhow::Result<()> {
    let meta = match fs::symlink_metadata(socket_path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect stale socket {}", socket_path.display())
            });
        }
    };
    ensure!(
        !meta.file_type().is_symlink() && meta.file_type().is_socket(),
        "refusing to remove non-socket path {}",
        socket_path.display()
    );
    ensure!(
        meta.uid() == current_euid(),
        "refusing to remove socket owned by another user: {}",
        socket_path.display()
    );
    match fs::remove_file(socket_path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("failed to remove stale socket {}", socket_path.display())),
    }
}

fn socket_matches(socket_path: &Path, expected_dev: u64, expected_ino: u64) -> bool {
    fs::symlink_metadata(socket_path).ok().is_some_and(|meta| {
        !meta.file_type().is_symlink()
            && meta.file_type().is_socket()
            && meta.dev() == expected_dev
            && meta.ino() == expected_ino
    })
}

enum ForwardOutcome {
    Forwarded,
    Stale,
}

fn forward_or_detect_stale(
    socket_path: &Path,
    request: &InstanceRequest,
) -> anyhow::Result<ForwardOutcome> {
    let expected_uid = current_euid();
    let mut refused_count = 0;
    let mut last_error = None;

    for _ in 0..FORWARD_ATTEMPTS {
        match UnixStream::connect(socket_path) {
            Ok(mut stream) => {
                let server_uid = peer_uid(&stream)
                    .context("failed to verify running Lumia instance credentials")?;
                ensure!(
                    server_uid == expected_uid,
                    "running Lumia socket peer UID mismatch"
                );
                stream.set_read_timeout(Some(IO_TIMEOUT))?;
                stream.set_write_timeout(Some(IO_TIMEOUT))?;
                write_request(&mut stream, request)?;
                let mut ack = [0_u8; 1];
                stream.read_exact(&mut ack)?;
                ensure!(
                    ack[0] == ACK,
                    "running Lumia instance returned an invalid reply"
                );
                return Ok(ForwardOutcome::Forwarded);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                refused_count += 1;
                if refused_count >= STALE_CONFIRM_ATTEMPTS {
                    return Ok(ForwardOutcome::Stale);
                }
                last_error = Some(error);
                thread::sleep(STALE_RETRY_DELAY);
            }
            Err(error) => {
                last_error = Some(error);
                thread::sleep(FORWARD_RETRY_DELAY);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| io::Error::other("instance endpoint unavailable")))
        .context("failed to connect to the running Lumia instance")
}

struct ActiveSlot(Arc<AtomicUsize>);

impl Drop for ActiveSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_reserve_slot(active: &Arc<AtomicUsize>) -> Option<ActiveSlot> {
    let mut current = active.load(Ordering::Acquire);
    loop {
        if current >= MAX_CONCURRENT_CONNECTIONS {
            return None;
        }
        match active.compare_exchange_weak(
            current,
            current + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return Some(ActiveSlot(Arc::clone(active))),
            Err(observed) => current = observed,
        }
    }
}

fn listen(listener: UnixListener, sender: Sender<InstanceRequest>, shutdown: Arc<AtomicBool>) {
    let expected_uid = current_euid();
    let active = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        if shutdown.load(Ordering::Acquire) || sender.is_closed() {
            break;
        }
        let Ok(mut stream) = stream else {
            continue;
        };
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        if peer_uid(&stream).ok() != Some(expected_uid) {
            continue;
        }
        if stream.set_read_timeout(Some(IO_TIMEOUT)).is_err()
            || stream.set_write_timeout(Some(IO_TIMEOUT)).is_err()
        {
            continue;
        }
        let Some(slot) = try_reserve_slot(&active) else {
            continue;
        };
        let tx = sender.clone();
        let _ = thread::Builder::new()
            .name("lumia-instance-conn".into())
            .spawn(move || {
                let _slot = slot;
                let _ = serve_connection(&mut stream, &tx);
            });
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::other("short SO_PEERCRED reply"));
    }
    Ok(cred.uid)
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn peer_uid(stream: &UnixStream) -> io::Result<libc::uid_t> {
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}
