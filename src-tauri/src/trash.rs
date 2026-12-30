//! Move files, directories and symlinks to the operating system's Trash / Recycle Bin.
//!
//! Backends (all std-only, no shell interpolation of the target path):
//!
//! - macOS: `/usr/bin/osascript -l JavaScript` calling Foundation's
//!   `NSFileManager.trashItemAtURL:resultingItemURL:error:`.
//! - Linux: `gio trash -- <path>`, falling back to `trash-put -- <path>`.
//! - Windows: PowerShell calling `Microsoft.VisualBasic.FileIO.FileSystem.DeleteFile` /
//!   `DeleteDirectory` with `SendToRecycleBin`; the path is passed through an environment
//!   variable.
//!
//! Setting `TINTA_TRASH_PROGRAM` to a non-empty path overrides the platform backend with that
//! executable, invoked as `<program> <absolute-path>`. Exit status 0 means success. This is
//! intended for tests and custom wrappers.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

const OVERRIDE_ENV: &str = "TINTA_TRASH_PROGRAM";

/// Returns whether this platform has a built-in Trash backend (macOS, Linux or Windows).
pub fn platform_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows"))
}

/// Moves `path` (a file, directory, or a symlink itself) to the system Trash / Recycle Bin.
///
/// The path must exist and have a file name. Filesystem roots, `.` / `..` paths, and the current
/// working directory or any of its ancestors are refused. The final component is never followed:
/// a symlink is moved, not its target. Relative paths are resolved against the current directory
/// and `..` components in the parent are normalized before the backend sees the path.
///
/// If `TINTA_TRASH_PROGRAM` is set and non-empty, that executable replaces the platform backend:
/// it is run as `TINTA_TRASH_PROGRAM <absolute-path>` and a zero exit status means success.
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    let override_program = std::env::var_os(OVERRIDE_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    move_to_trash_with_override(path, override_program.as_deref())
}

fn move_to_trash_with_override(path: &Path, override_program: Option<&Path>) -> Result<(), String> {
    let resolved = resolve_trash_target(path)?;
    match override_program {
        Some(program) => {
            let target = if cfg!(windows) {
                crate::paths::strip_verbatim_prefix(&resolved)
            } else {
                resolved
            };
            run_override(program, &target)
        }
        None => native_move_to_trash(&resolved),
    }
}

/// Validates `path` and turns it into an absolute path whose parent is canonicalized while the
/// final component is left untouched, so a symlink is trashed instead of its target.
fn resolve_trash_target(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("cannot move an empty path to the Trash".to_string());
    }
    let name = match path.components().next_back() {
        Some(std::path::Component::Normal(name))
            if !name.is_empty() && name != "." && name != ".." =>
        {
            name
        }
        _ => {
            return Err(format!(
                "refusing to move {} to the Trash: it has no file name (filesystem root, '.' or '..')",
                path.display()
            ));
        }
    };
    // On Windows a trailing `..` may survive in a component string after path normalization;
    // also reject any final path segment written literally as `.` or `..`.
    if let Some(last) = path.as_os_str().to_string_lossy().rsplit(['/', '\\']).next() {
        if last == "." || last == ".." {
            return Err(format!(
                "refusing to move {} to the Trash: it has no file name (filesystem root, '.' or '..')",
                path.display()
            ));
        }
    }
    fs::symlink_metadata(path).map_err(|err| {
        format!("cannot move {} to the Trash: {err}", path.display())
    })?;

    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => std::env::current_dir()
            .map_err(|err| format!("cannot determine the current directory: {err}"))?,
    };
    let canonical_parent = crate::paths::canonicalize(&parent);
    let resolved = canonical_parent.join(name);

    if resolved.parent().is_none() {
        return Err(format!(
            "refusing to move the filesystem root {} to the Trash",
            resolved.display()
        ));
    }
    let cwd = std::env::current_dir()
        .map_err(|err| format!("cannot determine the current directory: {err}"))?;
    let cwd = crate::paths::canonicalize(&cwd);
    let target_is_symlink = fs::symlink_metadata(&resolved)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false);
    match cwd_relation(&cwd, &resolved, target_is_symlink) {
        CwdRelation::None => {}
        CwdRelation::Cwd => {
            return Err(format!(
                "refusing to move the current working directory {} to the Trash",
                resolved.display()
            ));
        }
        CwdRelation::Ancestor => {
            return Err(format!(
                "refusing to move {} to the Trash: it is an ancestor of the current working directory {}",
                resolved.display(),
                cwd.display()
            ));
        }
    }
    Ok(resolved)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CwdRelation {
    None,
    Cwd,
    Ancestor,
}

