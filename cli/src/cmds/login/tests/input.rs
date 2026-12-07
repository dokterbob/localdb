//! What `login` accepts before it contacts anything: the `--url` it is
//! given, and an invite token read from stdin (`--invite -`).

use super::*;

#[test]
fn a_plain_base_url_is_accepted_without_its_trailing_slash() {
    assert_eq!(
        checked_base_url("https://gw.example/team/", "--url").unwrap(),
        "https://gw.example/team"
    );
    assert_eq!(
        checked_base_url("http://127.0.0.1:7700", "--url").unwrap(),
        "http://127.0.0.1:7700"
    );
}

#[test]
fn a_url_with_user_info_query_or_fragment_is_a_usage_error_that_does_not_echo_it() {
    // Labels, not the URLs, in every failure message: some carry a password.
    for (case, url) in [
        ("password", "https://alice:hunter2@gw.example"),
        ("user name", "https://alice@gw.example"),
        ("query", "https://gw.example/?token=hunter2"),
        ("fragment", "https://gw.example/#hunter2"),
        ("scheme", "ftp://gw.example"),
        ("relative", "gw.example:7700"),
    ] {
        let Err(error) = checked_base_url(url, "--url") else {
            panic!("case {case}: the URL must be refused");
        };
        assert!(
            matches!(error, Error::InvalidRequest { .. }),
            "case {case}: expected invalid_request"
        );
        assert!(error.exit_code() == 2, "case {case}: expected exit 2");
        assert!(
            !error.to_string().contains("hunter2"),
            "case {case}: the error must not repeat the URL"
        );
    }
}

#[test]
fn the_invite_token_is_the_first_stdin_line_trimmed() {
    let token = read_invite_token(std::io::Cursor::new("  ldb_invite-token \nignored\n"))
        .expect("a token on the first line is read");
    assert!(
        token == "ldb_invite-token",
        "the token is the first line, trimmed"
    );
}

#[test]
fn an_empty_stdin_is_a_usage_error() {
    for input in ["", "\n", "   \n"] {
        // `let ... else`, not `unwrap_err`: a wrongly accepted token must
        // not be printed in the failure message.
        let Err(error) = read_invite_token(std::io::Cursor::new(input)) else {
            panic!("an empty stdin must be refused");
        };
        assert_eq!(error.exit_code(), 2, "{input:?}");
    }
}

/// A pseudo-terminal pair for the hidden-prompt tests: the controller end
/// (what a terminal emulator holds) and the terminal end's device path,
/// which the prompt opens as its terminal. Both fds close on drop.
#[cfg(unix)]
struct Pty {
    controller: std::fs::File,
    terminal: std::fs::File,
    path: String,
}

#[cfg(unix)]
impl Pty {
    fn open() -> Self {
        use std::os::fd::FromRawFd as _;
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
        let mut name = [0 as libc::c_char; 256];
        // SAFETY: `terminal` is an open pty fd and `name` a writable buffer
        // of the length passed.
        let named = unsafe { libc::ttyname_r(terminal, name.as_mut_ptr(), name.len()) };
        assert_eq!(named, 0, "ttyname_r failed");
        // SAFETY: `ttyname_r` succeeded, so `name` holds a NUL-terminated
        // string.
        let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
            .to_str()
            .expect("a pty path is UTF-8")
            .to_string();
        // SAFETY: both fds came from `openpty` and are owned only here.
        let (controller, terminal) = unsafe {
            (
                std::fs::File::from_raw_fd(controller),
                std::fs::File::from_raw_fd(terminal),
            )
        };
        Self {
            controller,
            terminal,
            path,
        }
    }

    fn echoes(&self) -> bool {
        use std::os::fd::AsRawFd as _;
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: valid out-pointer; checked for success before use.
        let got = unsafe { libc::tcgetattr(self.terminal.as_raw_fd(), termios.as_mut_ptr()) };
        assert_eq!(got, 0, "tcgetattr failed");
        // SAFETY: `tcgetattr` succeeded.
        unsafe { termios.assume_init() }.c_lflag & libc::ECHO != 0
    }

