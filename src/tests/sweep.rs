//! The leftover sweeper, always on a temporary directory made by the test.
use std::{
    fs::{self, File, TryLockError},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::sweep::{Run, protects_entries, remove, sweep, sweep_run};

fn mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A run directory as a crash would leave it, written out here independently of the code
/// that creates one.
fn planted(temporary: &Path, name: &str) -> PathBuf {
    let run = temporary.join(name);
    fs::create_dir(&run).unwrap();
    mode(&run, 0o700);
    fs::write(run.join("owner.lock"), "").unwrap();
    fs::create_dir(run.join("profile")).unwrap();
    fs::write(run.join("profile/Cookies"), "data").unwrap();
    run
}

fn intact(run: &Path) -> bool {
    run.join("profile/Cookies").exists()
}

fn user() -> u32 {
    fs::metadata(tempfile::tempdir().unwrap().path())
        .unwrap()
        .uid()
}

/// A process of this test's own, ended through its handle when dropped.
struct Started(Child);

impl Drop for Started {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A process that has `file` as its standard input, as the browser has the lock.
fn with_input(file: File) -> Started {
    Started(
        Command::new("/bin/sleep")
            .arg("30")
            .stdin(file)
            .spawn()
            .unwrap(),
    )
}

/// Sweeps until `run` is gone. One sweep is not always enough here: a process that
/// another test is starting can briefly share a lock this test has already let go.
fn assert_swept(temporary: &Path, run: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        sweep(temporary);
        if !run.exists() {
            return;
        }
        assert!(Instant::now() < deadline, "never removed: {run:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

// Deleting nothing.

#[test]
fn a_directory_is_kept_while_anything_holds_its_owner_lock() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-held");
    let lock = File::open(run.join("owner.lock")).unwrap();
    lock.try_lock_shared().unwrap();
    let holder = with_input(lock);
    sweep(temporary.path());
    assert!(intact(&run));
    // The control: once the holder is gone the same directory is removed.
    drop(holder);
    assert_swept(temporary.path(), &run);
}

#[test]
fn a_free_run_directory_is_removed_whole() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-free");
    assert_swept(temporary.path(), &run);
}

#[test]
fn only_run_directory_names_are_swept() {
    let temporary = tempfile::tempdir().unwrap();
    let kept = ["scuttle-new-abc", ".tmpAbC123", "scuttle-runner", "other"]
        .map(|name| planted(temporary.path(), name));
    sweep(temporary.path());
    for run in kept {
        assert!(intact(&run), "{run:?}");
    }
}

#[test]
fn symbolic_links_are_not_followed() {
    let temporary = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = planted(elsewhere.path(), "target");
    symlink(&target, temporary.path().join("scuttle-run-link")).unwrap();

    let linked = planted(temporary.path(), "scuttle-run-linked-lock");
    fs::remove_file(linked.join("owner.lock")).unwrap();
    symlink(target.join("owner.lock"), linked.join("owner.lock")).unwrap();

    sweep(temporary.path());
    assert!(intact(&target));
    assert!(intact(&linked));
    // The control: the target itself, under a run name, is removed.
    let renamed = temporary.path().join("scuttle-run-real");
    fs::rename(&target, &renamed).unwrap();
    assert_swept(temporary.path(), &renamed);
}

#[test]
fn a_directory_without_an_ordinary_owner_lock_is_kept() {
    let temporary = tempfile::tempdir().unwrap();
    let missing = planted(temporary.path(), "scuttle-run-missing");
    fs::remove_file(missing.join("owner.lock")).unwrap();
    let directory = planted(temporary.path(), "scuttle-run-directory");
    fs::remove_file(directory.join("owner.lock")).unwrap();
    fs::create_dir(directory.join("owner.lock")).unwrap();
    // Opening this for reading would block unless the open does not wait.
    let pipe = planted(temporary.path(), "scuttle-run-pipe");
    fs::remove_file(pipe.join("owner.lock")).unwrap();
    let made = Command::new("mkfifo").arg(pipe.join("owner.lock")).status();
    assert!(made.unwrap().success());
    sweep(temporary.path());
    for run in [missing, directory, pipe] {
        assert!(intact(&run), "{run:?}");
    }
}

#[test]
fn a_directory_with_another_mode_is_kept() {
    let temporary = tempfile::tempdir().unwrap();
    for other in [0o755, 0o750, 0o701, 0o1700] {
        let run = planted(temporary.path(), "scuttle-run-mode");
        mode(&run, other);
        sweep(temporary.path());
        assert!(intact(&run), "{other:o}");
        mode(&run, 0o700);
        assert_swept(temporary.path(), &run);
    }
}

/// Another user is simulated by asking the sweeper to act as one.
#[test]
fn another_users_directory_is_kept() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-theirs");
    sweep_run(&run, user() + 1).unwrap();
    assert!(intact(&run));
    assert_swept(temporary.path(), &run);
}

/// An entry beside the lock stands for a profile that reappeared after its removal.
#[test]
fn the_lock_is_kept_while_the_directory_cannot_be_emptied_apart_from_it() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-refilled");
    fs::write(run.join("late"), "").unwrap();
    let lock = fs::metadata(run.join("owner.lock")).unwrap().ino();
    assert!(remove(&run).is_err());
    // The same file, which anything that held it before still holds.
    let kept = fs::metadata(run.join("owner.lock")).map(|file| file.ino());
    assert_eq!(kept.ok(), Some(lock));
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 1);
    fs::remove_file(run.join("late")).unwrap();
    assert_swept(temporary.path(), &run);
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
}

