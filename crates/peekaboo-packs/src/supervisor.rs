//! In-process supervisor for optional sidecar packs.
//!
//! A sidecar is spawned on the first request and kept alive only while the host
//! process is alive and requests keep arriving. An in-process reaper thread kills
//! any sidecar that has been idle for `idle_secs` (default 30 s); `Drop` kills all
//! remaining children. There is no daemon, no auto-start and no telemetry.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::store::ResolvedPack;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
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
pub struct PackSupervisor {
    state: Arc<Mutex<HashMap<String, RunningPack>>>,
    stop: Arc<AtomicBool>,
    reaper: Option<JoinHandle<()>>,
}

impl PackSupervisor {
    pub fn new() -> Self {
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
        }
    }

    /// Sends one line-delimited JSON request and returns the sidecar's JSON object.
    pub fn call(&self, pack: &ResolvedPack, request: &Value) -> Result<Value, String> {
        if !request.is_object() {
            return Err("pack request must be a JSON object".to_string());
        }
        let line = serde_json::to_string(request).map_err(|err| err.to_string())?;
        let mut map = self
            .state
            .lock()
            .map_err(|_| "pack supervisor state is poisoned".to_string())?;

        // Respawn if the sidecar has been idle or exited unexpectedly.
        let needs_spawn = match map.get_mut(&pack.name) {
            None => true,
            Some(running) => {
                if Instant::now().duration_since(running.last_used) >= running.idle
                    || running.child.try_wait().ok().flatten().is_some()
                {
                    if let Some(old) = map.remove(&pack.name) {
                        old.terminate();
                    }
                    true
                } else {
                    false
                }
            }
        };
        if needs_spawn {
            let running = spawn(pack)?;
            map.insert(pack.name.clone(), running);
        }

        let running = map.get_mut(&pack.name).unwrap();
        running
            .stdin
            .write_all(line.as_bytes())
            .and_then(|_| running.stdin.write_all(b"\n"))
            .and_then(|_| running.stdin.flush())
            .map_err(|err| format!("cannot write to pack '{}': {err}", pack.name))?;
        let reply = running.rx.recv_timeout(REQUEST_TIMEOUT).map_err(|err| {
            format!(
                "pack '{}' did not return a JSON line within {}s ({err})",
                pack.name,
                REQUEST_TIMEOUT.as_secs()
            )
        })?;
        let value: Value = serde_json::from_str(reply.trim())
            .map_err(|err| format!("pack '{}' returned invalid JSON line: {err}", pack.name))?;
        if !value.is_object() {
            return Err(format!("pack '{}' must return a JSON object", pack.name));
        }
        running.last_used = Instant::now();
        Ok(value)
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
