//! Job cancellation is cooperative while native work owns resources. Once the
//! job has dropped them, restore ordinary shell signals even on blocked output.
use super::Failure;
use std::io::{self, Write};
use std::sync::atomic::{AtomicI32, Ordering};

static SIGNAL: AtomicI32 = AtomicI32::new(0);

pub(super) fn pending() -> Option<Failure> {
    match SIGNAL.load(Ordering::Relaxed) {
        libc::SIGINT => Some((130, "File transcription interrupted.")),
        libc::SIGTERM => Some((143, "File transcription terminated.")),
        _ => None,
    }
}

fn dispositions(handler: libc::sighandler_t) -> Result<(), Failure> {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let mut a: libc::sigaction = unsafe { std::mem::zeroed() };
        a.sa_sigaction = handler;
        if unsafe { libc::sigemptyset(&mut a.sa_mask) } != 0
            || unsafe { libc::sigaction(signal, &a, std::ptr::null_mut()) } != 0
        {
            return Err((1, "Could not configure cancellation."));
        }
    }
    Ok(())
}

pub(super) fn handle_job_signals() -> Result<(), Failure> {
    extern "C" fn stop(signal: i32) {
        SIGNAL.store(signal, Ordering::Relaxed);
    }
    dispositions(stop as *const () as usize)
}

pub(super) fn publish(turns: Vec<String>) -> Result<(), Failure> {
    // A stalled pipe can be blocked inside write(2) forever. A flag check before
    // writing alone is insufficient: let the kernel terminate us during delivery.
    // A signal caught just before this handoff must suppress output, too.
    dispositions(libc::SIG_DFL)?;
    if let Some(reason) = pending() {
        return Err(reason);
    }
    let mut out = io::BufWriter::new(io::stdout().lock());
    for turn in turns {
        writeln!(out, "{turn}").map_err(|_| (1, "Could not write transcript."))?;
    }
    out.flush().map_err(|_| (1, "Could not write transcript."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::{fd::AsRawFd, unix::process::ExitStatusExt};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    #[test]
    fn signal_interrupts_stalled_delivery() {
        const MARK: &str = "MURMUR_TEST_STALLED_STDOUT";
        if std::env::var_os(MARK).is_some() {
            handle_job_signals().unwrap();
            publish(vec!["x".repeat(8 * 1024 * 1024)]).unwrap();
            return;
        }
        for sig in [libc::SIGINT, libc::SIGTERM] {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .args(["signal_interrupts_stalled_delivery", "--nocapture"])
                .env(MARK, "1")
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut available: libc::c_int = 0;
            while available < 4096 && Instant::now() < deadline {
                // macOS FIONREAD reports the number of bytes in this pipe. Never
                // drain it: the much larger text cannot finish writing.
                assert_eq!(
                    unsafe { libc::ioctl(stdout.as_raw_fd(), libc::FIONREAD, &mut available) },
                    0
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            if available < 4096 {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child did not reach the output handoff");
            }
            assert_eq!(unsafe { libc::kill(child.id() as i32, sig) }, 0);
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(status) = child.try_wait().unwrap() {
                    assert_eq!(status.signal(), Some(sig));
                    break;
                }
                if Instant::now() >= until {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("signal did not interrupt output");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
