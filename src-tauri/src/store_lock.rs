//! Advisory file locks for App JSON store (E06 shared / multi-instance).
//!
//! CLI and a second App window may touch the same data root in `shared` mode.
//! We take an exclusive lock around read-modify-write of index files so the
//! index is not half-written, and use temp+rename for atomic replace.

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::thread;
use std::time::{Duration, Instant};

use fs2::FileExt;
use parking_lot::{Condvar, Mutex};
use same_file::Handle;

/// How long to wait for a different process before failing with a clear error.
const LOCK_WAIT: Duration = Duration::from_secs(3);
const LOCK_POLL: Duration = Duration::from_millis(40);

/// Serialize writers of the same sidecar even on platforms where the OS
/// lock is reentrant within a process. Key by the open file, so aliases
/// collide too. The registry never holds a guard across I/O or user code.
type Queues = HashMap<Arc<Handle>, VecDeque<thread::ThreadId>>;
static ACTIVE: LazyLock<Mutex<Queues>> = LazyLock::new(Mutex::default);
static RELEASED: Condvar = Condvar::new();

struct LocalLock(Arc<Handle>);

impl LocalLock {
    fn acquire(handle: Handle) -> Option<Self> {
        let handle = Arc::new(handle);
        let me = thread::current().id();
        let mut active = ACTIVE.lock();
        let queue = active.entry(Arc::clone(&handle)).or_default();
        if queue.front() == Some(&me) {
            return None; // re-entering our own transaction would deadlock
        }
        // A final reply can be queued behind many tools. Preserve FIFO and
        // start the cross-process timeout only once this writer has its turn.
        queue.push_back(me);
        while active[&handle].front() != Some(&me) {
            RELEASED.wait(&mut active);
        }
        Some(Self(handle))
    }
}

impl Drop for LocalLock {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock();
        let queue = active.get_mut(&self.0).unwrap();
        queue.pop_front();
        if queue.is_empty() {
            active.remove(&self.0);
        } else {
            RELEASED.notify_all();
        }
    }
}

/// Sidecar lock path for `foo.json` → `foo.json.lock`.
pub fn lock_path_for(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_os_string();
    s.push(".lock");
    PathBuf::from(s)
}

/// Holds an exclusive lock until dropped.
pub struct ExclusiveLock {
    local: LocalLock,
}

impl Drop for ExclusiveLock {
    fn drop(&mut self) {
        // Release the interprocess lock first, then wake local waiters.
        let _ = self.local.0.as_file().unlock();
    }
}

/// Acquire exclusive lock for `target` (creates `target.lock`).
pub fn lock_exclusive(target: &Path) -> Result<ExclusiveLock, String> {
    lock_with_timeout(target, LOCK_WAIT)
}

fn lock_with_timeout(target: &Path, wait: Duration) -> Result<ExclusiveLock, String> {
    let path = lock_path_for(target);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("lock dir: {e}"))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(|e| format!("open lock {}: {e}", path.display()))?;

    let busy = || {
        format!(
            "LOCK_BUSY: could not lock {} within {}ms",
            path.display(),
            wait.as_millis()
        )
    };
    let handle = Handle::from_file(file).map_err(|e| format!("identify lock: {e}"))?;
    let local =
        LocalLock::acquire(handle).ok_or_else(|| format!("{} (recursive write)", busy()))?;
    let deadline = Instant::now() + wait;
    loop {
        match local.0.as_file().try_lock_exclusive() {
            Ok(()) => return Ok(ExclusiveLock { local }),
            Err(e) if Instant::now() >= deadline => return Err(format!("{} ({e})", busy())),
            Err(_) => {
                thread::sleep(LOCK_POLL.min(deadline.saturating_duration_since(Instant::now())))
            }
        }
    }
}

/// Run `body` while holding an exclusive lock on `target`.
pub fn with_exclusive_lock<T>(
    target: &Path,
    body: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _lock = lock_exclusive(target)?;
    body()
}

