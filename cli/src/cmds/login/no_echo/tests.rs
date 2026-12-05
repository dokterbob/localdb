//! `EchoOff` against a real pseudo-terminal: echo goes off for the guard's
//! lifetime and the original settings come back on drop.

use super::EchoOff;

fn lflag(fd: libc::c_int) -> libc::tcflag_t {
    let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: valid out-pointer; checked for success before use.
    assert_eq!(unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) }, 0);
    // SAFETY: `tcgetattr` succeeded.
    unsafe { termios.assume_init() }.c_lflag
}

#[test]
fn echo_is_off_while_the_guard_lives_and_restored_after() {
    let (mut controller, mut terminal) = (-1, -1);
    // SAFETY: valid out-pointers; null name/termios/winsize are allowed.
    let opened = unsafe {
        libc::openpty(
            &mut controller,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "openpty failed");

    let before = lflag(terminal);
    assert_ne!(before & libc::ECHO, 0, "a fresh pty echoes");

    let guard = EchoOff::on(terminal).expect("turn echo off");
    let during = lflag(terminal);
    assert_eq!(during & libc::ECHO, 0, "echo must be off while reading");
    assert_ne!(during & libc::ECHONL, 0, "the final newline still echoes");
    assert_ne!(during & libc::ICANON, 0, "line editing stays on");
    drop(guard);

    assert_eq!(lflag(terminal), before, "settings must be restored on drop");

    // SAFETY: both fds came from `openpty` and are closed exactly once.
    unsafe {
        libc::close(terminal);
        libc::close(controller);
    }
}

#[test]
fn a_non_terminal_fd_is_an_error() {
    let file = tempfile::tempfile().expect("temp file");
    let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
    assert!(EchoOff::on(fd).is_err());
}
