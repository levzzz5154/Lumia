use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::mem;
use std::os::windows::ffi::OsStrExt as _;
use std::ptr;
use std::thread;
use std::time::Duration;

use anyhow::Context as _;
use async_channel::Sender;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_INSUFFICIENT_BUFFER,
    ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_ALL, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    AddAccessAllowedAce, GetLengthSid, GetTokenInformation, InitializeAcl,
    InitializeSecurityDescriptor, SetSecurityDescriptorDacl, TokenUser, ACCESS_ALLOWED_ACE, ACL,
    ACL_REVISION, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, GetCurrentProcessId, OpenProcessToken,
    ResetEvent, WaitForSingleObject,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::{serve_connection, write_request, InstanceRequest, ACK};

const NAME: &str = "Lumia.SingleInstance.v1";
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const IO_TIMEOUT_MS: u32 = 2_000;
const ACCEPT_POLL_MS: u32 = 250;
const FORWARD_ATTEMPTS: usize = 80;
const FORWARD_RETRY_DELAY: Duration = Duration::from_millis(25);
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

pub(super) struct Guard {
    mutex: HANDLE,
}

impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.mutex);
        }
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

/// Security descriptor restricting object access strictly to the current user's SID.
struct CurrentUserSecurity {
    sd: Box<SECURITY_DESCRIPTOR>,
    _acl: Vec<u32>,
}

