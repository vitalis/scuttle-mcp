//! Browser run directories, and the removal of those a crash left behind.
//!
//! Each render has a private `scuttle-run-*` directory in the temporary directory,
//! holding `owner.lock` and the browser's `profile`. The supervisor, its guard and the
//! browser, which has the file as standard input, hold `owner.lock` shared. While it can
//! be locked exclusively none of them holds it, and only then does the sweeper remove
//! the directory. On any doubt it removes nothing. It never signals a process, and it
//! never waits for a lock, so it cannot deadlock.
//!
//! This does not contain a process that escapes: a browser left alive keeps running, and
//! its directory is kept for as long as it holds the lock.

use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError},
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

const NEW_PREFIX: &str = "scuttle-new-";
const RUN_PREFIX: &str = "scuttle-run-";
const OWNER_LOCK: &str = "owner.lock";
const PROFILE: &str = "profile";

/// A run directory held by the supervisor. Dropping it releases the supervisor's hold
/// and leaves the files.
pub struct Run {
    pub directory: PathBuf,
    /// Never unlocked explicitly: that would also release the browser's hold, which
    /// shares this open file.
    owner: File,
}

impl Run {
    /// Creates the directory under another name and renames it once its lock is
    /// held, so that nothing the sweeper looks at is ever unheld during setup.
    pub fn create(temporary: &Path) -> io::Result<Run> {
        // Removes itself if setup fails.
        let staged = tempfile::Builder::new()
            .prefix(NEW_PREFIX)
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(temporary)?;
        // The permissions at creation are narrowed by the umask.
        fs::set_permissions(staged.path(), Permissions::from_mode(0o700))?;
        let owner = create_held(&staged.path().join(OWNER_LOCK))?;
        let profile = staged.path().join(PROFILE);
        DirBuilder::new().mode(0o700).create(&profile)?;
        fs::set_permissions(&profile, Permissions::from_mode(0o700))?;
        let suffix = staged
            .path()
            .file_name()
            .and_then(|name| name.as_bytes().strip_prefix(NEW_PREFIX.as_bytes()))
            .ok_or(io::ErrorKind::InvalidData)?;
        let name = [RUN_PREFIX.as_bytes(), suffix].concat();
        let directory = temporary.join(OsString::from_vec(name));
        fs::rename(staged.path(), &directory)?;
        // There is nothing left under the old name.
        let _ = staged.keep();
        Ok(Run { directory, owner })
    }

    pub fn profile(&self) -> PathBuf {
        self.directory.join(PROFILE)
    }

    /// The browser's standard input: `owner.lock` itself, which is empty. The lock
    /// lasts as long as any process has this open file.
    pub fn browser_stdin(&self) -> io::Result<File> {
        self.owner.try_clone()
    }
}

/// A further shared hold on a run directory, for the guard.
pub fn hold(run: &Path) -> io::Result<File> {
    let file = File::open(run.join(OWNER_LOCK))?;
    file.try_lock_shared()?;
    Ok(file)
}

fn create_held(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.try_lock_shared()?;
    Ok(file)
}

