use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use async_channel::{Receiver, Sender};
use gpui_kit::App;
use serde::{Deserialize, Serialize};

const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const ACK: u8 = 0x4c;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "path", rename_all = "snake_case")]
enum InstanceRequest {
    Activate,
    OpenFile(PathBuf),
}

pub(crate) struct PrimaryInstance {
    receiver: Receiver<InstanceRequest>,
    _guard: platform::Guard,
}

pub(crate) fn acquire(initial_path: Option<&Path>) -> anyhow::Result<Option<PrimaryInstance>> {
    let request = initial_path
        .map(Path::to_path_buf)
        .map(InstanceRequest::OpenFile)
        .unwrap_or(InstanceRequest::Activate);
    let (sender, receiver) = async_channel::unbounded();

    platform::acquire(&request, sender).map(|guard| {
        guard.map(|guard| PrimaryInstance {
            receiver,
            _guard: guard,
        })
    })
}

impl PrimaryInstance {
    pub(crate) fn listen(self, cx: &mut App) {
        cx.spawn(async move |cx| {
            // Keep the instance guard alive independently of any viewer window.
            let primary = self;
            while let Ok(request) = primary.receiver.recv().await {
                cx.update(|cx| {
                    let path = match request {
                        InstanceRequest::OpenFile(path) => Some(path),
                        InstanceRequest::Activate => None,
                    };
                    crate::bootstrap::open_viewer_window(path, cx);
                });
            }
        })
        .detach();
    }
}

fn write_request(stream: &mut impl Write, request: &InstanceRequest) -> io::Result<()> {
    let payload = serde_json::to_vec(request).map_err(io::Error::other)?;
    if payload.len() > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "single-instance request is too large",
        ));
    }
    let length = u32::try_from(payload.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "request length overflow"))?;
    stream.write_all(&length.to_le_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()
}

fn read_request(stream: &mut impl Read) -> io::Result<InstanceRequest> {
    let mut length = [0_u8; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_REQUEST_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "single-instance request is too large",
        ));
    }
    let mut payload = vec![0; length];
    stream.read_exact(&mut payload)?;
    serde_json::from_slice(&payload).map_err(io::Error::other)
}

fn serve_connection(
    stream: &mut (impl Read + Write),
    sender: &Sender<InstanceRequest>,
) -> io::Result<bool> {
    let request = read_request(stream)?;
    if sender.send_blocking(request).is_err() {
        return Ok(false);
    }
    stream.write_all(&[ACK])?;
    stream.flush()?;
    Ok(true)
}