impl CurrentUserSecurity {
    fn new() -> io::Result<Self> {
        let mut raw_token: HANDLE = ptr::null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) };
        if opened == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle(raw_token);

        let mut needed = 0_u32;
        unsafe {
            GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed);
        }
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || needed == 0 {
            return Err(io::Error::last_os_error());
        }

        let mut token_buf = vec![0_u64; (needed as usize).div_ceil(mem::size_of::<u64>())];
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                token_buf.as_mut_ptr().cast(),
                (token_buf.len() * mem::size_of::<u64>()) as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }

        let user_sid = unsafe { (*(token_buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        let sid_len = unsafe { GetLengthSid(user_sid) } as usize;
        let acl_bytes = mem::size_of::<ACL>() + mem::size_of::<ACCESS_ALLOWED_ACE>()
            - mem::size_of::<u32>()
            + sid_len;
        let mut acl = vec![0_u32; acl_bytes.div_ceil(mem::size_of::<u32>())];
        let acl_byte_len = (acl.len() * mem::size_of::<u32>()) as u32;

        let init_acl =
            unsafe { InitializeAcl(acl.as_mut_ptr().cast::<ACL>(), acl_byte_len, ACL_REVISION) };
        if init_acl == 0 {
            return Err(io::Error::last_os_error());
        }
        let add_ace = unsafe {
            AddAccessAllowedAce(
                acl.as_mut_ptr().cast::<ACL>(),
                ACL_REVISION,
                GENERIC_ALL,
                user_sid,
            )
        };
        if add_ace == 0 {
            return Err(io::Error::last_os_error());
        }

        let mut sd = Box::<SECURITY_DESCRIPTOR>::default();
        let init_sd = unsafe {
            InitializeSecurityDescriptor(
                (&mut *sd as *mut SECURITY_DESCRIPTOR).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            )
        };
        if init_sd == 0 {
            return Err(io::Error::last_os_error());
        }
        let set_dacl = unsafe {
            SetSecurityDescriptorDacl(
                (&mut *sd as *mut SECURITY_DESCRIPTOR).cast(),
                1,
                acl.as_ptr().cast::<ACL>(),
                0,
            )
        };
        if set_dacl == 0 {
            return Err(io::Error::last_os_error());
        }

        Ok(Self { sd, _acl: acl })
    }

    fn as_attributes(&mut self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (&mut *self.sd as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: 0,
        }
    }
}

struct OverlappedPipe {
    handle: HANDLE,
    event: HANDLE,
    is_server: bool,
    timeout_ms: u32,
}

impl OverlappedPipe {
    fn new(handle: HANDLE, is_server: bool, timeout_ms: u32) -> io::Result<Self> {
        let event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if event.is_null() {
            let error = io::Error::last_os_error();
            unsafe {
                CloseHandle(handle);
            }
            return Err(error);
        }
        Ok(Self {
            handle,
            event,
            is_server,
            timeout_ms,
        })
    }

    fn prepare_overlapped(&self) -> OVERLAPPED {
        unsafe {
            ResetEvent(self.event);
        }
        OVERLAPPED {
            hEvent: self.event,
            ..OVERLAPPED::default()
        }
    }

    fn finish_io(
        &self,
        ok: i32,
        immediate: u32,
        overlapped: &OVERLAPPED,
        is_read: bool,
    ) -> io::Result<usize> {
        if ok != 0 {
            return Ok(immediate as usize);
        }
        match unsafe { GetLastError() } {
            ERROR_BROKEN_PIPE if is_read => Ok(0),
            ERROR_IO_PENDING => wait_overlapped(
                self.handle,
                self.event,
                overlapped,
                self.timeout_ms,
                is_read,
            ),
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn connect_server(&self, sender: &Sender<InstanceRequest>) -> io::Result<bool> {
        let mut overlapped = self.prepare_overlapped();
        if unsafe { ConnectNamedPipe(self.handle, &mut overlapped) } != 0 {
            return Ok(true);
        }
        match unsafe { GetLastError() } {
            ERROR_PIPE_CONNECTED => Ok(true),
            ERROR_IO_PENDING => loop {
                match unsafe { WaitForSingleObject(self.event, ACCEPT_POLL_MS) } {
                    WAIT_OBJECT_0 => {
                        let mut transferred = 0_u32;
                        let ok = unsafe {
                            GetOverlappedResult(self.handle, &overlapped, &mut transferred, 0)
                        };
                        return if ok != 0 {
                            Ok(true)
                        } else {
                            Err(io::Error::last_os_error())
                        };
                    }
                    WAIT_TIMEOUT => {
                        if sender.is_closed() {
                            cancel_overlapped(self.handle, &overlapped);
                            return Ok(false);
                        }
                    }
                    _ => {
                        let error = io::Error::last_os_error();
                        cancel_overlapped(self.handle, &overlapped);
                        return Err(error);
                    }
                }
            },
            code => Err(io::Error::from_raw_os_error(code as i32)),
        }
    }
}

impl Drop for OverlappedPipe {
    fn drop(&mut self) {
        unsafe {
            if self.is_server {
                DisconnectNamedPipe(self.handle);
            }
            CloseHandle(self.event);
            CloseHandle(self.handle);
        }
    }
}

impl Read for OverlappedPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut overlapped = self.prepare_overlapped();
        let mut read_bytes = 0_u32;
        let to_read = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe {
            ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                to_read,
                &mut read_bytes,
                &mut overlapped,
            )
        };
        self.finish_io(ok, read_bytes, &overlapped, true)
    }
}

impl Write for OverlappedPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut overlapped = self.prepare_overlapped();
        let mut written = 0_u32;
        let to_write = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe {
            WriteFile(
                self.handle,
                buf.as_ptr(),
                to_write,
                &mut written,
                &mut overlapped,
            )
        };
        self.finish_io(ok, written, &overlapped, false)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn wait_overlapped(
    handle: HANDLE,
    event: HANDLE,
    overlapped: &OVERLAPPED,
    timeout_ms: u32,
    is_read: bool,
) -> io::Result<usize> {
    match unsafe { WaitForSingleObject(event, timeout_ms) } {
        WAIT_OBJECT_0 => {
            let mut transferred = 0_u32;
            let ok = unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 0) };
            if ok != 0 {
                Ok(transferred as usize)
            } else if is_read && unsafe { GetLastError() } == ERROR_BROKEN_PIPE {
                Ok(0)
            } else {
                Err(io::Error::last_os_error())
            }
        }
        WAIT_TIMEOUT => {
            cancel_overlapped(handle, overlapped);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "single-instance pipe I/O timed out",
            ))
        }
        _ => {
            let error = io::Error::last_os_error();
            cancel_overlapped(handle, overlapped);
            Err(error)
        }
    }
}

