//! Long-lived agent processes speaking JSON lines on stdio (Claude Code's
//! `stream-json`, `codex app-server`), kept per SAME session between turns
//! and released when idle.

use crate::adapters::{close_stdin, shared_stdin, SharedStdin, STDERR_TAIL_LINES};
use anyhow::{anyhow, Context, Result};
use same_acp::exec::{build_command, ExecTarget};
use same_core::{EventBus, ProviderConfig, SameEvent};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Child;
use tokio::sync::{mpsc, Mutex};

/// How long a process may sit unused before it is shut down. The next turn
/// resumes the conversation in a new one.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How often an exit is polled for while waiting on a [`LineProcess`].
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(25);

/// The child of a [`LineProcess`], shared (weakly) with its pool so the pool
/// can kill it synchronously even while a turn holds the process.
type SharedChild = Arc<std::sync::Mutex<Child>>;

/// A child process whose stdout is read line by line in the background.
pub(crate) struct LineProcess {
    child: SharedChild,
    pub stdin: SharedStdin,
    /// Stdout lines; `None` once the process closed stdout (exited).
    pub lines: mpsc::UnboundedReceiver<String>,
    stderr_tail: Arc<std::sync::Mutex<VecDeque<String>>>,
}

impl LineProcess {
    pub async fn spawn(
        provider: &ProviderConfig,
        args: &[String],
        cwd: &Path,
        target: &ExecTarget,
        events: &EventBus,
        session_id: &str,
    ) -> Result<Self> {
        let mut cmd = build_command(target, &provider.command, args, cwd, &provider.env).await;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn '{}'", provider.command))?;
        let stdin = shared_stdin(&mut child)?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("Failed to capture agent stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("Failed to capture agent stderr"))?;

        let (tx, lines) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let stderr_tail = Arc::new(std::sync::Mutex::new(VecDeque::new()));
        {
            let events = events.clone();
            let sid = session_id.to_string();
            let pid = provider.id.clone();
            let tail = stderr_tail.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = reader.next_line().await {
                    {
                        let mut tail = tail.lock().unwrap();
                        if tail.len() == STDERR_TAIL_LINES {
                            tail.pop_front();
                        }
                        tail.push_back(line.clone());
                    }
                    events.publish(SameEvent::AgentLog {
                        session_id: Some(sid.clone()),
                        provider_id: pid.clone(),
                        line,
                    });
                }
            });
        }

        Ok(Self {
            child: Arc::new(std::sync::Mutex::new(child)),
            stdin,
            lines,
            stderr_tail,
        })
    }

    /// Discards output left over from an earlier turn.
    pub fn drain(&mut self) {
        while self.lines.try_recv().is_ok() {}
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.lock().unwrap().try_wait(), Ok(None))
    }

    /// Waits up to `timeout` for the process to exit. Polls `try_wait` (a
    /// plain syscall) so the wait does not depend on the runtime the child
    /// was spawned on still running.
    async fn wait_for_exit(&self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.child.lock().unwrap().try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(_) => return None,
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(EXIT_POLL_INTERVAL).await;
        }
    }

    pub fn stderr_tail(&self) -> Vec<String> {
        self.stderr_tail.lock().unwrap().iter().cloned().collect()
    }

    /// Waits briefly for the process to exit after stdout closed, so its
    /// exit code and last stderr lines are available.
    pub async fn wait_exit(&mut self) -> Option<i32> {
        let status = self.wait_for_exit(Duration::from_secs(3)).await;
        // Let stderr catch up.
        tokio::time::sleep(Duration::from_millis(100)).await;
        status.and_then(|s| s.code())
    }

    /// Closes stdin so the agent can exit on its own (a kill through
    /// `wsl.exe` may not reach the Linux process), then kills it if needed.
    pub async fn shutdown(self) {
        close_stdin(&self.stdin).await;
        if self.wait_for_exit(Duration::from_secs(3)).await.is_none() {
            let _ = self.child.lock().unwrap().start_kill();
            // Reap it; the kill itself does not wait.
            let _ = self.wait_for_exit(Duration::from_secs(1)).await;
        }
    }
}

/// A process kept for one SAME session.
pub(crate) trait Pooled: Send + 'static {
    fn process(&mut self) -> &mut LineProcess;
    fn into_process(self) -> LineProcess;
    /// What the process was started with; a different one needs a new
    /// process.
    fn fingerprint(&self) -> &str;
}

struct Slot<T> {
    process: Option<T>,
    provider_id: Option<String>,
    last_used: Instant,
}

