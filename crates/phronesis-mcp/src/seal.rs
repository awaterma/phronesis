//! Sealed runtime state (docs/specs/SPEC-diff-anchored-governance.md,
//! "Sealed runtime state").
//!
//! Phronesis keeps its evidence inside the project: the action log, the
//! journey journal, and the change-set state that holds test evidence and the
//! governance pins. Anything that can write the project can rewrite them. With
//! `"seal_state": true` in `.phronesis/scope.json`, every Phronesis process
//! that writes that state does so under one lock, checks the state against a
//! seal recorded by the previous writer, and records a new seal when it
//! finishes. A difference means something other than Phronesis changed the
//! state; it is recorded as *tampered* in the seal and stays there, so a later
//! write cannot absorb it, and pre-check blocks every tool call until a human
//! runs `phr-mcp seal reset`.
//!
//! The seal lives outside the project (`$PHRONESIS_SEAL_DIR`, else the user's
//! state directory), keyed by the project's canonical path. Its strength is
//! the strength of that location: when the agent runs as the same OS user as
//! Phronesis, the seal shows tampering that does not also find and rewrite the
//! seal; it is not proof against an agent that does. Put the directory where
//! the agent cannot write (another user, a read-only mount) for that.
//!
//! What is sealed: `.phronesis/log.jsonl`, `.phronesis/log.jsonl.1`,
//! `.phronesis/change-set.json`, and every file under `.phronesis/journey/`
//! except lock files. Each is recorded as length plus SHA-256 of its whole
//! content, and a file that appears or disappears counts as a change.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How long a writer waits for another Phronesis process to finish.
const LOCK_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    version: u32,
    root: String,
    files: BTreeMap<String, String>,
    #[serde(default)]
    tampered: Vec<String>,
}

/// The open session of this process: the lock it holds and where it reseals.
struct Active {
    root: PathBuf,
    store: PathBuf,
    _lock: File,
    tampered: Vec<String>,
}

static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
/// Serializes [`with`] across threads of one process (the MCP server), since
/// two `flock`s from one process on different descriptors would deadlock.
static WITH: Mutex<()> = Mutex::new(());

thread_local! {
    /// Nesting depth of [`with`] on this thread: an inner write (a journal
    /// append inside a unit start) runs under the outer one's lock.
    static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct DepthGuard;

impl Drop for DepthGuard {
    fn drop(&mut self) {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// Whether the scope file asks for a seal now. An unreadable or invalid
/// scope file does not; pre-check fails closed on it separately.
fn requested(root: &Path) -> bool {
    matches!(crate::change_set::load_scope(root), Ok(Some(scope)) if scope.seal_state())
}

/// Whether this project is sealed: the scope file asks for it, or a seal
/// already exists for this root. The second half makes opt-in sticky, so
/// rewriting or deleting `scope.json` cannot switch the seal off. Only
/// `phr-mcp seal reset` removes a seal the scope no longer asks for.
pub fn enabled(root: &Path) -> bool {
    requested(root) || store_path(root).is_ok_and(|store| store.exists())
}

/// Recorded when runtime state exists and its seal does not.
const NO_SEAL: &str = "runtime state with no seal for this path (the seal was removed; or the project was copied, moved or restored from a backup; or sealing was switched on for a project that already has state)";

/// Where seals are kept: `$PHRONESIS_SEAL_DIR`, else `<state dir>/phronesis/seals`.
pub fn seal_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("PHRONESIS_SEAL_DIR") {
        return Some(PathBuf::from(dir));
    }
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map(|d| d.join("phronesis").join("seals"))
}

fn store_path(root: &Path) -> Result<PathBuf, String> {
    let dir = seal_dir().ok_or("no directory for the runtime-state seal")?;
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let key = hex(&Sha256::digest(canonical.to_string_lossy().as_bytes()))[..32].to_string();
    Ok(dir.join(format!("{key}.json")))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The sealed files as they are now: path relative to the root -> digest.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let phr = root.join(".phronesis");
    let mut out = BTreeMap::new();
    for name in ["log.jsonl", "log.jsonl.1", "change-set.json"] {
        if let Some(digest) = digest(&phr.join(name)) {
            out.insert(format!(".phronesis/{name}"), digest);
        }
    }
    let mut stack = vec![phr.join("journey")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().is_some_and(|ext| ext == "lock") {
                continue;
            }
            if let (Some(digest), Ok(rel)) = (digest(&path), path.strip_prefix(root)) {
                out.insert(rel.to_string_lossy().replace('\\', "/"), digest);
            }
        }
    }
    out
}

fn digest(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(path).ok()?;
        return Some(format!("symlink:{}", target.display()));
    }
    let bytes = std::fs::read(path).ok()?;
    Some(format!("{}:{}", bytes.len(), hex(&Sha256::digest(&bytes))))
}

