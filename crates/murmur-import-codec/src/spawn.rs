//! macOS descriptor whitelist. Only the FD-delivery socket (0), the protocol socket
//! (1) and /dev/null (2) survive exec. No environment, path lookup, or shell.
use crate::DecodeError as E;
use std::ffi::CString;

use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::ptr;

struct Attr(libc::posix_spawnattr_t);
struct Actions(libc::posix_spawn_file_actions_t);
impl Drop for Attr {
    fn drop(&mut self) {
        unsafe {
            libc::posix_spawnattr_destroy(&mut self.0);
        }
    }
}
impl Drop for Actions {
    fn drop(&mut self) {
        unsafe {
            libc::posix_spawn_file_actions_destroy(&mut self.0);
        }
    }
}
fn check(code: i32) -> Result<(), E> {
    if code == 0 { Ok(()) } else { Err(E::Io) }
}

/// Only this owner can signal or reap its not-yet-reaped child. No group signals.
pub(crate) struct OwnedChild(Option<libc::pid_t>);
impl OwnedChild {
    pub fn start(path: &Path, input: &UnixStream, output: &UnixStream) -> Result<Self, E> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| E::Io)?;
        let dup = |fd| {
            // Keep sources above stdio, including in headless launches with closed standard FDs.
            let n = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
            if n < 0 {
                Err(E::Io)
            } else {
                Ok(unsafe { OwnedFd::from_raw_fd(n) })
            }
        };
        let source = dup(input.as_raw_fd())?;
        let socket = dup(output.as_raw_fd())?;
        let mut attr = MaybeUninit::uninit();
        let mut actions = MaybeUninit::uninit();
        // SAFETY: initialized attributes/actions remain alive through spawn, CString, argv, envp
        // and referenced FDs outlive this call. No arbitrary actions in a post-fork child.
        unsafe {
            check(libc::posix_spawnattr_init(attr.as_mut_ptr()))?;
            let mut attr = Attr(attr.assume_init());
            check(libc::posix_spawn_file_actions_init(actions.as_mut_ptr()))?;
            let mut actions = Actions(actions.assume_init());
            check(libc::posix_spawnattr_setflags(
                &mut attr.0,
                libc::POSIX_SPAWN_CLOEXEC_DEFAULT as i16,
            ))?;
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions.0,
                source.as_raw_fd(),
                0,
            ))?;
            check(libc::posix_spawn_file_actions_adddup2(
                &mut actions.0,
                socket.as_raw_fd(),
                1,
            ))?;
            check(libc::posix_spawn_file_actions_addopen(
                &mut actions.0,
                2,
                c"/dev/null".as_ptr(),
                libc::O_WRONLY,
                0,
            ))?;
            check(libc::posix_spawn_file_actions_addchdir_np(
                &mut actions.0,
                c"/".as_ptr(),
            ))?;
            let argv = [c"murmur-audio-decode".as_ptr().cast_mut(), ptr::null_mut()];
            let envp = [ptr::null_mut()];
            let mut pid = 0;
            check(libc::posix_spawn(
                &mut pid,
                path.as_ptr(),
                &actions.0,
                &attr.0,
                argv.as_ptr(),
                envp.as_ptr(),
            ))?;
            if pid <= 0 {
                return Err(E::Io);
            }
            Ok(Self(Some(pid)))
        }
    }
    pub fn pid(&self) -> Result<i32, E> {
        self.0.ok_or(E::Io)
    }
    pub fn try_status(&mut self) -> Result<Option<i32>, E> {
        self.reap(libc::WNOHANG)
    }
    fn reap(&mut self, flags: i32) -> Result<Option<i32>, E> {
        let pid = self.0.ok_or(E::Io)?;
        loop {
            let mut status = 0;
            let result = unsafe { libc::waitpid(pid, &mut status, flags) };
            if result == pid {
                self.0 = None;
                return Ok(Some(status));
            }
            if result == 0 {
                return Ok(None);
            }
            match std::io::Error::last_os_error().raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ECHILD) => {
                    self.0 = None;
                    return Err(E::Io);
                }
                _ => return Err(E::Io),
            }
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        // A timeout is not an exit ACK. On every error/unwind kill the one child we own
        // and wait for process exit before the worker can release its import admission.
        if matches!(self.try_status(), Ok(None))
            && let Some(pid) = self.0
        {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            let _ = self.reap(0);
        }
    }
}