/// Per-session processes. A turn holds its session's slot for its whole
/// run, so the idle reaper (which only tries the lock) never stops a process
/// mid-turn.
pub(crate) struct Pool<T> {
    slots: std::sync::Mutex<HashMap<String, Arc<Mutex<Slot<T>>>>>,
    /// Every process put into a slot, for [`Pool::kill_all_now`]. Weak, so a
    /// process that was shut down or dropped drops out on its own.
    children: Arc<std::sync::Mutex<Vec<Weak<std::sync::Mutex<Child>>>>>,
}

pub(crate) struct Lease<T: 'static> {
    guard: tokio::sync::OwnedMutexGuard<Slot<T>>,
    children: Arc<std::sync::Mutex<Vec<Weak<std::sync::Mutex<Child>>>>>,
}

impl<T: Pooled> Lease<T> {
    /// The live process for this fingerprint, if there is one; a dead or
    /// differently started process is shut down first.
    pub async fn reusable(&mut self, fingerprint: &str) -> Option<&mut T> {
        let keep = match self.guard.process.as_mut() {
            Some(p) => p.fingerprint() == fingerprint && p.process().is_alive(),
            None => false,
        };
        if !keep {
            if let Some(old) = self.guard.process.take() {
                shutdown_pooled(old).await;
            }
            return None;
        }
        self.guard.process.as_mut()
    }

    pub fn set_provider_id(&mut self, provider_id: &str) {
        self.guard.provider_id = Some(provider_id.to_string());
    }

    pub fn put(&mut self, mut process: T) -> &mut T {
        let child = Arc::downgrade(&process.process().child);
        {
            let mut children = self.children.lock().unwrap();
            children.retain(|c| c.strong_count() > 0);
            children.push(child);
        }
        self.guard.process.insert(process)
    }

    pub fn get(&mut self) -> Option<&mut T> {
        self.guard.process.as_mut()
    }

    /// Drops the process after a failure that leaves it unusable.
    pub async fn discard(&mut self) {
        if let Some(old) = self.guard.process.take() {
            shutdown_pooled(old).await;
        }
    }
}

impl<T> Drop for Lease<T> {
    fn drop(&mut self) {
        self.guard.last_used = Instant::now();
    }
}

async fn shutdown_pooled<T: Pooled>(p: T) {
    p.into_process().shutdown().await;
}

impl<T: Pooled> Default for Pool<T> {
    fn default() -> Self {
        Self {
            slots: std::sync::Mutex::new(HashMap::new()),
            children: Arc::default(),
        }
    }
}

impl<T: Pooled> Pool<T> {
    /// Waits for the session's slot (another turn of it may still be ending).
    pub async fn lease(&self, session_id: &str) -> Lease<T> {
        let slot = self
            .slots
            .lock()
            .unwrap()
            .entry(session_id.to_string())
            .or_insert_with(|| {
                Arc::new(Mutex::new(Slot {
                    process: None,
                    provider_id: None,
                    last_used: Instant::now(),
                }))
            })
            .clone();
        Lease {
            guard: slot.lock_owned().await,
            children: self.children.clone(),
        }
    }

    /// Shuts down the session's process (deleted session, switched agent).
    pub async fn release(&self, session_id: &str) {
        let slot = self.slots.lock().unwrap().remove(session_id);
        if let Some(slot) = slot {
            let mut guard = slot.lock().await;
            if let Some(p) = guard.process.take() {
                shutdown_pooled(p).await;
            }
        }
    }

    /// Shuts down processes idle longer than `timeout`; busy ones are skipped.
    pub async fn reap_idle(&self, timeout: Duration) {
        let slots: Vec<Arc<Mutex<Slot<T>>>> =
            self.slots.lock().unwrap().values().cloned().collect();
        for slot in slots {
            let Ok(mut guard) = slot.try_lock() else {
                continue;
            };
            if guard.process.is_some() && guard.last_used.elapsed() >= timeout {
                if let Some(p) = guard.process.take() {
                    shutdown_pooled(p).await;
                }
            }
        }
    }

    /// Shuts down idle processes belonging to `provider_id`; busy (leased)
    /// slots and slots belonging to other providers are left untouched.
    pub async fn evict_idle_for_provider(&self, provider_id: &str) {
        let slots: Vec<Arc<Mutex<Slot<T>>>> =
            self.slots.lock().unwrap().values().cloned().collect();
        for slot in slots {
            let Ok(mut guard) = slot.try_lock() else {
                continue;
            };
            if guard.provider_id.as_deref() == Some(provider_id) {
                if let Some(p) = guard.process.take() {
                    shutdown_pooled(p).await;
                }
            }
        }
    }

