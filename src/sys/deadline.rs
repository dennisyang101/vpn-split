//! Parent-enforced command deadlines for bounded diagnostics.
use super::{Out, Sys};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub struct DeadlineSys<'a> {
    pub inner: &'a dyn Sys,
    pub deadline: Instant,
}

impl Sys for DeadlineSys<'_> {
    fn run(&self, prog: &str, args: &[&str]) -> io::Result<Out> {
        self.inner.run_until(prog, args, &[], self.deadline)
    }

    fn run_env(&self, prog: &str, args: &[&str], remove_env: &[&str]) -> io::Result<Out> {
        self.inner.run_until(prog, args, remove_env, self.deadline)
    }
}

pub(super) fn check(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "diagnostic deadline exceeded",
        ))
    } else {
        Ok(())
    }
}

struct Reap(Child);
impl Drop for Reap {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn run(
    prog: &str,
    args: &[&str],
    remove_env: &[&str],
    deadline: Instant,
) -> io::Result<Out> {
    check(deadline)?;
    let mut command = Command::new(prog);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for key in remove_env {
        command.env_remove(key);
    }
    // Keep the existing process group so UI cancellation still reaches this command.
    let mut child = Reap(command.spawn()?);
    let mut stdout = child
        .0
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing command stdout"))?;
    let fd = stdout.as_raw_fd();
    // SAFETY: stdout owns a live pipe descriptor. Preserve its flags while enabling nonblocking reads.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let mut output = Vec::new();
    let mut eof = false;
    loop {
        check(deadline)?;
        let mut buffer = [0; 4096];
        match stdout.read(&mut buffer) {
            Ok(0) => eof = true,
            Ok(n) => {
                if output.len() + n > 65_536 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "diagnostic output too large",
                    ));
                }
                output.extend_from_slice(&buffer[..n]);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
        if let Some(status) = child.0.try_wait()? {
            if eof {
                check(deadline)?;
                return Ok(Out {
                    ok: status.success(),
                    stdout: String::from_utf8_lossy(&output).into_owned(),
                });
            }
        }
        std::thread::sleep(
            Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::RealSys;

    #[test]
    fn parent_deadline_stops_a_command_without_its_own_timeout() {
        let start = Instant::now();
        let error = RealSys
            .run_until(
                "/bin/sleep",
                &["2"],
                &[],
                start + Duration::from_millis(100),
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn expired_deadline_does_not_spawn_a_command() {
        let error = RealSys
            .run_until("/nonexistent-command", &[], &[], Instant::now())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn bounded_command_preserves_stdout_status_and_environment_removal() {
        let out = RealSys
            .run_until(
                "/usr/bin/printenv",
                &["PATH"],
                &["PATH"],
                Instant::now() + Duration::from_secs(2),
            )
            .unwrap();
        assert!(!out.ok);
        assert!(out.stdout.is_empty());
        let out = RealSys
            .run_until(
                "/usr/bin/printf",
                &["complete result"],
                &[],
                Instant::now() + Duration::from_secs(2),
            )
            .unwrap();
        assert!(out.ok);
        assert_eq!(out.stdout, "complete result");
    }
}