/// Stage in the target directory and replace only after the writer succeeds.
/// The caller holds the sidecar lock. Any buffered writer must flush explicitly
/// before returning so a short write cannot publish a truncated document.
pub(crate) fn write_replace(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> std::io::Result<()>,
) -> Result<(), String> {
    let parent = path.parent().ok_or("missing target directory")?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    // Use normal file attributes even on Windows. TempPath::persist uses
    // MoveFileExW alone, which can reject a destination currently open by
    // a journal reader. std::fs::rename has a handle-based fallback.
    let mut tmp = tempfile::Builder::new()
        .make_in(parent, |candidate| {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            options.open(candidate)
        })
        .map_err(|e| format!("create temp: {e}"))?;
    write(tmp.as_file_mut()).map_err(|e| format!("write temp: {e}"))?;
    let mut staged = tmp.into_temp_path();
    fs::rename(&staged, path).map_err(|e| format!("rename into place: {e}"))?;
    staged.disable_cleanup(true);
    Ok(())
}

/// Write bytes to `path` via temp file + rename (caller must hold the lock).
pub fn write_bytes_replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_replace(path, |file| file.write_all(bytes))
}

/// Write bytes to `path` via temp file + rename under exclusive lock.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    with_exclusive_lock(path, || write_bytes_replace(path, bytes))
}