    /// Shuts every process down, all at once so one slow process does not
    /// delay the others. Waits for busy slots to be released (their turns
    /// should be cancelled first); [`Pool::kill_all_now`] covers a turn that
    /// does not end.
    pub async fn shutdown_all(&self) {
        let slots: Vec<Arc<Mutex<Slot<T>>>> =
            self.slots.lock().unwrap().drain().map(|(_, s)| s).collect();
        let mut stops = tokio::task::JoinSet::new();
        for slot in slots {
            stops.spawn(async move {
                let process = slot.lock().await.process.take();
                if let Some(p) = process {
                    shutdown_pooled(p).await;
                }
            });
        }
        while stops.join_next().await.is_some() {}
    }

    /// Kills every live process right away, including ones a running turn
    /// holds, without waiting for them to exit. Needs no runtime, so it also
    /// works while (or after) the runtime shuts down.
    pub fn kill_all_now(&self) {
        let children: Vec<_> = std::mem::take(&mut *self.children.lock().unwrap());
        for child in children.iter().filter_map(Weak::upgrade) {
            // A poisoned lock still holds a usable child.
            let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(child.try_wait(), Ok(None)) {
                let _ = child.start_kill();
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct TestProcess(LineProcess);

    impl Pooled for TestProcess {
        fn process(&mut self) -> &mut LineProcess {
            &mut self.0
        }
        fn into_process(self) -> LineProcess {
            self.0
        }
        fn fingerprint(&self) -> &str {
            ""
        }
    }

    /// A process that ignores its stdin closing, like a stuck agent.
    fn stubborn_process() -> (TestProcess, SharedChild) {
        let mut child = tokio::process::Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = shared_stdin(&mut child).unwrap();
        let (_tx, lines) = mpsc::unbounded_channel();
        let child = Arc::new(std::sync::Mutex::new(child));
        let process = LineProcess {
            child: child.clone(),
            stdin,
            lines,
            stderr_tail: Arc::default(),
        };
        (TestProcess(process), child)
    }

    async fn exits_within(child: &SharedChild, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.lock().unwrap().try_wait() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn kill_all_now_kills_a_process_held_by_a_running_turn() {
        let pool = Pool::<TestProcess>::default();
        let (process, child) = stubborn_process();
        let mut lease = pool.lease("s1").await;
        lease.put(process);

        // The lease stays held, as by a turn that never ends.
        pool.kill_all_now();
        assert!(exits_within(&child, Duration::from_secs(2)).await);
        drop(lease);
    }

    #[tokio::test]
    async fn busy_slot_does_not_block_stopping_others_and_is_killed_after_timeout() {
        let pool = Pool::<TestProcess>::default();
        let (held, held_child) = stubborn_process();
        let mut lease = pool.lease("busy").await;
        lease.put(held);
        let (idle, idle_child) = stubborn_process();
        pool.lease("idle").await.put(idle);

        // The busy slot is never released, so shutdown_all cannot finish; the
        // idle process is still stopped (killed after its 3s grace).
        let finished = tokio::time::timeout(Duration::from_secs(4), pool.shutdown_all()).await;
        assert!(finished.is_err());
        assert!(matches!(idle_child.lock().unwrap().try_wait(), Ok(Some(_))));
        assert!(matches!(held_child.lock().unwrap().try_wait(), Ok(None)));

        // What `stop_agents` does once its timeout expires.
        pool.kill_all_now();
        assert!(exits_within(&held_child, Duration::from_secs(2)).await);
        drop(lease);
    }

    #[tokio::test]
    async fn shutdown_all_stops_processes_concurrently() {
        let pool = Pool::<TestProcess>::default();
        let mut children = Vec::new();
        for sid in ["s1", "s2", "s3"] {
            let (process, child) = stubborn_process();
            pool.lease(sid).await.put(process);
            children.push(child);
        }

        // Each process takes the full 3s grace period before it is killed;
        // one after another that would be 9s or more.
        let start = Instant::now();
        pool.shutdown_all().await;
        assert!(
            start.elapsed() < Duration::from_secs(6),
            "shutdown_all took {:?}",
            start.elapsed()
        );
        for child in &children {
            assert!(matches!(child.lock().unwrap().try_wait(), Ok(Some(_))));
        }
    }
}