/// Classifies how `target` relates to `cwd`. Symlinks are never considered equal to `cwd` or one
/// of its ancestors because they are trashed as links, not followed. On Unix the comparison uses
/// `(device, inode)` so case-insensitive filesystems (macOS) and alternative spellings of the
/// same directory are caught; Windows compares canonical components without case.
#[cfg(unix)]
fn cwd_relation(cwd: &Path, target: &Path, target_is_symlink: bool) -> CwdRelation {
    use std::os::unix::fs::MetadataExt;

    if target_is_symlink {
        return CwdRelation::None;
    }
    let Ok(target_meta) = fs::symlink_metadata(target) else {
        return CwdRelation::None;
    };
    let target_id = (target_meta.dev(), target_meta.ino());
    for ancestor in cwd.ancestors() {
        let Ok(meta) = fs::symlink_metadata(ancestor) else {
            continue;
        };
        if (meta.dev(), meta.ino()) == target_id {
            return if ancestor == cwd {
                CwdRelation::Cwd
            } else {
                CwdRelation::Ancestor
            };
        }
    }
    CwdRelation::None
}

#[cfg(windows)]
fn cwd_relation(cwd: &Path, target: &Path, target_is_symlink: bool) -> CwdRelation {
    if target_is_symlink {
        return CwdRelation::None;
    }
    let canonical = crate::paths::canonicalize(target);
    let fold = |path: &Path| -> Vec<String> {
        path.components()
            .map(|part| part.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let cwd_parts = fold(cwd);
    let target_parts = fold(&canonical);
    if target_parts.is_empty()
        || cwd_parts.len() < target_parts.len()
        || !cwd_parts.iter().zip(&target_parts).all(|(a, b)| a == b)
    {
        return CwdRelation::None;
    }
    if cwd_parts.len() == target_parts.len() {
        CwdRelation::Cwd
    } else {
        CwdRelation::Ancestor
    }
}

#[cfg(not(any(unix, windows)))]
fn cwd_relation(cwd: &Path, target: &Path, target_is_symlink: bool) -> CwdRelation {
    if target_is_symlink {
        return CwdRelation::None;
    }
    if cwd == target {
        CwdRelation::Cwd
    } else if cwd.starts_with(target) {
        CwdRelation::Ancestor
    } else {
        CwdRelation::None
    }
}

fn native_move_to_trash(path: &Path) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        trash_macos(path)
    } else if cfg!(target_os = "linux") {
        trash_linux(path)
    } else if cfg!(target_os = "windows") {
        trash_windows(path)
    } else {
        Err(format!(
            "moving items to the Trash is not supported on {} (set {OVERRIDE_ENV} to use a custom command)",
            std::env::consts::OS
        ))
    }
}

fn run_override(program: &Path, target: &Path) -> Result<(), String> {
    let metadata = fs::metadata(program).map_err(|err| {
        format!(
            "trash override program {} is not available: {err}",
            program.display()
        )
    })?;
    if !metadata.is_file() {
        return Err(format!(
            "trash override program {} is not a file",
            program.display()
        ));
    }
    let output = crate::proc::command(program).arg(target).output().map_err(|err| {
        format!(
            "failed to run trash override program {}: {err}",
            program.display()
        )
    })?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "trash override program {} failed for {}: {}",
            program.display(),
            target.display(),
            describe_failure(&output)
        ))
    }
}