/// True if error string is a lock contention failure.
#[allow(dead_code)]
pub fn is_lock_busy(err: &str) -> bool {
    err.contains("LOCK_BUSY")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};
    use std::thread;

    fn tmp_file(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "grok-store-lock-{}-{}-{}",
            name,
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        p
    }

    #[test]
    fn lock_path_suffix() {
        let p = PathBuf::from("/tmp/sessions_index.json");
        assert_eq!(
            lock_path_for(&p),
            PathBuf::from("/tmp/sessions_index.json.lock")
        );
    }

    #[test]
    fn atomic_write_roundtrip() {
        let path = tmp_file("atomic.json");
        write_bytes_atomic(&path, br#"{"ok":true}"#).unwrap();
        let s = fs::read_to_string(&path).unwrap();
        assert!(s.contains("ok"));
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(lock_path_for(&path));
    }

    #[test]
    fn an_open_journal_reader_keeps_its_snapshot_across_replacement() {
        use std::io::Read;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("messages.json");
        write_bytes_atomic(&path, b"[1]").unwrap();
        let mut old = fs::File::open(&path).unwrap();
        write_bytes_atomic(&path, b"[1,2]").unwrap();
        let mut previous = Vec::new();
        old.read_to_end(&mut previous).unwrap();
        assert_eq!(previous, b"[1]");
        assert_eq!(fs::read(&path).unwrap(), b"[1,2]");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn partial_output_is_never_published_and_staging_files_are_cleaned_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("messages.json");
        let _guard = lock_exclusive(&path).unwrap();
        write_bytes_replace(&path, b"[]").unwrap();
        let failure = write_replace(&path, |file| {
            file.write_all(&[b'x'; 128 * 1024])?;
            assert_eq!(fs::read(&path)?, b"[]");
            Err(std::io::Error::other("injected failure"))
        });
        assert!(failure.unwrap_err().contains("injected failure"));
        assert_eq!(fs::read(&path).unwrap(), b"[]");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        write_bytes_replace(&path, b"[1]").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"[1]");
        let target_dir = dir.path().join("existing-dir");
        fs::create_dir(&target_dir).unwrap();
        assert!(write_bytes_atomic(&target_dir, b"[]").is_err());
        assert!(target_dir.is_dir());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
    }

    #[test]
    fn unrelated_journals_do_not_share_a_wait_queue() {
        let a = tmp_file("session-a");
        let b = tmp_file("session-b");
        let first = lock_exclusive(&a).unwrap();
        let path = b.clone();
        thread::spawn(move || {
            // No timing-dependent speed assertion. This must succeed while
            // the first guard remains live, even with a zero wait budget.
            let _other = lock_with_timeout(&path, Duration::ZERO).unwrap();
            write_bytes_replace(&path, b"[]").unwrap();
        })
        .join()
        .unwrap();
        assert!(is_lock_busy(
            &lock_with_timeout(&a, Duration::ZERO).err().unwrap()
        ));
        drop(first);
        assert!(lock_with_timeout(&a, Duration::ZERO).is_ok());
        assert_eq!(fs::read(&b).unwrap(), b"[]");
        let _ = fs::remove_file(&b);
        for path in [a, b] {
            let _ = fs::remove_file(lock_path_for(&path));
        }
    }

    #[test]
    fn same_file_aliases_and_failed_os_attempts_release_the_local_slot() {
        let path = tmp_file("alias");
        let alias = tmp_file("same");
        let lock_path = lock_path_for(&path);
        let alias_path = lock_path_for(&alias);
        let guard = lock_exclusive(&path).unwrap();
        fs::hard_link(&lock_path, &alias_path).unwrap();
        let alias_handle = Handle::from_path(&alias_path).unwrap();
        assert!(ACTIVE.lock().contains_key(&alias_handle));
        assert!(is_lock_busy(
            &lock_with_timeout(&alias, Duration::ZERO).err().unwrap()
        ));
        drop(guard);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        file.try_lock_exclusive().unwrap();
        assert!(is_lock_busy(
            &lock_with_timeout(&path, Duration::ZERO).err().unwrap()
        ));
        assert!(!ACTIVE.lock().contains_key(&alias_handle));
        drop(file);
        assert!(lock_with_timeout(&alias, Duration::ZERO).is_ok());
        drop(alias_handle);
        let _ = fs::remove_file(lock_path);
        let _ = fs::remove_file(alias_path);
    }

    #[test]
    fn local_queue_preserves_order_without_spending_the_os_timeout() {
        let path = tmp_file("queued");
        let held = lock_exclusive(&path).unwrap();
        let key = Handle::from_path(lock_path_for(&path)).unwrap();
        let order = Mutex::new(Vec::new());
        thread::scope(|scope| {
            for i in 0..4 {
                let path = &path;
                let order = &order;
                scope.spawn(move || {
                    let _guard = lock_with_timeout(path, Duration::ZERO).unwrap();
                    order.lock().push(i);
                });
                let start = Instant::now();
                while ACTIVE.lock()[&key].len() < i + 2 {
                    assert!(start.elapsed() < LOCK_WAIT);
                    thread::yield_now();
                }
            }
            drop(held);
        });
        assert_eq!(*order.lock(), vec![0, 1, 2, 3]);
        assert!(!ACTIVE.lock().contains_key(&key));
        drop(key);
        let _ = fs::remove_file(lock_path_for(&path));
    }

    #[test]
    fn exclusive_blocks_second_holder() {
        let path = tmp_file("block.json");
        let barrier = Arc::new(Barrier::new(2));
        let path2 = path.clone();
        let b2 = Arc::clone(&barrier);

        let t = thread::spawn(move || {
            let _lock = lock_exclusive(&path2).expect("first lock");
            b2.wait();
            // Hold long enough for the other thread to time out path.
            thread::sleep(Duration::from_millis(200));
        });

        barrier.wait();
        // Second lock should fail quickly if we shrink wait — use direct try.
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path_for(&path))
            .unwrap();
        let busy = file.try_lock_exclusive().is_err();
        assert!(busy, "second exclusive lock should be busy");
        t.join().unwrap();
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(lock_path_for(&path));
    }

    #[test]
    fn is_lock_busy_detects_prefix() {
        assert!(is_lock_busy("LOCK_BUSY: could not lock"));
        assert!(!is_lock_busy("write temp: disk full"));
    }
}
