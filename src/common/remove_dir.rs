//! Removing a temporary directory that other threads of this process may
//! still be writing in: hindsight's buffer and the staging directories of
//! its dumps in progress on a second stop, the live viewer's archives and
//! the viewer's conversion directory on an exit that does not wait for
//! their writers.

use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long [`remove_dir`] retries a removal that fails, counted from its
/// first failure. A single attempt is not bounded: it takes as long as
/// removing what is in the directory takes.
const REMOVE_FOR: Duration = Duration::from_millis(500);

/// Remove `dir` and everything in it while other threads of this process may
/// still be creating files in it. SQLite opens its `-wal`, `-shm` and journal
/// files by path, and a file created after `remove_dir_all` has listed the
/// directory makes its final `rmdir` fail with "directory not empty".
///
/// So the directory is first renamed to a sibling name: a file opened by path
/// in `dir` after that fails with "not found" rather than landing in the
/// directory being removed, or anywhere else. Files already open stay
/// writable until closed, on Linux and macOS alike, and their names are
/// removed regardless. A path resolved just before the rename can still put a
/// file in the renamed directory, so the removal is retried, for up to
/// [`REMOVE_FOR`] after its first failure. If the rename fails, the directory
/// is removed in place, retried likewise. A `dir` that does not exist is not
/// an error.
///
/// On failure, returns the path that is left behind with the error.
pub fn remove_dir(dir: &Path) -> Result<(), (PathBuf, std::io::Error)> {
    let doomed = match (dir.parent(), dir.file_name()) {
        (Some(parent), Some(name)) => {
            let mut renamed = OsString::from(".");
            renamed.push(name);
            renamed.push(format!(".removing-{}", std::process::id()));
            parent.join(renamed)
        }
        _ => dir.to_path_buf(),
    };
    let target = match std::fs::rename(dir, &doomed) {
        Ok(()) => doomed,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => dir.to_path_buf(),
    };
    let mut deadline = None;
    loop {
        match std::fs::remove_dir_all(&target) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                let deadline = *deadline.get_or_insert_with(|| Instant::now() + REMOVE_FOR);
                if Instant::now() >= deadline {
                    return Err((target, e));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// [`remove_dir`], saying on stderr where the directory is left, and why, if
/// the removal fails. `what` names it: "the buffer directory".
pub fn remove_dir_or_report(dir: &Path, what: &str) {
    if let Err((left, error)) = remove_dir(dir) {
        // Not `eprintln!`, which panics when stderr is closed: this runs on
        // the way to an exit, in the viewer while a lock is held that its
        // panic hook takes again on the same thread, which would hang the
        // exit. A report that cannot be written is dropped.
        let _ = writeln!(
            std::io::stderr(),
            "could not remove {what} {}: {error}",
            left.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    /// One removal of a directory while another thread keeps creating files
    /// in it by path, as hindsight's recording loop and a capture do when a
    /// second stop exits. Returns whether the directory is gone, the
    /// removal's result, and what is left in the parent.
    fn remove_while_writing(
        files: usize,
    ) -> (bool, Result<(), (PathBuf, std::io::Error)>, Vec<String>) {
        let parent = tempfile::tempdir().expect("a parent directory");
        let dir = parent.path().join("buffer");
        std::fs::create_dir(&dir).expect("the buffer directory");
        for i in 0..files {
            std::fs::File::create(dir.join(format!("segment-{i}"))).expect("a file");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let created = Arc::new(AtomicUsize::new(0));
        let writer = {
            let (dir, stop, created) = (dir.clone(), stop.clone(), created.clone());
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(Ordering::SeqCst) {
                    if std::fs::File::create(dir.join(format!("new-{n}"))).is_ok() {
                        created.fetch_add(1, Ordering::SeqCst);
                    }
                    n += 1;
                }
            })
        };
        while created.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let result = remove_dir(&dir);
        stop.store(true, Ordering::SeqCst);
        writer.join().expect("the writer thread");
        let left = std::fs::read_dir(parent.path())
            .expect("the parent directory")
            .map(|e| {
                e.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        (!dir.exists(), result, left)
    }

    /// The directory is gone after a removal while another thread keeps
    /// creating files in it, and nothing is left in its parent: no renamed
    /// copy, and no file created after the rename. Here a single
    /// `remove_dir_all` of the directory in place fails with "directory not
    /// empty", since the writer keeps creating files in it.
    /// Repeated, because the race is between two threads.
    #[test]
    fn a_directory_is_removed_while_files_are_created_in_it() {
        for attempt in 0..20 {
            let (gone, result, left) = remove_while_writing(200);
            assert!(
                gone && result.is_ok() && left.is_empty(),
                "attempt {attempt}: gone {gone}, {result:?}, left in the parent {left:?}"
            );
        }
    }

    /// A removal that fails returns the path left behind, which
    /// [`remove_dir_or_report`] prints: here a directory in a parent that
    /// cannot be written, so neither the rename nor the removal can succeed.
    /// Not run as root, which may write there regardless.
    #[test]
    fn a_removal_that_fails_returns_the_path_left_behind() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let parent = tempfile::tempdir().expect("a parent directory");
        let dir = parent.path().join("buffer");
        std::fs::create_dir(&dir).expect("the buffer directory");
        std::fs::File::create(dir.join("segment")).expect("a file");
        let read_only = std::fs::Permissions::from_mode(0o500);
        std::fs::set_permissions(parent.path(), read_only).expect("a read-only parent");
        let result = remove_dir(&dir);
        let writable = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(parent.path(), writable).expect("a writable parent");
        let (left, _) = result.expect_err("the parent cannot be written");
        assert_eq!(left, dir);
    }

    /// What [`a_report_to_a_closed_stderr_does_not_panic`] asks of the child
    /// process it runs this test binary as.
    const CHILD: &str = "REZOLUS_REMOVE_DIR_TEST_CHILD";

    /// The child's half of [`a_report_to_a_closed_stderr_does_not_panic`]:
    /// report a removal that fails, through [`remove_dir_or_report`] or,
    /// as the control, `eprintln!`. Does nothing when run as a test of its
    /// own.
    #[test]
    fn report_a_failed_removal_in_a_child() {
        use std::os::unix::fs::PermissionsExt;
        let Ok(how) = std::env::var(CHILD) else {
            return;
        };
        let parent = tempfile::tempdir().expect("a parent directory");
        let dir = parent.path().join("buffer");
        std::fs::create_dir(&dir).expect("the buffer directory");
        std::fs::File::create(dir.join("segment")).expect("a file");
        let read_only = std::fs::Permissions::from_mode(0o500);
        std::fs::set_permissions(parent.path(), read_only).expect("a read-only parent");
        let report = std::panic::catch_unwind(|| match how.as_str() {
            "report" => remove_dir_or_report(&dir, "the buffer directory"),
            _ => eprintln!("could not remove the buffer directory {}", dir.display()),
        });
        let writable = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(parent.path(), writable).expect("a writable parent");
        assert!(report.is_ok(), "the report panicked");
    }

    /// A report on a stderr whose reader has gone (a closed pipe) does not
    /// panic: on the way to an exit, a panic would end the process before the
    /// removals that follow, or hang it in the viewer's panic hook. Run in a
    /// child process, whose stderr is a pipe closed before it writes, with
    /// `eprintln!`, which panics there, as the control. Not run as root,
    /// which may remove the directory regardless.
    #[test]
    fn a_report_to_a_closed_stderr_does_not_panic() {
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let run = |how: &str| {
            let (reader, writer) = std::io::pipe().expect("a pipe");
            drop(reader);
            let child = std::process::Command::new(std::env::current_exe().expect("this test"))
                .args([
                    "--exact",
                    "--nocapture",
                    "--test-threads=1",
                    "common::remove_dir::tests::report_a_failed_removal_in_a_child",
                ])
                .env(CHILD, how)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(writer)
                .spawn()
                .expect("the child test");
            let out = child.wait_with_output().expect("the child's exit");
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(
                stdout.contains("1 passed") || stdout.contains("1 failed"),
                "{stdout}"
            );
            out.status.success()
        };
        assert!(!run("eprintln"), "the control: eprintln! did not panic");
        assert!(run("report"), "remove_dir_or_report panicked");
    }

    /// A directory that is already gone is not an error.
    #[test]
    fn a_missing_directory_is_not_an_error() {
        let parent = tempfile::tempdir().expect("a parent directory");
        assert!(remove_dir(&parent.path().join("absent")).is_ok());
    }
}