fn differences(recorded: &BTreeMap<String, String>, now: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    for (path, digest) in recorded {
        match now.get(path) {
            None => out.push(format!("{path} (removed)")),
            Some(d) if d != digest => out.push(format!("{path} (changed)")),
            Some(_) => {}
        }
    }
    for path in now.keys().filter(|p| !recorded.contains_key(*p)) {
        out.push(format!("{path} (added)"));
    }
    out
}

fn lock(store: &Path) -> Result<File, String> {
    if let Some(dir) = store.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create seal directory {}: {e}", dir.display()))?;
    }
    let path = store.with_extension("lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| format!("cannot open seal lock {}: {e}", path.display()))?;
    let start = Instant::now();
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(file),
            Err(_) if start.elapsed() < LOCK_WAIT => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => {
                return Err(format!(
                    "another Phronesis process held the runtime-state seal for {}s: {e}",
                    LOCK_WAIT.as_secs()
                ));
            }
        }
    }
}

fn read_store(path: &Path) -> Result<Option<Store>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("runtime-state seal {} is unreadable: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read seal {}: {e}", path.display())),
    }
}

fn write_store(path: &Path, store: &Store) -> Result<(), String> {
    let text = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("cannot write seal {}: {e}", path.display()))
}

/// Compare the state with the seal (the lock must be held) and record any
/// difference as tampered. A project with no seal and no runtime state yet
/// is sealed as it is. Runtime state with no seal is not a first use: an
/// agent running as the same user can delete the seal, so that is recorded
/// as tampered too and a person has to accept the state.
fn check(root: &Path, store_path: &Path) -> Result<Vec<String>, String> {
    let now = snapshot(root);
    let mut store = match read_store(store_path)? {
        Some(store) => store,
        None => {
            let tampered = if now.is_empty() {
                Vec::new()
            } else {
                vec![NO_SEAL.to_string()]
            };
            let store = Store {
                version: 1,
                root: root.display().to_string(),
                files: now,
                tampered: tampered.clone(),
            };
            write_store(store_path, &store)?;
            return Ok(tampered);
        }
    };
    let found = differences(&store.files, &now);
    if !found.is_empty() {
        for item in found {
            if !store.tampered.contains(&item) {
                store.tampered.push(item);
            }
        }
        write_store(store_path, &store)?;
    }
    Ok(store.tampered)
}

/// Record the state as it is now, keeping any tamper already recorded.
fn reseal(root: &Path, store_path: &Path) -> Result<(), String> {
    let mut store = read_store(store_path)?.unwrap_or_default();
    store.version = 1;
    store.root = root.display().to_string();
    store.files = snapshot(root);
    write_store(store_path, &store)
}

extern "C" fn reseal_at_exit() {
    let Ok(mut active) = ACTIVE.lock() else {
        return;
    };
    if let Some(session) = active.take()
        && let Err(e) = reseal(&session.root, &session.store)
    {
        eprintln!("phronesis: WARNING — {e}");
    }
}

/// Open this process's sealed session for `root`: take the lock (held until
/// the process exits), check the state against the seal, and arrange for the
/// state to be resealed at exit. Returns the tampered entries, empty when the
/// state is as Phronesis left it; `Ok(None)` when the project is not sealed.
/// Calling it again in the same process returns the same answer.
pub fn enter(root: &Path) -> Result<Option<Vec<String>>, String> {
    if !enabled(root) {
        return Ok(None);
    }
    let mut active = ACTIVE
        .lock()
        .map_err(|_| "seal state poisoned".to_string())?;
    if let Some(session) = active.as_ref() {
        return Ok(Some(session.tampered.clone()));
    }
    let store = store_path(root)?;
    let file = lock(&store)?;
    let tampered = check(root, &store)?;
    *active = Some(Active {
        root: root.to_path_buf(),
        store,
        _lock: file,
        tampered: tampered.clone(),
    });
    // SAFETY: `reseal_at_exit` is a plain `extern "C" fn` with no arguments
    // that only touches process-global state behind a mutex; registering it
    // more than once is prevented by the `active` check above.
    unsafe {
        libc::atexit(reseal_at_exit);
    }
    Ok(Some(tampered))
}

