//! In-process supervisor for optional sidecar packs.
//!
//! A sidecar is spawned on the first request and kept alive only while the host
//! process is alive and requests keep arriving. An in-process reaper thread kills
//! any sidecar that has been idle for `idle_secs` (default 30 s); `Drop` kills all
//! remaining children. There is no daemon, no auto-start and no telemetry.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::quarantine::{QuarantineStore, default_reason, now_secs};
use crate::store::ResolvedPack;

const REAP_TICK: Duration = Duration::from_millis(100);

struct RunningPack {
    child: Child,
    stdin: ChildStdin,
    rx: std::sync::mpsc::Receiver<String>,
    reader: Option<JoinHandle<()>>,
    last_used: Instant,
    idle: Duration,
}

impl RunningPack {
    fn terminate(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

/// Owns zero or one running sidecar per pack name; reaps idle children itself.
///
/// When constructed with a quarantine store (see [`PackSupervisor::with_quarantine_root`]),
/// a sidecar that crashes three times within five minutes is quarantined and refused
/// until `peekaboo pack reset <name>` clears the record (M4-06).
pub struct PackSupervisor {
    state: Arc<Mutex<HashMap<String, RunningPack>>>,
    stop: Arc<AtomicBool>,
    reaper: Option<JoinHandle<()>>,
    quarantine: Option<QuarantineStore>,
}

impl PackSupervisor {
    /// In-memory supervisor without persistent crash quarantine.
    pub fn new() -> Self {
        Self::with_quarantine(None)
    }

    /// Supervisor that persists crash history under `<root>/quarantine/`.
    pub fn with_quarantine_root(root: impl AsRef<Path>) -> Self {
        Self::with_quarantine(Some(QuarantineStore::new(root.as_ref())))
    }

    pub fn with_quarantine(quarantine: Option<QuarantineStore>) -> Self {
        let state = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reaper_state = Arc::clone(&state);
        let reaper_stop = Arc::clone(&stop);
        let reaper = thread::spawn(move || {
            while !reaper_stop.load(Ordering::Relaxed) {
                thread::sleep(REAP_TICK);
                let mut map = match reaper_state.lock() {
                    Ok(map) => map,
                    Err(_) => break,
                };
                reap_locked(&mut map, Instant::now());
            }
        });
        Self {
            state,
            stop,
            reaper: Some(reaper),
            quarantine,
        }
    }

    /// Sends one line-delimited JSON request and returns the sidecar's JSON object.
    ///
    /// Spawn failures, broken pipes, unexpected exits and timeouts are recorded as
    /// crashes; the third crash inside five minutes quarantines the pack and later
    /// calls fail with a quarantine error instead of launching it again.
    pub fn call(&self, pack: &ResolvedPack, request: &Value) -> Result<Value, String> {
        if !request.is_object() {
            return Err("pack request must be a JSON object".to_string());
        }
        match self.quarantine_reason(&pack.name) {
            Ok(Some(reason)) => {
                return Err(format!("pack '{}' is quarantined: {reason}", pack.name));
            }
            Ok(None) => {}
            Err(err) => {
                return Err(format!("pack '{}' cannot be launched: {err}", pack.name));
            }
        }
        let line = serde_json::to_string(request).map_err(|err| err.to_string())?;
        let mut map = self
            .state
            .lock()
            .map_err(|_| "pack supervisor state is poisoned".to_string())?;

        // Inspect any existing child: a process that exited on its own is a crash;
        // an idle one is a clean restart.
        let mut exited_unexpectedly = false;
        let needs_spawn = match map.get_mut(&pack.name) {
            None => true,
            Some(running) => match running.child.try_wait() {
                Ok(Some(_)) => {
                    exited_unexpectedly = true;
                    true
                }
                Ok(None) => Instant::now().duration_since(running.last_used) >= running.idle,
                Err(_) => {
                    exited_unexpectedly = true;
                    true
                }
            },
        };
        if needs_spawn {
            if let Some(old) = map.remove(&pack.name) {
                old.terminate();
            }
            if exited_unexpectedly && let Some(reason) = self.note_crash(&pack.name) {
                return Err(format!("pack '{}' is quarantined: {reason}", pack.name));
            }
            match spawn(pack) {
                Ok(running) => {
                    map.insert(pack.name.clone(), running);
                }
                Err(err) => {
                    let _ = self.note_crash(&pack.name);
                    return Err(err);
                }
            }
        }

        let write_result = {
            let running = map.get_mut(&pack.name).expect("sidecar was just spawned");
            running
                .stdin
                .write_all(line.as_bytes())
                .and_then(|_| running.stdin.write_all(b"\n"))
                .and_then(|_| running.stdin.flush())
        };
        if let Err(err) = write_result {
            if let Some(old) = map.remove(&pack.name) {
                old.terminate();
            }
            let _ = self.note_crash(&pack.name);
            return Err(format!("cannot write to pack '{}': {err}", pack.name));
        }
        let reply_result = {
            let running = map.get_mut(&pack.name).expect("sidecar was just spawned");
            running.rx.recv_timeout(pack.timeout)
        };
        let reply = match reply_result {
            Ok(reply) => reply,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if let Some(old) = map.remove(&pack.name) {
                    old.terminate();
                }
                let _ = self.note_crash(&pack.name);
                return Err(format!(
                    "pack '{}' did not return a JSON line within {}s (timeout)",
                    pack.name,
                    pack.timeout.as_secs()
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(old) = map.remove(&pack.name) {
                    old.terminate();
                }
                let _ = self.note_crash(&pack.name);
                return Err(format!("pack '{}' exited before replying", pack.name));
            }
        };
        let value: Value = serde_json::from_str(reply.trim())
            .map_err(|err| format!("pack '{}' returned invalid JSON line: {err}", pack.name))?;
        if !value.is_object() {
            return Err(format!("pack '{}' must return a JSON object", pack.name));
        }
        if let Some(running) = map.get_mut(&pack.name) {
            running.last_used = Instant::now();
        }
        Ok(value)
    }

    fn quarantine_reason(&self, name: &str) -> Result<Option<String>, String> {
        match self.quarantine.as_ref() {
            Some(quarantine) => quarantine.quarantine_reason(name),
            None => Ok(None),
        }
    }

    /// Records one crash for `name`; returns the quarantine reason when this crash
    /// reached the threshold.
    fn note_crash(&self, name: &str) -> Option<String> {
        let quarantine = self.quarantine.as_ref()?;
        match quarantine.record_crash(name, now_secs()) {
            Ok(outcome) if outcome.quarantined => Some(
                outcome
                    .reason
                    .unwrap_or_else(|| default_reason(name, outcome.crashes_in_window)),
            ),
            _ => None,
        }
    }

    /// Kills sidecars whose idle timeout has elapsed. Returns how many were stopped.
    pub fn reap_idle(&self) -> usize {
        let mut map = self
            .state
            .lock()
            .expect("pack supervisor state is poisoned");
        reap_locked(&mut map, Instant::now())
    }

    /// Whether a live sidecar process currently exists for `name`.
    pub fn is_running(&self, name: &str) -> bool {
        let mut map = self
            .state
            .lock()
            .expect("pack supervisor state is poisoned");
        let alive = match map.get_mut(name) {
            Some(pack) => matches!(pack.child.try_wait(), Ok(None)),
            None => false,
        };
        if !alive && let Some(pack) = map.remove(name) {
            pack.terminate();
        }
        alive
    }

    /// Kills all sidecars immediately.
    pub fn shutdown_all(&self) {
        let mut map = self
            .state
            .lock()
            .expect("pack supervisor state is poisoned");
        for (_, pack) in map.drain() {
            pack.terminate();
        }
    }
}

impl Default for PackSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PackSupervisor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shutdown_all();
        if let Some(reaper) = self.reaper.take() {
            let _ = reaper.join();
        }
    }
}

fn reap_locked(map: &mut HashMap<String, RunningPack>, now: Instant) -> usize {
    let idle: Vec<String> = map
        .iter()
        .filter(|(_, pack)| now.duration_since(pack.last_used) >= pack.idle)
        .map(|(name, _)| name.clone())
        .collect();
    let count = idle.len();
    for name in idle {
        if let Some(pack) = map.remove(&name) {
            pack.terminate();
        }
    }
    count
}

fn spawn(pack: &ResolvedPack) -> Result<RunningPack, String> {
    let mut child = Command::new(&pack.path)
        .args(&pack.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("cannot start pack '{}': {err}", pack.name))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("pack '{}' has no stdin pipe", pack.name))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("pack '{}' has no stdout pipe", pack.name))?;
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(line) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    Ok(RunningPack {
        child,
        stdin,
        rx,
        reader: Some(reader),
        last_used: Instant::now(),
        idle: Duration::from_secs(pack.idle_secs.max(1)),
    })
}