/// Removes a run directory. The profile goes first, and `owner.lock` goes only with the
/// directory: while the directory cannot be removed, the lock is kept in it, so that a
/// later sweep can still prove nobody holds it. Whatever is already gone counts as
/// removed.
///
/// A directory cannot be removed with its lock still in it. So the lock is first moved
/// beside it, and moved back if the removal fails, which keeps it the same file for
/// whatever still holds it. A process killed between those two steps leaves the
/// directory without its lock, which no sweep removes, and the moved lock, an empty
/// `scuttle-lock-*` file.
pub fn remove(run: &Path) -> io::Result<()> {
    let mut name = OsString::from("scuttle-lock-");
    name.push(run.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    let aside = run.with_file_name(name);
    // Helpers may still be writing as they die, so this can need several tries.
    let mut tries = 0;
    while let Err(error) = try_remove(run, &aside) {
        tries += 1;
        if tries == 20 {
            return Err(error);
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// One try of `remove`, moving the lock to `aside` while the directory is removed.
fn try_remove(run: &Path, aside: &Path) -> io::Result<()> {
    let gone = |result: io::Result<()>| match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    };
    gone(fs::remove_dir_all(run.join(PROFILE)))?;
    let lock = run.join(OWNER_LOCK);
    let moved = match fs::rename(&lock, aside) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let removed = gone(fs::remove_dir(run));
    if moved {
        if removed.is_ok() {
            // The directory is gone; at worst this leaves an empty file.
            let _ = fs::remove_file(aside);
        } else {
            fs::rename(aside, &lock)?;
        }
    }
    removed
}

/// Removes the run directories in `temporary` that earlier servers left behind. Nothing
/// is removed unless other users are kept from replacing the entries of `temporary`:
/// otherwise a checked directory could become a link before its removal.
pub fn sweep(temporary: &Path) {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    let temporary = match trusted_directory(temporary, user) {
        Ok(resolved) => resolved,
        Err(error) => {
            warn(format_args!(
                "Left any old browser directories in {} alone: {error}",
                temporary.display()
            ));
            return;
        }
    };
    let Ok(entries) = fs::read_dir(temporary) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry
            .file_name()
            .as_bytes()
            .starts_with(RUN_PREFIX.as_bytes())
        {
            continue;
        }
        let run = entry.path();
        if let Err(error) = sweep_run(&run, user)
            // Another process may be removing it.
            && error.kind() != io::ErrorKind::NotFound
        {
            warn(format_args!(
                "Left the browser directory {} alone: {error}",
                run.display()
            ));
        }
    }
}

/// `temporary` with its links resolved, as `/tmp` is a link on macOS, if its entries are
/// safe from other users. The directories above it are not checked.
fn trusted_directory(temporary: &Path, user: u32) -> io::Result<PathBuf> {
    // The result has no links, so changing one later does not redirect the sweep.
    let resolved = fs::canonicalize(temporary)?;
    let metadata = fs::symlink_metadata(&resolved)?;
    if !metadata.is_dir() || !protects_entries(metadata.uid(), metadata.mode(), user) {
        return Err(io::Error::other(
            "other users may be able to replace its entries",
        ));
    }
    Ok(resolved)
}

/// Whether a directory with this owner and mode keeps users other than `user` and root
/// from renaming or replacing `user`'s entries. Its owner always can, and so can anyone
/// who may write to it unless it is sticky.
pub fn protects_entries(owner: u32, mode: u32, user: u32) -> bool {
    (owner == user || owner == 0) && (mode & 0o022 == 0 || mode & 0o1000 != 0)
}

/// Removes the directory `run` if it is `user`'s, as a render makes it, and nothing
/// holds it.
pub fn sweep_run(run: &Path, user: u32) -> io::Result<()> {
    // Does not follow a link.
    let metadata = fs::symlink_metadata(run)?;
    if !metadata.is_dir() || metadata.uid() != user || metadata.mode() & 0o7777 != 0o700 {
        return Ok(());
    }
    let owner = open_own_lock(&run.join(OWNER_LOCK), user)?;
    match owner.try_lock() {
        // Held until the removal has ended.
        Ok(()) => remove(run),
        Err(TryLockError::WouldBlock) => Ok(()),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Opens an ordinary file of `user`'s without creating it, following a link to it or
/// waiting on it, and checks what was actually opened.
fn open_own_lock(path: &Path, user: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != user {
        return Err(io::Error::other(
            "its lock is not an ordinary file of this user",
        ));
    }
    Ok(file)
}

/// Written without `eprintln!`, which panics if the other end is gone.
pub fn warn(message: std::fmt::Arguments) {
    let _ = writeln!(io::stderr(), "{message}");
}
