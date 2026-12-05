//! Read one line from a terminal on stdin with echo turned off, so a secret
//! typed or pasted there never lands on screen or in the scrollback.
//!
//! This works on stdin alone: where stderr goes (a terminal, a log file) has
//! no bearing on whether the input is echoed. Line editing stays with the
//! terminal — canonical mode on Unix, the console's line input on Windows —
//! so backspace edits the hidden line as it would a visible one.

use std::io::BufRead as _;

/// Read the first line of stdin with echo off for the duration of the read.
/// Stdin must be a terminal (a console on Windows); echo is restored even if
/// the read fails.
pub(super) fn read_stdin_line_without_echo() -> std::io::Result<String> {
    let guard = EchoOff::stdin()?;
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    drop(guard);
    // The Enter that ended the line was not echoed either (Windows) or was
    // echoed as a bare newline (Unix, `ECHONL`); either way the cursor must
    // not stay on the prompt line for whatever is printed next.
    #[cfg(windows)]
    eprintln!();
    read.map(|_| line)
}

#[cfg(unix)]
pub(super) use unix::EchoOff;
#[cfg(windows)]
use windows::EchoOff;

#[cfg(unix)]
mod unix {
    use std::os::fd::{AsRawFd as _, RawFd};

    /// Echo turned off on a terminal fd; the original settings come back on
    /// drop.
    pub(in crate::cmds::login) struct EchoOff {
        fd: RawFd,
        original: libc::termios,
    }

    impl EchoOff {
        pub(in crate::cmds::login) fn stdin() -> std::io::Result<Self> {
            Self::on(std::io::stdin().as_raw_fd())
        }

        pub(in crate::cmds::login) fn on(fd: RawFd) -> std::io::Result<Self> {
            let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
            // SAFETY: `termios` is a valid out-pointer for `tcgetattr`, which
            // fully initialises it on success.
            if unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: `tcgetattr` succeeded, so `termios` is initialised.
            let original = unsafe { termios.assume_init() };
            let mut silent = original;
            // Hide every character but still echo the final newline, so the
            // next line of output starts on a fresh line.
            silent.c_lflag &= !libc::ECHO;
            silent.c_lflag |= libc::ECHONL;
            // `TCSANOW`, not `TCSAFLUSH`: a token pasted the moment the
            // prompt appeared must not be discarded.
            // SAFETY: `silent` is a valid, initialised `termios`.
            if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &silent) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self { fd, original })
        }
    }

    impl Drop for EchoOff {
        fn drop(&mut self) {
            // SAFETY: `original` is the initialised state `tcgetattr` read.
            // Nothing useful can be done with a failure here.
            unsafe {
                libc::tcsetattr(self.fd, libc::TCSANOW, &self.original);
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::os::windows::io::AsRawHandle as _;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, SetConsoleMode, CONSOLE_MODE, ENABLE_ECHO_INPUT,
    };

    /// Echo turned off on the stdin console; the original mode comes back
    /// on drop. Line input stays on, so the console itself handles
    /// backspace and the line is returned on Enter.
    pub(super) struct EchoOff {
        handle: HANDLE,
        original: CONSOLE_MODE,
    }

    impl EchoOff {
        pub(super) fn stdin() -> std::io::Result<Self> {
            let handle = std::io::stdin().as_raw_handle() as HANDLE;
            let mut original: CONSOLE_MODE = 0;
            // SAFETY: `handle` is this process's stdin handle and
            // `original` a valid out-pointer.
            if unsafe { GetConsoleMode(handle, &mut original) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: as above; only the echo bit changes.
            if unsafe { SetConsoleMode(handle, original & !ENABLE_ECHO_INPUT) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self { handle, original })
        }
    }

    impl Drop for EchoOff {
        fn drop(&mut self) {
            // SAFETY: restores the mode read from the same handle.
            unsafe {
                SetConsoleMode(self.handle, self.original);
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
