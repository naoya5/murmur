use crate::{
    DecodeError as E, Selection, fd,
    native::{self, Limits},
    protocol,
    signed::Helper,
    spawn::OwnedChild,
};
use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    os::fd::AsRawFd,
    os::unix::net::UnixStream,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

fn wire_err(e: E) -> u32 {
    match e {
        E::Changed => 1,
        E::InvalidLength => 2,
        E::Limit => 3,
        E::NotLocalFile => 4,
        E::Timeout => 5,
        E::Cancelled => 6,
        E::InvalidFormat => 7,
        E::Sink => 8,
        _ => 9,
    }
}
pub(crate) fn from_wire(code: u32) -> E {
    match code {
        1 => E::Changed,
        2 => E::InvalidLength,
        3 => E::Limit,
        4 => E::NotLocalFile,
        5 => E::Timeout,
        6 => E::Cancelled,
        7 => E::InvalidFormat,
        8 => E::Sink,
        _ => E::Codec,
    }
}

pub fn helper_entry() -> i32 {
    // A killed parent normally closes both sockets. An OS codec blocked before its next
    // write must not orphan a helper indefinitely: independently bound wall time as well.
    // No input, network, model loading, permission prompts, or app/log initialization.
    if std::env::args_os().count() != 1 {
        return 1;
    }
    // SAFETY: this is a dedicated child, not the app; SIGALRM only terminates this process.
    unsafe {
        let no_core = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::setrlimit(libc::RLIMIT_CORE, &no_core) != 0 {
            return 1;
        }
        libc::signal(libc::SIGALRM, libc::SIG_DFL);
        let mut s = std::mem::MaybeUninit::uninit();
        libc::sigemptyset(s.as_mut_ptr());
        let mut s = s.assume_init();
        libc::sigaddset(&mut s, libc::SIGALRM);
        if libc::pthread_sigmask(libc::SIG_UNBLOCK, &s, std::ptr::null_mut()) != 0 {
            return 1;
        }
        libc::alarm(native::MAX_TIME.as_secs() as u32 + 5);
    }
    let Ok(file) = fd::receive(0) else {
        return 1;
    };
    let mut output = std::io::stdout().lock();
    if output.write_all(protocol::MAGIC).is_err() {
        return 1;
    }
    let result = native::decode_file(file, Limits::default(), &AtomicBool::new(false), |pcm| {
        protocol::chunk(&mut output, pcm)
    });
    let (tag, end) = match result {
        Ok(n) => (0u32, n.to_le_bytes().to_vec()),
        Err(e) => (u32::MAX, wire_err(e).to_le_bytes().to_vec()),
    };
    if output
        .write_all(&tag.to_le_bytes())
        .and_then(|()| output.write_all(&end))
        .and_then(|()| output.flush())
        .is_err()
        || tag != 0
    {
        1
    } else {
        0
    }
}

pub fn decode_isolated(
    selection: &Selection,
    cancel: &AtomicBool,
    sink: impl FnMut(&[i16]) -> Result<(), E>,
) -> Result<u64, E> {
    let start = Instant::now();
    let check = || check_time(start, native::MAX_TIME, cancel);
    check()?;
    let verified = Helper::locate(&check)?;
    let (file, before) = selection.open_input()?;
    let result = supervise(
        &verified.path,
        &file,
        &check,
        |p| verified.verify_peer(p, &check),
        sink,
    );
    check()?;
    // The original confirmed descriptor remained pinned; replacement or mutation cannot
    // turn a partial decode into successful ASR input.
    if native::stamp(&file)? != before {
        return Err(E::Changed);
    }
    result
}
fn check_time(start: Instant, limit: Duration, cancel: &AtomicBool) -> Result<(), E> {
    if cancel.load(Ordering::Acquire) {
        Err(E::Cancelled)
    } else if start.elapsed() >= limit {
        Err(E::Timeout)
    } else {
        Ok(())
    }
}