fn cancel_overlapped(handle: HANDLE, overlapped: &OVERLAPPED) {
    let mut transferred = 0_u32;
    unsafe {
        CancelIoEx(handle, overlapped);
        GetOverlappedResult(handle, overlapped, &mut transferred, 1);
    }
}

pub(super) fn acquire(
    request: &InstanceRequest,
    sender: Sender<InstanceRequest>,
) -> anyhow::Result<Option<Guard>> {
    acquire_named(NAME, request, sender)
}

pub(super) fn acquire_named(
    name: &str,
    request: &InstanceRequest,
    sender: Sender<InstanceRequest>,
) -> anyhow::Result<Option<Guard>> {
    let session_id = current_session_id()?;
    let mutex_name = wide(&format!(r"Local\{name}.{session_id}"));
    let pipe_name = format!(r"\\.\pipe\{name}.{session_id}");
    let mut security =
        CurrentUserSecurity::new().context("failed to build current-user security descriptor")?;
    let sa = security.as_attributes();

    let mutex = unsafe { CreateMutexW(&sa, 0, mutex_name.as_ptr()) };
    if mutex.is_null() {
        return Err(io::Error::last_os_error()).context("failed to create instance mutex");
    }

    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(mutex);
        }
        forward_with_retry(&pipe_name, request)?;
        return Ok(None);
    }

    let guard = Guard { mutex };
    thread::Builder::new()
        .name("lumia-instance-listener".into())
        .spawn(move || listen(pipe_name, sender))
        .context("failed to start instance listener")?;
    Ok(Some(guard))
}

fn current_session_id() -> io::Result<u32> {
    let mut session_id = 0;
    let success = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session_id) };
    if success == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(session_id)
    }
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

fn listen(pipe_name: String, sender: Sender<InstanceRequest>) {
    let Ok(mut security) = CurrentUserSecurity::new() else {
        return;
    };
    while !sender.is_closed() {
        match serve_one(&pipe_name, &sender, &mut security) {
            Ok(true) => {}
            Ok(false) => break,
            Err(_) => thread::sleep(Duration::from_millis(100)),
        }
    }
}

fn serve_one(
    pipe_name: &str,
    sender: &Sender<InstanceRequest>,
    security: &mut CurrentUserSecurity,
) -> io::Result<bool> {
    let pipe_name = wide(pipe_name);
    let sa = security.as_attributes();
    let pipe = unsafe {
        CreateNamedPipeW(
            pipe_name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            IO_TIMEOUT_MS,
            &sa,
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    let mut stream = OverlappedPipe::new(pipe, true, IO_TIMEOUT_MS)?;
    if !stream.connect_server(sender)? {
        return Ok(false);
    }
    serve_connection(&mut stream, sender)
}

fn forward_with_retry(pipe_name: &str, request: &InstanceRequest) -> anyhow::Result<()> {
    let wide_pipe = wide(pipe_name);
    let mut last_error = None;
    for _ in 0..FORWARD_ATTEMPTS {
        let handle = unsafe {
            CreateFileW(
                wide_pipe.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_NONE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            let mut stream = OverlappedPipe::new(handle, false, IO_TIMEOUT_MS)
                .context("failed to initialize overlapped single-instance pipe")?;
            write_request(&mut stream, request)
                .context("failed to send request to the running Lumia instance")?;
            let mut ack = [0_u8; 1];
            stream
                .read_exact(&mut ack)
                .context("running Lumia instance did not acknowledge the request")?;
            anyhow::ensure!(
                ack[0] == ACK,
                "running Lumia instance returned an invalid reply"
            );
            return Ok(());
        }
        last_error = Some(io::Error::last_os_error());
        thread::sleep(FORWARD_RETRY_DELAY);
    }
    Err(last_error.unwrap_or_else(|| io::Error::other("instance pipe unavailable")))
        .context("failed to connect to the running Lumia instance")
}