/// A directory where the lock would be moved stands for any failure to move it.
#[test]
fn nothing_more_is_removed_if_the_lock_cannot_be_moved_aside() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-blocked");
    let obstacle = temporary.path().join("scuttle-lock-scuttle-run-blocked");
    fs::create_dir(&obstacle).unwrap();
    fs::write(obstacle.join("file"), "").unwrap();
    let lock = fs::metadata(run.join("owner.lock")).unwrap().ino();
    assert!(remove(&run).is_err());
    let kept = fs::metadata(run.join("owner.lock")).map(|file| file.ino());
    assert_eq!(kept.ok(), Some(lock));
    assert!(obstacle.join("file").exists());
    fs::remove_dir_all(&obstacle).unwrap();
    assert_swept(temporary.path(), &run);
}

/// The sweeper may enter this directory and change it, but not list it.
#[test]
fn a_temporary_directory_that_cannot_be_listed_is_left_alone() {
    if user() == 0 {
        eprintln!("skipped: root can list what this test makes unlistable");
        return;
    }
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-unlisted");
    mode(temporary.path(), 0o300);
    let swept = std::panic::catch_unwind(|| sweep(temporary.path()));
    mode(temporary.path(), 0o700);
    assert!(swept.is_ok());
    assert!(intact(&run));
}

#[test]
fn nothing_is_swept_where_others_could_replace_entries() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-shared");
    for unsafe_mode in [0o777, 0o770, 0o720, 0o702] {
        mode(temporary.path(), unsafe_mode);
        sweep(temporary.path());
        let kept = intact(&run);
        mode(temporary.path(), 0o700);
        assert!(kept, "{unsafe_mode:o}");
    }
    assert_swept(temporary.path(), &run);
}

/// As `/tmp` is: writable by all and sticky. Others may also read a directory that only
/// its owner can write to.
#[test]
fn a_sticky_or_unshared_temporary_directory_is_swept() {
    let temporary = tempfile::tempdir().unwrap();
    for safe_mode in [0o1777, 0o1770, 0o755] {
        mode(temporary.path(), safe_mode);
        let run = planted(temporary.path(), "scuttle-run-safe");
        assert_swept(temporary.path(), &run);
    }
}

/// A test cannot give a directory to another user, so the decision is asked directly.
#[test]
fn only_a_directory_of_this_user_or_root_protects_its_entries() {
    for mode in [0o700, 0o755, 0o1777] {
        assert!(protects_entries(501, mode, 501), "{mode:o}");
        assert!(protects_entries(0, mode, 501), "{mode:o}");
        assert!(!protects_entries(502, mode, 501), "{mode:o}");
    }
    assert!(!protects_entries(0, 0o777, 501));
}

