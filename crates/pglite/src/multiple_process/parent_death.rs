use std::path::Path;

#[cfg(target_os = "linux")]
pub(crate) fn arm_pdeathsig(cmd: &mut std::process::Command) {
    use std::os::unix::process::CommandExt;
    let host_pid = std::process::id();
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // A subreaper adopts orphans, so "parent died first" is a changed
            // parent, not parent 1.
            if libc::getppid() != host_pid as libc::pid_t {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn arm_pdeathsig(_cmd: &mut std::process::Command) {}

#[cfg(target_os = "macos")]
pub(crate) struct ParentDeathGuard {
    write_fd: std::os::unix::io::RawFd,
}

#[cfg(target_os = "macos")]
impl ParentDeathGuard {
    pub(crate) fn arm(data_dir: &Path, postmaster_pid: i32) -> std::io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;

        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        for fd in fds {
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
        let pidfile = data_dir.join("postmaster.pid");
        let pidfile_bytes = pidfile.as_os_str().as_bytes();
        if pidfile_bytes.len() >= 1023 {
            for fd in fds {
                unsafe { libc::close(fd) };
            }
            return Err(std::io::Error::other("postmaster.pid path is too long"));
        }
        let mut pidfile_c = [0u8; 1024];
        pidfile_c[..pidfile_bytes.len()].copy_from_slice(pidfile_bytes);

        let supervisor = unsafe { libc::fork() };
        if supervisor == 0 {
            unsafe { libc::close(fds[1]) };
            supervisor_loop(fds[0], postmaster_pid, &pidfile_c);
            unsafe { libc::_exit(0) };
        }
        if supervisor < 0 {
            let err = std::io::Error::last_os_error();
            for fd in fds {
                unsafe { libc::close(fd) };
            }
            return Err(err);
        }
        unsafe { libc::close(fds[0]) };
        Ok(Self { write_fd: fds[1] })
    }
}

#[cfg(target_os = "macos")]
impl Drop for ParentDeathGuard {
    fn drop(&mut self) {
        unsafe { libc::close(self.write_fd) };
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
#[derive(Default)]
pub(crate) struct ParentDeathGuard;

#[cfg(all(unix, not(target_os = "macos")))]
impl ParentDeathGuard {
    pub(crate) fn arm(_data_dir: &Path, _postmaster_pid: i32) -> std::io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(target_os = "macos")]
fn supervisor_loop(read_fd: i32, pid: i32, pidfile_c: &[u8; 1024]) {
    loop {
        let mut pollfd = libc::pollfd {
            fd: read_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pollfd, 1, 500) };
        if rc > 0 && (pollfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            terminate_postmaster(pid, pidfile_c);
            return;
        }
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return;
            }
        }
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
    }
}

#[cfg(target_os = "macos")]
fn terminate_postmaster(pid: i32, pidfile_c: &[u8; 1024]) {
    if unsafe { libc::kill(pid, 0) } != 0 {
        return;
    }
    let fd = unsafe { libc::open(pidfile_c.as_ptr().cast(), libc::O_RDONLY) };
    if fd < 0 {
        return;
    }
    let mut buf = [0u8; 64];
    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
    unsafe { libc::close(fd) };
    if n <= 0 {
        return;
    }
    let mut recorded: i64 = 0;
    let mut valid = true;
    for &byte in &buf[..n as usize] {
        if byte == b'\n' {
            break;
        }
        if byte.is_ascii_digit() {
            recorded = recorded * 10 + i64::from(byte - b'0');
        } else {
            valid = false;
            break;
        }
    }
    if !valid || recorded != i64::from(pid) {
        return;
    }
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    for _ in 0..50 {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
        unsafe { libc::usleep(100_000) };
    }
    unsafe { libc::kill(pid, libc::SIGKILL) };
}