fn describe_failure(output: &Output) -> String {
    let status = match output.status.code() {
        Some(code) => format!("exit status {code}"),
        None => format!("abnormal termination ({})", output.status),
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if !detail.is_empty() {
        return format!("{status}: {detail}");
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = stdout.trim();
    if !detail.is_empty() {
        return format!("{status}: {detail}");
    }
    status
}

// macOS: JXA's camelCase bridge does not expose `trashItemAtURL:resultingItemURL:error:` (it has
// two out parameters), so the raw Objective-C selector is invoked with nil output pointers; the
// boolean return value reports success. The path arrives as `argv[0]`, never interpolated into
// JavaScript source.
const MACOS_TRASH_SCRIPT: &str = r#"
ObjC.import('Foundation');
function run(argv) {
    if (argv.length !== 1 || !argv[0]) {
        throw new Error('expected exactly one path argument');
    }
    var url = $.NSURL.fileURLWithPath(argv[0]);
    var fm = $.NSFileManager.defaultManager;
    var moved = fm['trashItemAtURL:resultingItemURL:error:'](url, null, null);
    if (!moved) {
        throw new Error('NSFileManager could not move the item to the Trash: ' + argv[0]);
    }
}
"#;

fn trash_macos(path: &Path) -> Result<(), String> {
    let output = crate::proc::command("/usr/bin/osascript")
        .args(["-l", "JavaScript", "-e", MACOS_TRASH_SCRIPT, "--"])
        .arg(path)
        .output()
        .map_err(|err| format!("failed to run /usr/bin/osascript: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "could not move {} to the Trash: {}",
            path.display(),
            describe_failure(&output)
        ))
    }
}

fn trash_linux(path: &Path) -> Result<(), String> {
    let candidates: [(&str, &[&str]); 2] = [("gio", &["trash", "--"]), ("trash-put", &["--"])];
    let mut attempts = Vec::new();
    for (program, args) in candidates {
        match crate::proc::command(program).args(args).arg(path).output() {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => attempts.push(format!("{program}: {}", describe_failure(&output))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                attempts.push(format!("{program}: not found"));
            }
            Err(err) => attempts.push(format!("{program}: failed to start: {err}")),
        }
    }
    Err(format!(
        "could not move {} to the Trash ({})",
        path.display(),
        attempts.join("; ")
    ))
}

const WINDOWS_TRASH_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$p = $env:TINTA_TRASH_TARGET
try {
    if ([string]::IsNullOrEmpty($p)) { throw 'missing target path' }
    Add-Type -AssemblyName Microsoft.VisualBasic
    $attrs = [System.IO.File]::GetAttributes($p)
    $isDir = ($attrs -band [System.IO.FileAttributes]::Directory) -ne 0
    if ($isDir) {
        [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteDirectory($p, [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs, [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin, [Microsoft.VisualBasic.FileIO.UICancelOption]::ThrowException)
    } else {
        [Microsoft.VisualBasic.FileIO.FileSystem]::DeleteFile($p, [Microsoft.VisualBasic.FileIO.UIOption]::OnlyErrorDialogs, [Microsoft.VisualBasic.FileIO.RecycleOption]::SendToRecycleBin, [Microsoft.VisualBasic.FileIO.UICancelOption]::ThrowException)
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
exit 0
"#;

fn trash_windows(path: &Path) -> Result<(), String> {
    let target = crate::paths::strip_verbatim_prefix(path);
    let mut attempts = Vec::new();
    for shell in ["powershell", "pwsh"] {
        let output = crate::proc::command(shell)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                WINDOWS_TRASH_SCRIPT,
            ])
            .env("TINTA_TRASH_TARGET", &target)
            .output();
        match output {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                attempts.push(format!("{shell}: {}", describe_failure(&output)));
                // Only try the PowerShell 7 executable when Windows PowerShell is not installed.
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                attempts.push(format!("{shell}: not found"));
            }
            Err(err) => {
                attempts.push(format!("{shell}: failed to start: {err}"));
                break;
            }
        }
    }
    Err(format!(
        "could not move {} to the Trash ({})",
        path.display(),
        attempts.join("; ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::strip_verbatim_prefix;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let raw = std::env::temp_dir().join(format!(
                "tinta-trash-test-{}-{}-{}",
                std::process::id(),
                label,
                id
            ));
            let _ = fs::remove_dir_all(&raw);
            fs::create_dir_all(&raw).unwrap();
            TempDir {
                path: crate::paths::canonicalize_existing(&raw).unwrap(),
            }
        }

        fn join(&self, name: impl AsRef<Path>) -> PathBuf {
            self.path.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn missing_program(dir: &TempDir) -> PathBuf {
        dir.join("no-such-trash-program")
    }

    #[cfg(unix)]
    fn write_script(dir: &TempDir, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn rejects_empty_missing_root_and_cwd_paths() {
        let dir = TempDir::new("invalid");
        // Never let a validation regression reach a real backend: this override is absent.
        let no_override = missing_program(&dir);

        let err = move_to_trash_with_override(Path::new(""), Some(&no_override)).unwrap_err();
        assert!(err.contains("empty path"), "{err}");

        let err = move_to_trash_with_override(Path::new("/"), Some(&no_override)).unwrap_err();
        assert!(err.contains("no file name"), "{err}");

        let missing = dir.join("missing.txt");
        let err = move_to_trash_with_override(&missing, Some(&no_override)).unwrap_err();
        assert!(err.contains("cannot move"), "{err}");
        assert!(err.contains("missing.txt"), "{err}");

        let dotdot = dir.join("..");
        let err = move_to_trash_with_override(&dotdot, Some(&no_override)).unwrap_err();
        assert!(err.contains("no file name"), "{err}");

        let cwd = crate::paths::canonicalize_existing(std::env::current_dir().unwrap()).unwrap();
        let err = move_to_trash_with_override(&cwd, Some(&no_override)).unwrap_err();
        assert!(err.contains("current working directory"), "{err}");

        if let Some(ancestor) = cwd.ancestors().nth(1).filter(|a| a.file_name().is_some()) {
            let err = move_to_trash_with_override(ancestor, Some(&no_override)).unwrap_err();
            assert!(
                err.contains("ancestor of the current working directory"),
                "{err}"
            );
        }

        // The public entry point validates before dispatching to any backend.
        assert!(move_to_trash(&missing).is_err());
        assert!(move_to_trash(Path::new("")).is_err());
    }

    #[test]
    fn rejects_cwd_and_ancestor_with_different_letter_case_on_case_insensitive_fs() {
        let dir = TempDir::new("case");
        let no_override = missing_program(&dir);
        let cwd = crate::paths::canonicalize_existing(std::env::current_dir().unwrap()).unwrap();

        let lower_cwd = PathBuf::from(cwd.to_string_lossy().to_lowercase());
        if lower_cwd != cwd && fs::symlink_metadata(&lower_cwd).is_ok() {
            let err = move_to_trash_with_override(&lower_cwd, Some(&no_override)).unwrap_err();
            assert!(err.contains("current working directory"), "{err}");
        }

        for ancestor in cwd.ancestors().skip(1) {
            let lower = PathBuf::from(ancestor.to_string_lossy().to_lowercase());
            if lower == ancestor || fs::symlink_metadata(&lower).is_err() {
                continue;
            }
            let err = move_to_trash_with_override(&lower, Some(&no_override)).unwrap_err();
            assert!(
                err.contains("ancestor of the current working directory"),
                "{err}"
            );
            return;
        }
    }

    #[test]
    fn missing_or_non_file_override_is_rejected() {
        let dir = TempDir::new("bad-override");
        let target = dir.join("item.txt");
        fs::write(&target, "x").unwrap();

        let err = move_to_trash_with_override(&target, Some(&missing_program(&dir))).unwrap_err();
        assert!(err.contains("not available"), "{err}");
        assert!(err.contains("no-such-trash-program"), "{err}");

        let err = move_to_trash_with_override(&target, Some(&dir.path)).unwrap_err();
        assert!(err.contains("not a file"), "{err}");
        assert!(target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn override_receives_one_resolved_argument_and_exit_zero_is_success() {
        let dir = TempDir::new("override-ok");
        let script = write_script(
            &dir,
            "trash-ok.sh",
            r#"
set -eu
if [ "$#" -ne 1 ]; then
    echo "expected exactly one argument, got $#" >&2
    exit 64
fi
here=$(dirname "$0")
printf '%s' "$1" > "$here/argument.txt"
mv "$1" "$here/moved"
"#,
        );
        fs::create_dir(dir.join("sub")).unwrap();
        let name = "odd name ' $(echo x) & ü.txt";
        let target = dir.join(name);
        fs::write(&target, "hello").unwrap();
        let input = dir.join("sub").join("..").join(name);

        move_to_trash_with_override(&input, Some(&script)).unwrap();

        assert!(!target.exists());
        let recorded = fs::read_to_string(dir.join("argument.txt")).unwrap();
        assert_eq!(recorded, target.to_string_lossy().into_owned());
        assert_eq!(fs::read_to_string(dir.join("moved")).unwrap(), "hello");
    }

    #[cfg(unix)]
    #[test]
    fn override_moves_symlink_itself_not_its_target() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("symlink");
        let script = write_script(
            &dir,
            "mover.sh",
            r#"
set -eu
mv "$1" "$(dirname "$0")/moved"
"#,
        );
        let real = dir.join("real.txt");
        fs::write(&real, "keep me").unwrap();
        let link = dir.join("link.txt");
        symlink("real.txt", &link).unwrap();

        move_to_trash_with_override(&link, Some(&script)).unwrap();

        assert!(fs::symlink_metadata(&link).is_err());
        assert_eq!(fs::read_to_string(&real).unwrap(), "keep me");
        let moved = dir.join("moved");
        let meta = fs::symlink_metadata(&moved).unwrap();
        assert!(meta.file_type().is_symlink());
        assert_eq!(fs::read_link(&moved).unwrap(), PathBuf::from("real.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn override_failure_reports_status_and_stderr() {
        let dir = TempDir::new("override-fail");
        let script = write_script(
            &dir,
            "trash-fail.sh",
            r#"
echo "trash failed: sandbox says no" >&2
exit 7
"#,
        );
        let target = dir.join("keep.txt");
        fs::write(&target, "still here").unwrap();

        let err = move_to_trash_with_override(&target, Some(&script)).unwrap_err();

        assert!(err.contains("exit status 7"), "{err}");
        assert!(err.contains("trash failed: sandbox says no"), "{err}");
        assert!(err.contains("trash-fail.sh"), "{err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "still here");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_backend_reports_missing_path_from_osascript() {
        let dir = TempDir::new("macos-missing");
        let missing = dir.join("not-there.txt");

        // Bypasses the Rust validation on purpose: the file does not exist, so Foundation refuses
        // and nothing is ever moved to the real Trash.
        let err = trash_macos(&missing).unwrap_err();

        assert!(err.contains("could not move"), "{err}");
        assert!(err.contains("not-there.txt"), "{err}");
        assert!(err.contains("exit status"), "{err}");
    }

    #[test]
    fn platform_supported_matches_target() {
        let expected = cfg!(any(target_os = "macos", target_os = "linux", target_os = "windows"));
        assert_eq!(platform_supported(), expected);
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        assert!(platform_supported());
    }
    #[test]
    fn strip_verbatim_prefix_handles_windows_drive_and_unc_paths() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\Users\a\note.txt")),
            PathBuf::from(r"C:\Users\a\note.txt")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\server\share\note.txt")),
            PathBuf::from(r"\\server\share\note.txt")
        );
        assert_eq!(strip_verbatim_prefix(Path::new("plain/path")), PathBuf::from("plain/path"));
    }

}