/// As `/tmp` and `/var` are on macOS.
#[test]
fn a_temporary_directory_reached_through_a_link_is_swept() {
    let temporary = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let link = elsewhere.path().join("tmp");
    symlink(temporary.path(), &link).unwrap();
    let run = planted(temporary.path(), "scuttle-run-through-link");
    assert_swept(&link, &run);
}

#[test]
fn a_failed_removal_leaves_the_lock_so_a_later_sweep_finishes() {
    if user() == 0 {
        eprintln!("skipped: root can remove what this test makes unremovable");
        return;
    }
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-stuck");
    let stuck = run.join("profile/stuck");
    fs::create_dir(&stuck).unwrap();
    fs::write(stuck.join("file"), "").unwrap();
    mode(&stuck, 0o500);
    sweep(temporary.path());
    let kept = run.join("owner.lock").exists();
    if stuck.exists() {
        mode(&stuck, 0o700);
    }
    assert!(kept);
    assert_swept(temporary.path(), &run);
}

/// A guard started on `run`, told to watch `group`, a process of this test's own.
fn guard(run: &Path) -> (Started, Started) {
    let group = Started(
        std::os::unix::process::CommandExt::process_group(Command::new("/bin/sleep").arg("30"), 0)
            .spawn()
            .unwrap(),
    );
    let guard = Started(
        Command::new(crate::tests::built_server())
            .args([crate::worker::ARG, "guard", &group.0.id().to_string()])
            .arg(run)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    (guard, group)
}

#[test]
fn the_guard_holds_the_lock_while_it_waits() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-guarded");
    let (mut guard, _group) = guard(&run);
    let mut input = guard.0.stdin.take().unwrap();
    // Far more than a pipe buffers, so once this is written the guard is reading, which
    // it does after taking its hold. Trying the lock any earlier could make its one try
    // fail.
    std::io::Write::write_all(&mut input, &vec![0; 4 << 20]).unwrap();
    let probe = File::open(run.join("owner.lock")).unwrap();
    assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
    // Anything but being told to stop makes it clean up.
    drop(input);
    assert!(guard.0.wait().unwrap().success());
    assert!(!run.exists());
}

#[test]
fn a_guard_told_to_stop_leaves_the_directory_free() {
    let temporary = tempfile::tempdir().unwrap();
    let run = planted(temporary.path(), "scuttle-run-guarded");
    let (mut guard, _group) = guard(&run);
    let mut input = guard.0.stdin.take().unwrap();
    std::io::Write::write_all(&mut input, b"done").unwrap();
    drop(input);
    assert!(guard.0.wait().unwrap().success());
    assert!(intact(&run));
    // Its hold ended with it.
    assert_swept(temporary.path(), &run);
}

// Creation.

#[test]
fn a_new_run_directory_is_private_and_held_until_its_holders_are_gone() {
    let temporary = tempfile::tempdir().unwrap();
    let run = Run::create(temporary.path()).unwrap();
    let directory = run.directory.clone();
    let name = directory.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("scuttle-run-"), "{name}");
    assert_eq!(directory.parent(), Some(temporary.path()));
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 1);
    for (path, wanted) in [
        (directory.clone(), 0o700),
        (run.profile(), 0o700),
        (directory.join("owner.lock"), 0o600),
    ] {
        let mode = fs::metadata(&path).unwrap().mode() & 0o7777;
        assert_eq!(mode, wanted, "{path:?}");
    }
    sweep(temporary.path());
    assert!(directory.exists(), "swept while its creator held it");
    // The browser's standard input alone keeps it.
    let input = run.browser_stdin().unwrap();
    drop(run);
    let browser = with_input(input);
    sweep(temporary.path());
    assert!(directory.exists(), "swept while the browser held it");
    drop(browser);
    assert_swept(temporary.path(), &directory);
}