fn supervise(
    path: &Path,
    file: &File,
    check: &impl Fn() -> Result<(), E>,
    authenticate: impl FnOnce(i32) -> Result<(), E>,
    sink: impl FnMut(&[i16]) -> Result<(), E>,
) -> Result<u64, E> {
    check()?;
    let (mut wire, child_socket) = UnixStream::pair().map_err(|_| E::Io)?;
    let mut child =
        OwnedChild::start(path, &child_socket, &child_socket).map_err(|_| E::HelperUnavailable)?;
    drop(child_socket);
    authenticate(child.pid()?)?;
    check()?;
    // No audio FD at exec time. Pass it only when the *live PID* matches the helper
    // CDHash required by this app; replacement between validation and spawn fails closed.
    // SO_NOSIGPIPE protects the app if the helper exits before receiving the descriptor.
    let on: libc::c_int = 1;
    if unsafe {
        libc::setsockopt(
            wire.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            std::ptr::from_ref(&on).cast(),
            std::mem::size_of_val(&on) as _,
        )
    } != 0
    {
        return Err(E::Io);
    }
    fd::send(wire.as_raw_fd(), file)?;
    wire.set_nonblocking(true).map_err(|_| E::Io)?;
    let mut read = |buf: &mut [u8]| -> Result<usize, E> {
        loop {
            check()?;
            match wire.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    let mut pollfd = libc::pollfd {
                        fd: wire.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    if unsafe { libc::poll(&mut pollfd, 1, 15) } < 0
                        && std::io::Error::last_os_error().kind() != ErrorKind::Interrupted
                    {
                        return Err(E::Io);
                    }
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => return Err(E::Io),
            }
        }
    };
    let frames = protocol::read(
        |mut buf| {
            while !buf.is_empty() {
                let n = read(buf)?;
                if n == 0 {
                    return Err(E::Codec);
                }
                buf = &mut buf[n..];
            }
            Ok(())
        },
        sink,
    )?;
    if read(&mut [0])? != 0 {
        return Err(E::Codec);
    }
    loop {
        check()?;
        if let Some(status) = child.try_status()? {
            if !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0 {
                return Err(E::Codec);
            }
            return Ok(frames);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        fs,
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        path::PathBuf,
        sync::atomic::AtomicU64,
    };

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            static ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "murmur-codec-peer-{}-{}",
                std::process::id(),
                ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
        fn run(
            &self,
            script: &str,
            limit: Duration,
            cancel_after: Option<Duration>,
            fail_auth: bool,
            sink: impl FnMut(&[i16]) -> Result<(), E>,
        ) -> Result<u64, E> {
            let bin = self.0.join("test-peer");
            fs::write(&bin, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
            let input = File::open("/dev/null").unwrap();
            let start = Instant::now();
            let cancel = AtomicBool::new(false);
            let pid = Cell::new(None);
            let check = || {
                if cancel_after.is_some_and(|t| start.elapsed() >= t) {
                    cancel.store(true, Ordering::Release);
                }
                check_time(start, limit, &cancel)
            };
            let r = supervise(
                &bin,
                &input,
                &check,
                |p| {
                    pid.set(Some(p));
                    if fail_auth {
                        Err(E::HelperUnavailable)
                    } else {
                        Ok(())
                    }
                },
                sink,
            );
            if let Some(pid) = pid.get() {
                let mut status = 0;
                assert_eq!(
                    unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) },
                    -1
                );
                assert_eq!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::ECHILD),
                    "helper must have been reaped on every path"
                );
            }
            r
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    const VALID: &str = r#"printf 'MPCM1LE\000\001\000\000\000\042\000\000\000\000\000\001\000\000\000\000\000\000\000'"#;
    #[test]
    fn full_terminal_eof_and_success_exit_required() {
        let t = Temp::new();
        let timeout = Duration::from_secs(3);
        let run = |extra: &str, status: usize| {
            let cmd = format!("read -r -n 1 ignored\n{VALID}\n{extra}\nexit {status}");
            t.run(&cmd, timeout, None, false, |s| {
                assert_eq!(s, &[34]);
                Ok(())
            })
        };
        assert_eq!(run(":", 0), Ok(1));
        assert!(run("printf x", 0).is_err());
        assert!(run(":", 7).is_err());
        for cmd in [
            r#"printf 'MPCM1LE\000\001\000\000\000\042\000'"#,
            r#"printf 'MPCM2LE\000'"#,
            r#"printf 'MPCM1LE\000\001\040\000\000'"#,
            r#"printf 'MPCM1LE\000\000\000\000\000\050\000\000\000\000\000\000\000'"#,
        ] {
            assert!(
                t.run(
                    &format!("read -r -n 1 ignored\n{cmd}"),
                    timeout,
                    None,
                    false,
                    |_| Ok(())
                )
                .is_err()
            );
        }
    }
    #[test]
    fn silent_partial_and_post_terminal_stalls_reap_only_owned_child() {
        let t = Temp::new();
        let timeout = Duration::from_millis(180);
        for prefix in [
            ":".to_owned(),
            "printf 'MPCM1LE\\000'".to_owned(),
            VALID.to_owned(),
        ] {
            let cmd = format!("read -r -n 1 ignored\n{prefix}\nwhile :; do :; done");
            assert_eq!(
                t.run(&cmd, timeout, None, false, |_| Ok(())),
                Err(E::Timeout)
            );
        }
        assert_eq!(
            t.run(
                "while :; do :; done",
                Duration::from_secs(5),
                Some(Duration::from_millis(50)),
                false,
                |_| Ok(())
            ),
            Err(E::Cancelled)
        );
        assert_eq!(
            t.run(
                "while :; do :; done",
                Duration::from_secs(5),
                None,
                true,
                |_| Ok(())
            ),
            Err(E::HelperUnavailable)
        );
    }
    #[test]
    fn unlisted_fd_is_closed_and_no_parent_environment_or_cwd_is_inherited() {
        let t = Temp::new();
        let f = File::open("/dev/null").unwrap();
        // Deliberately inheritable sentinel; do not mutate process environ in a threaded test.
        let inherited = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_DUPFD, 128) };
        assert!(inherited >= 128);
        let cmd = format!(
            "read -r -n 1 ignored\n[ ! -e /dev/fd/{inherited} ] && [ -z \"$HOME\" ] && [ \"$PWD\" = / ] || exit 12\n{VALID}"
        );
        let result = t.run(&cmd, Duration::from_secs(3), None, false, |_| Ok(()));
        unsafe {
            libc::close(inherited);
        }
        assert_eq!(result, Ok(1));
    }
}
