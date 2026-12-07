//! Validation of user names: the single rule every path that creates a user
//! applies — admin-created users, invitees redeeming an `open` invite, and
//! the name a `closed`-invite requester asks for (specs/05-surfaces.md
//! §3.1).

use ulid::Ulid;

use crate::Error;

/// The longest user name accepted, in characters (not bytes). Long enough
/// for any real display name, short enough that a name cannot flood the
/// admin's `invite requests` or `user list` output.
pub const MAX_USER_NAME_CHARS: usize = 64;

/// Validate a user name and return it trimmed of surrounding whitespace —
/// the form that is stored.
///
/// Rejected, as `InvalidRequest`:
/// - an empty (or all-whitespace) name;
/// - a name containing a control character (`char::is_control`), which a
///   terminal would interpret rather than print when an admin lists users
///   or pending requests;
/// - a name longer than [`MAX_USER_NAME_CHARS`];
/// - a name that parses as a ULID, the shape of every user ID: routes that
///   accept "a user name or ID" could otherwise resolve one user's name to
///   another user's ID;
/// - `.` or `..`: as the `{user}` path segment of a grant route, URL
///   normalisation resolves either as a dot-segment (even percent-encoded),
///   so a user so named could be granted a store but never have it revoked.
pub fn validate_user_name(name: &str) -> Result<&str, Error> {
    let name = name.trim();
    let reject = |message: &str| {
        Err(Error::InvalidRequest {
            message: message.to_string(),
        })
    };
    if name.is_empty() {
        return reject("user name must not be empty");
    }
    if name.chars().any(char::is_control) {
        return reject("user name must not contain control characters");
    }
    if name.chars().count() > MAX_USER_NAME_CHARS {
        return Err(Error::InvalidRequest {
            message: format!("user name must be at most {MAX_USER_NAME_CHARS} characters"),
        });
    }
    if Ulid::from_string(name).is_ok() {
        return reject("user name must not have the shape of a user id");
    }
    if name == "." || name == ".." {
        return reject("user name must not be '.' or '..'");
    }
    Ok(name)
}

#[cfg(test)]
mod tests;