/// Run one write to sealed state from a process with no session open (the
/// MCP server, `phr-mcp audit`): lock, check, write, reseal. Inside a session,
/// or for an unsealed project, it just runs `write`.
pub fn with<T>(root: &Path, write: impl FnOnce() -> T) -> T {
    if DEPTH.with(|d| d.get() > 0)
        || ACTIVE.lock().map(|a| a.is_some()).unwrap_or(false)
        || !enabled(root)
    {
        return write();
    }
    let _serial = WITH.lock();
    DEPTH.with(|d| d.set(d.get() + 1));
    let _depth = DepthGuard;
    let Ok(store) = store_path(root) else {
        return write();
    };
    let _lock = match lock(&store) {
        Ok(file) => file,
        Err(e) => {
            eprintln!("phronesis: WARNING — {e}");
            return write();
        }
    };
    if let Err(e) = check(root, &store) {
        eprintln!("phronesis: WARNING — {e}");
    }
    let out = write();
    if let Err(e) = reseal(root, &store) {
        eprintln!("phronesis: WARNING — {e}");
    }
    out
}

/// The block message pre-check prints for a tampered seal.
pub fn tamper_message(tampered: &[String]) -> String {
    format!(
        "Phronesis runtime state changed outside Phronesis: {}. A human must review it and run `phr-mcp seal reset` before any tool call is allowed",
        tampered.join(", ")
    )
}

/// `phr-mcp seal status`: exit 0 when intact, 1 when tampered.
pub fn status(root: &Path) -> Result<i32, String> {
    if !enabled(root) {
        println!(
            "runtime state is not sealed here (set \"seal_state\": true in .phronesis/scope.json)"
        );
        return Ok(0);
    }
    if !requested(root) {
        println!(
            "scope.json no longer asks for a seal; it stays in force until a person runs `phr-mcp seal reset`"
        );
    }
    let store = store_path(root)?;
    let _lock = lock(&store)?;
    let tampered = check(root, &store)?;
    println!("seal: {}", store.display());
    if tampered.is_empty() {
        println!("intact");
        Ok(0)
    } else {
        for item in &tampered {
            println!("tampered: {item}");
        }
        Ok(1)
    }
}

/// `phr-mcp seal reset`: a person accepts the project as it is now. The
/// governance pins are re-recorded (or dropped) to match the scope file, any
/// recorded tamper is cleared, and the seal is re-recorded, or removed when
/// the scope file no longer asks for one. This is the only way to change a
/// pinned scope file or to switch a seal off.
pub fn reset(root: &Path) -> Result<(), String> {
    let scope = crate::change_set::load_scope(root)?;
    let wanted = scope.as_ref().is_some_and(|s| s.seal_state());
    let existing = store_path(root).ok().filter(|store| store.exists());
    if !wanted && existing.is_none() {
        // No seal involved: only the pins.
        println!(
            "{}",
            crate::change_set::accept_governance(root, scope.as_ref())
        );
        return Ok(());
    }
    let store = store_path(root)?;
    let _lock = lock(&store)?;
    let previous = read_store(&store)?.map(|s| s.tampered).unwrap_or_default();
    // change-set.json is sealed state, so the pins are settled before the seal.
    println!(
        "{}",
        crate::change_set::accept_governance(root, scope.as_ref())
    );
    if wanted {
        write_store(
            &store,
            &Store {
                version: 1,
                root: root.display().to_string(),
                files: snapshot(root),
                tampered: Vec::new(),
            },
        )?;
        println!("seal reset ({} tampered entries cleared)", previous.len());
    } else {
        std::fs::remove_file(&store)
            .map_err(|e| format!("cannot remove seal {}: {e}", store.display()))?;
        println!("runtime-state seal switched off: scope.json no longer asks for it");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_name_changed_removed_and_added_files() {
        let recorded: BTreeMap<String, String> = [("a", "1"), ("b", "2")]
            .map(|(k, v)| (k.into(), v.into()))
            .into();
        let now: BTreeMap<String, String> = [("a", "9"), ("c", "3")]
            .map(|(k, v)| (k.into(), v.into()))
            .into();
        assert_eq!(
            differences(&recorded, &now),
            ["a (changed)", "b (removed)", "c (added)"]
        );
    }

    #[test]
    fn lock_files_are_not_sealed() {
        let dir = tempfile::tempdir().unwrap();
        let journey = dir.path().join(".phronesis/journey");
        std::fs::create_dir_all(&journey).unwrap();
        std::fs::write(journey.join("events.jsonl"), "x\n").unwrap();
        std::fs::write(journey.join("events.lock"), "").unwrap();
        let snap = snapshot(dir.path());
        assert!(snap.contains_key(".phronesis/journey/events.jsonl"));
        assert_eq!(snap.len(), 1);
    }
}