#[cfg(not(target_os = "windows"))]
#[path = "single_instance/non_windows.rs"]
mod platform;
#[cfg(target_os = "windows")]
#[path = "single_instance/windows.rs"]
mod platform;

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[cfg(target_os = "windows")]
    const FORWARD_TEST_PATH_ENV: &str = "LUMIA_SINGLE_INSTANCE_TEST_PATH";

    #[cfg(target_os = "windows")]
    const FORWARD_TEST_NAME_ENV: &str = "LUMIA_SINGLE_INSTANCE_TEST_NAME";

    #[cfg(target_os = "windows")]
    fn acquire_named(
        name: &str,
        initial_path: Option<&Path>,
    ) -> anyhow::Result<Option<PrimaryInstance>> {
        let request = initial_path
            .map(Path::to_path_buf)
            .map(InstanceRequest::OpenFile)
            .unwrap_or(InstanceRequest::Activate);
        let (sender, receiver) = async_channel::unbounded();
        platform::acquire_named(name, &request, sender).map(|guard| {
            guard.map(|guard| PrimaryInstance {
                receiver,
                _guard: guard,
            })
        })
    }

    #[test]
    fn request_frame_round_trips_file_paths() {
        let request = InstanceRequest::OpenFile(PathBuf::from("fixtures/photo.png"));
        let mut bytes = Vec::new();
        write_request(&mut bytes, &request).unwrap();

        assert_eq!(read_request(&mut Cursor::new(bytes)).unwrap(), request);
    }

    #[test]
    fn oversized_request_is_rejected_before_allocating_payload() {
        let mut bytes = ((MAX_REQUEST_BYTES + 1) as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(b"ignored");

        let error = read_request(&mut Cursor::new(bytes)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn second_process_forwards_file_to_primary_instance() {
        use std::process::Command;

        let name = format!("Lumia.SingleInstance.Test.{}", uuid::Uuid::now_v7());
        let primary = acquire_named(&name, None)
            .unwrap()
            .expect("test owns primary instance");
        let expected_path = PathBuf::from(r"C:\pictures\forwarded image.png");
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "single_instance::tests::secondary_process_forwarding_helper",
            ])
            .env(FORWARD_TEST_PATH_ENV, &expected_path)
            .env(FORWARD_TEST_NAME_ENV, &name)
            .status()
            .unwrap();

        assert!(status.success());
        assert_eq!(
            primary.receiver.recv_blocking().unwrap(),
            InstanceRequest::OpenFile(expected_path)
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    #[ignore = "launched by second_process_forwards_file_to_primary_instance"]
    fn secondary_process_forwarding_helper() {
        let path = std::env::var_os(FORWARD_TEST_PATH_ENV)
            .map(PathBuf::from)
            .expect("forwarding helper requires a path");

        let name = std::env::var(FORWARD_TEST_NAME_ENV)
            .expect("forwarding helper requires an instance name");

        assert!(acquire_named(&name, Some(&path)).unwrap().is_none());
    }

    #[cfg(not(target_os = "windows"))]
    fn acquire_at(
        socket_path: &Path,
        initial_path: Option<&Path>,
    ) -> anyhow::Result<Option<PrimaryInstance>> {
        let request = initial_path
            .map(Path::to_path_buf)
            .map(InstanceRequest::OpenFile)
            .unwrap_or(InstanceRequest::Activate);
        let (sender, receiver) = async_channel::unbounded();
        platform::acquire_at(socket_path, &request, sender).map(|guard| {
            guard.map(|guard| PrimaryInstance {
                receiver,
                _guard: guard,
            })
        })
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn unix_socket_enforces_private_permissions_and_forwards_requests() {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::TempDir::new().unwrap();
        let ipc_dir = temp.path().join("ipc");
        let socket_path = ipc_dir.join("instance.sock");

        let primary = acquire_at(&socket_path, None)
            .unwrap()
            .expect("first caller owns primary instance");

        let dir_mode = std::fs::symlink_metadata(&ipc_dir)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = std::fs::symlink_metadata(&socket_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(sock_mode, 0o600);

        let forwarded_path = PathBuf::from("/tmp/sample photo.png");
        assert!(acquire_at(&socket_path, Some(&forwarded_path))
            .unwrap()
            .is_none());
        assert_eq!(
            primary.receiver.recv_blocking().unwrap(),
            InstanceRequest::OpenFile(forwarded_path)
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn unix_socket_recovers_from_stale_socket_file() {
        use std::os::unix::net::UnixListener;

        let temp = tempfile::TempDir::new().unwrap();
        let ipc_dir = temp.path().join("ipc");
        std::fs::create_dir(&ipc_dir).unwrap();
        let socket_path = ipc_dir.join("instance.sock");

        // Create and drop a listener without unlinking to simulate a crashed process.
        let stale = UnixListener::bind(&socket_path).unwrap();
        drop(stale);
        assert!(socket_path.exists());

        let primary = acquire_at(&socket_path, None)
            .unwrap()
            .expect("stale socket should be cleaned up and rebound");
        assert!(acquire_at(&socket_path, None).unwrap().is_none());
        assert_eq!(
            primary.receiver.recv_blocking().unwrap(),
            InstanceRequest::Activate
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn unix_socket_rejects_symlink_directory_and_symlink_socket() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::TempDir::new().unwrap();
        let real_dir = temp.path().join("real");
        std::fs::create_dir(&real_dir).unwrap();
        let link_dir = temp.path().join("link_dir");
        symlink(&real_dir, &link_dir).unwrap();

        let err = acquire_at(&link_dir.join("instance.sock"), None)
            .err()
            .expect("symlink parent dir must be rejected");
        assert!(err.to_string().contains("symlink"));

        let target = real_dir.join("target");
        std::fs::write(&target, b"not a socket").unwrap();
        let link_sock = real_dir.join("instance.sock");
        symlink(&target, &link_sock).unwrap();

        let err = acquire_at(&link_sock, None)
            .err()
            .expect("symlink socket path must be rejected");
        assert!(err.to_string().contains("symlink"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn unix_listener_recovers_after_stalling_peer_timeout() {
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let temp = tempfile::TempDir::new().unwrap();
        let socket_path = temp.path().join("ipc").join("instance.sock");
        let primary = acquire_at(&socket_path, None)
            .unwrap()
            .expect("primary owns socket");

        // Hold an idle connection without sending any bytes.
        let mut stalling_client = UnixStream::connect(&socket_path).unwrap();
        stalling_client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();

        let forwarded_path = PathBuf::from("/tmp/after-stall.png");
        assert!(acquire_at(&socket_path, Some(&forwarded_path))
            .unwrap()
            .is_none());
        assert_eq!(
            primary.receiver.recv_blocking().unwrap(),
            InstanceRequest::OpenFile(forwarded_path)
        );

        // Server read timeout (2s) must close the stalling connection cleanly.
        let started = Instant::now();
        let mut probe = [0_u8; 1];
        assert_eq!(stalling_client.read(&mut probe).unwrap(), 0);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "stalling peer was not timed out by server"
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn default_unix_socket_path_uses_instance_sock_filename() {
        let path = platform::default_socket_path();
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("instance.sock")
        );
    }
}
