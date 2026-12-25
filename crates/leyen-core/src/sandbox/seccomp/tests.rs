use super::*;

/// Every instruction is 8 bytes, and the program ends in the three returns.
#[test]
fn the_filter_is_a_well_formed_instruction_array() {
    let bytes = filter_bytes();
    assert_eq!(bytes.len() % 8, 0);
    let instructions = bytes.len() / 8;
    assert!(instructions > 3 * REFUSED_EPERM.len());
    let last_three = &bytes[bytes.len() - 24..];
    for chunk in last_three.chunks(8) {
        assert_eq!(u16::from_ne_bytes([chunk[0], chunk[1]]), RET_K);
    }
}

/// Applying the real filter must refuse the listed calls and nothing else.
/// Runs in a forked child, which the filter then outlives only as long as
/// the check takes.
#[test]
fn the_filter_refuses_the_listed_calls_and_allows_the_rest() {
    let bytes = filter_bytes();
    let program = libc::sock_fprog {
        len: (bytes.len() / 8) as u16,
        filter: bytes.as_ptr() as *mut libc::sock_filter,
    };

    // SAFETY: the child calls only async-signal-safe functions and leaves
    // with `_exit`, never returning into the test harness.
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        unsafe {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                libc::_exit(10);
            }
            if libc::syscall(
                libc::SYS_seccomp,
                1, // SECCOMP_SET_MODE_FILTER
                0,
                &program as *const libc::sock_fprog,
            ) != 0
            {
                libc::_exit(11);
            }
            // bpf(2): refused with EPERM.
            if libc::syscall(libc::SYS_bpf, 0, 0, 0) != -1 || errno() != libc::EPERM {
                libc::_exit(12);
            }
            // io_uring_setup(2): refused as not implemented.
            if libc::syscall(libc::SYS_io_uring_setup, 0, 0) != -1 || errno() != libc::ENOSYS {
                libc::_exit(13);
            }
            // ptrace(2) stays reachable: wineserver needs it. PTRACE_PEEKDATA
            // on no process fails with ESRCH; what it must never be is the
            // filter's EPERM.
            if libc::syscall(libc::SYS_ptrace, 2, 0, 0, 0) == -1 && errno() == libc::EPERM {
                libc::_exit(14);
            }
            // An ordinary call is untouched.
            if libc::syscall(libc::SYS_getpid) <= 0 {
                libc::_exit(15);
            }
            libc::_exit(0);
        }
    }

    let mut status = 0;
    // SAFETY: waiting on the child just forked.
    unsafe { libc::waitpid(pid, &mut status, 0) };
    let exited = libc::WIFEXITED(status);
    let code = libc::WEXITSTATUS(status);
    assert!(
        exited && code == 0,
        "child reported {code} (exited {exited})"
    );
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}