    /// Run the hidden prompt against this terminal, type `typed` once echo
    /// is off, and return its result with everything the terminal showed.
    fn prompt_and_type(&mut self, typed: &[u8]) -> (Result<String, Error>, String) {
        use std::io::{Read as _, Write as _};
        let path = self.path.clone();
        let reader = std::thread::spawn(move || {
            read_invite_token_from_terminal(
                rpassword::ConfigBuilder::new()
                    .input_file_path(path.clone())
                    .output_file_path(path)
                    .build(),
            )
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while self.echoes() {
            assert!(
                std::time::Instant::now() < deadline,
                "the prompt never turned echo off"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        self.controller.write_all(typed).unwrap();
        let result = reader.join().expect("the prompt thread must not panic");
        let mut shown = vec![0u8; 4096];
        let n = self.controller.read(&mut shown).unwrap();
        shown.truncate(n);
        (result, String::from_utf8_lossy(&shown).into_owned())
    }
}

/// On a terminal the token is typed at a prompt that never shows it, and
/// the terminal's echo setting is back afterwards.
#[cfg(unix)]
#[test]
fn a_terminal_token_is_read_at_a_hidden_prompt() {
    const TYPED: &str = "ldb_invite-typed-token";
    let mut pty = Pty::open();
    assert!(pty.echoes(), "a fresh pty echoes");

    let (result, shown) = pty.prompt_and_type(format!("{TYPED}\n").as_bytes());

    // `let ... else`, not `expect`/`assert_eq!`: neither the token nor what
    // the terminal showed is printed on failure.
    let Ok(token) = result else {
        panic!("a typed token must be read");
    };
    assert!(token == TYPED, "the typed line is the token");
    assert!(shown.contains("Invite token: "), "the prompt is shown");
    assert!(!shown.contains(TYPED), "the token must not be echoed");
    assert!(pty.echoes(), "echo must be restored after the prompt");
}

/// Enter at the hidden prompt with nothing typed is the same usage error
/// as an empty pipe.
#[cfg(unix)]
#[test]
fn an_empty_line_at_the_hidden_prompt_is_a_usage_error() {
    let mut pty = Pty::open();
    let (result, _) = pty.prompt_and_type(b"\n");
    let Err(error) = result else {
        panic!("an empty token must be refused");
    };
    assert_eq!(error.exit_code(), 2);
    assert!(pty.echoes(), "echo must be restored after the prompt");
}

/// A terminal that cannot be opened is a usage error that names the pipe
/// form, not a fallback to an echoing read.
#[test]
fn an_unusable_terminal_is_a_usage_error_naming_the_pipe_form() {
    let missing = tempfile::tempdir().unwrap().path().join("no-such-terminal");
    let missing = missing.to_str().unwrap().to_string();
    let Err(error) = read_invite_token_from_terminal(
        rpassword::ConfigBuilder::new()
            .input_file_path(missing)
            .output_discard()
            .build(),
    ) else {
        panic!("a missing terminal must be refused");
    };
    assert_eq!(error.exit_code(), 2);
    assert!(
        error.to_string().contains("| localdb login --invite -"),
        "{error}"
    );
}

#[test]
fn a_token_error_is_described_locally_not_by_the_server() {
    assert!(flow::token_error_message(Some("invalid_grant")).contains("expired"));
    assert_eq!(
        flow::token_error_message(Some("temporarily_unavailable")),
        "token exchange failed (temporarily_unavailable)"
    );
    for hostile in [
        "\u{1b}[2Jgo to evil.example",
        "Please re-enter your password at x",
    ] {
        assert_eq!(
            flow::token_error_message(Some(hostile)),
            "token exchange failed"
        );
    }
    assert_eq!(flow::token_error_message(None), "token exchange failed");
}

/// `LOCALDB_DAEMON_URL` is honoured like `--url`, before any config file is
/// loaded: here there is none at all, which the daemon probe would need.
#[tokio::test]
async fn the_daemon_url_env_override_needs_no_config_file() {
    let dir = TempDir::new().unwrap();
    let mut ctx = ctx_for(&dir);
    ctx.config = Some(dir.path().join("missing").join("config.yaml"));
    ctx.daemon_url = Some("http://127.0.0.1:7700/".to_string());

    assert_eq!(
        resolve_login_base_url(&ctx, None).await,
        "http://127.0.0.1:7700"
    );
    assert_eq!(
        resolve_login_base_url(&ctx, Some("https://gw.example")).await,
        "https://gw.example",
        "--url still wins over the environment"
    );
}

/// The OS login name stands in only for an omitted `--name`: an explicit
/// name that is blank, or fails the user-name rule some other way, is a
/// usage error even when the environment would supply a valid name.
#[test]
fn an_explicit_invalid_name_never_falls_back_to_the_os_login_name() {
    for (case, name) in [
        ("empty", ""),
        ("blank", "   "),
        ("control character", "al\u{7}ice"),
        ("user id shape", "01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        ("dot segment", ".."),
    ] {
        let Err(error) = resolve_requested_name_with(Some(name), || Some("alice".to_string()))
        else {
            panic!("case {case}: the explicit name must be refused");
        };
        assert!(
            matches!(error, Error::InvalidRequest { .. }),
            "case {case}: expected invalid_request"
        );
        assert!(error.exit_code() == 2, "case {case}: expected exit 2");
    }
}

#[test]
fn the_requested_name_is_the_trimmed_explicit_name_else_the_os_login_name() {
    let os_alice = || Some("alice".to_string());
    assert_eq!(
        resolve_requested_name_with(Some("  bob  "), os_alice).unwrap(),
        "bob"
    );
    assert_eq!(
        resolve_requested_name_with(None, os_alice).unwrap(),
        "alice"
    );
    assert_eq!(
        resolve_requested_name_with(None, || Some(" alice\t".to_string())).unwrap(),
        "alice"
    );
    for (case, os_name) in [("unset", None), ("blank", Some("  ".to_string()))] {
        let Err(error) = resolve_requested_name_with(None, || os_name) else {
            panic!("case {case}: with no name at all the login must be refused");
        };
        assert!(error.exit_code() == 2, "case {case}: expected exit 2");
    }
}
