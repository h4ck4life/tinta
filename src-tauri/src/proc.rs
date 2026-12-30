//! Child process creation shared by every backend command.

use std::ffi::{OsStr, OsString};
use std::process::Command;
use std::sync::OnceLock;

/// The program search path. An app opened from Finder or a desktop launcher gets only the system
/// folders, so tools installed with Homebrew, Cargo or npm are looked up where the user's shell
/// would find them.
pub fn search_path() -> &'static OsStr {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let own = std::env::var_os("PATH").unwrap_or_default();
        if cfg!(windows) || cfg!(test) {
            return own;
        }
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        let usual = ["/opt/homebrew/bin", "/usr/local/bin"].map(std::path::PathBuf::from);
        let from_shell = if from_terminal() { None } else { shell_path() };
        let usual = usual.into_iter().chain([".cargo/bin", ".local/bin", "go/bin"].map(|dir| home.join(dir)));
        merge_paths(&own, from_shell.as_deref(), usual.filter(|dir| dir.is_dir()))
    })
}

fn from_terminal() -> bool {
    std::env::var_os("SHLVL").is_some() || std::env::var_os("TERM").is_some()
}

fn merge_paths(own: &OsStr, shell: Option<&str>, usual: impl Iterator<Item = std::path::PathBuf>) -> OsString {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    let shell = shell.map(std::env::split_paths).into_iter().flatten();
    for dir in shell.chain(std::env::split_paths(own)).chain(usual) {
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| own.to_os_string())
}

/// Asks the login shell for its PATH, giving up after a few seconds.
fn shell_path() -> Option<String> {
    use std::io::Read;
    const MARK: &str = "__tinta_path__";
    let shell = std::env::var_os("SHELL")?;
    let mut child = Command::new(shell)
        .args(["-ilc", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = send.send(bytes);
    });
    let answer = receive.recv_timeout(std::time::Duration::from_secs(3)).ok();
    let _ = child.kill();
    let _ = child.wait();
    // Startup files may print other things around the answer.
    let answer = String::from_utf8(answer?).ok()?;
    let path = answer.split(MARK).nth(1)?;
    // fish joins with spaces unless the variable is quoted, which it is above.
    (!path.is_empty()).then(|| path.to_string())
}

/// `Command::new` that never flashes a console window from the Windows GUI build.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    command.env("PATH", search_path());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn shell_folders_come_first_and_appear_once() {
        let merged = merge_paths(
            OsStr::new("/usr/bin:/bin"),
            Some("/opt/homebrew/bin:/usr/bin:relative"),
            ["/opt/homebrew/bin", "/home/me/.cargo/bin"].into_iter().map(Into::into),
        );
        assert_eq!(merged, "/opt/homebrew/bin:/usr/bin:/bin:/home/me/.cargo/bin");
    }

    #[test]
    fn the_login_shell_reports_its_path() {
        if std::env::var_os("SHELL").is_some() {
            assert!(shell_path().is_some_and(|path| path.contains("/bin")));
        }
    }
}
