//! Error messages people can act on.
//!
//! A command's error is a full sentence that says why, without the technical text. That may follow
//! as details, which the interface shows only on request.

use std::io::{Error, ErrorKind};

/// Why reading or writing did not work. Goes by the kind of error, as the system's own text may be
/// in any language.
pub fn why(e: &Error) -> String {
    // Another program has the file open, or a part of it.
    if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
        return "Another program is using it. Close it there, then try again.".into();
    }
    let known = match e.kind() {
        ErrorKind::NotFound => "It no longer exists. It may have been moved, renamed or deleted.",
        ErrorKind::PermissionDenied => "You do not have permission. It may be read-only or belong to someone else.",
        ErrorKind::ReadOnlyFilesystem => "This disk is read-only.",
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => "The disk is full. Free some space, then try again.",
        ErrorKind::AlreadyExists => "Something with this name already exists.",
        ErrorKind::NotADirectory => "Part of the path is a file, not a folder.",
        ErrorKind::IsADirectory => "It is a folder, not a file.",
        ErrorKind::InvalidFilename => "This name is too long or has characters that are not allowed.",
        ErrorKind::ResourceBusy => "Another program is using it. Close it there, then try again.",
        ErrorKind::TimedOut => "The disk took too long to answer. If it is a network drive, check the connection.",
        _ => return detailed("The system reported a problem.", e),
    };
    known.into()
}

pub fn detailed(plain: &str, technical: impl std::fmt::Display) -> String {
    format!("{plain}\nDetails: {technical}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_errors_are_told_in_plain_words() {
        let missing = std::fs::read("/no/such/file").unwrap_err();
        assert!(why(&missing).starts_with("It no longer exists."));
        for kind in [ErrorKind::PermissionDenied, ErrorKind::StorageFull, ErrorKind::IsADirectory] {
            let text = why(&Error::from(kind));
            assert!(text.ends_with('.') && !text.contains("os error") && !text.contains('\n'), "{text}");
        }
        assert_eq!(why(&Error::other("odd 42")), "The system reported a problem.\nDetails: odd 42");
    }
}
