//! A tiny Chrome DevTools Protocol (CDP) client over a pipe.
//!
//! CDP is the protocol browser dev tools use. riff starts the browser with
//! `--remote-debugging-pipe`: the browser reads commands from its file
//! descriptor 3 and writes answers to 4. Each message is JSON ending in a NUL
//! byte. No network port is opened, so no other program can connect.
//!
//! ```text
//! riff ── {"id":1,"sessionId":"…","method":"Runtime.evaluate",…}\0 ──▶ fd 3  browser
//! riff ◀── {"id":1,"sessionId":"…","result":{…}}\0 ─────────────────── fd 4  browser
//! ```
//!
//! Every request gets a unique `id`; the browser answers with the same `id`.
//! A map `id -> waiting caller` lets many requests be in flight at once.
//! Commands for a page carry the `sessionId` from `Target.attachToTarget`.

use std::{
    collections::{HashMap, HashSet},
    os::fd::OwnedFd,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe,
    sync::{mpsc, oneshot},
};

/// How long we wait for the browser to answer one request.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Largest message accepted from the browser. Real answers are far smaller;
/// this only stops a broken browser from filling the memory.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

/// Requests that are waiting for an answer, by request id.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

/// Locks a mutex even if another thread panicked while holding it: the data
/// here (maps of waiters) stays valid, so riff keeps working instead of crashing.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The connection to the browser.
pub struct Cdp {
    /// Messages to send; a background task writes them to the pipe.
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    pending: Pending,
    next_id: AtomicU64,
    /// Set to `true` when the pipe is gone (browser closed or crashed).
    closed: Arc<AtomicBool>,
    /// Page sessions that ended (page closed or crashed).
    ended_sessions: Arc<Mutex<HashSet<String>>>,
}

impl Cdp {
    /// Talks to the browser through our ends of its two pipes:
    /// `to_browser` (its fd 3) and `from_browser` (its fd 4).
    pub fn from_pipes(to_browser: OwnedFd, from_browser: OwnedFd) -> Result<Self> {
        let mut writer = pipe::Sender::from_owned_fd(to_browser)?;
        let mut reader = pipe::Receiver::from_owned_fd(from_browser)?;

        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending: Pending = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));
        let ended_sessions: Arc<Mutex<HashSet<String>>> = Arc::default();

        // Writer task: sends queued messages. Ends when this `Cdp` is dropped
        // (the channel closes), which also closes our end of the pipe.
        let writer_closed = closed.clone();
        tokio::spawn(async move {
            while let Some(mut message) = outgoing_rx.recv().await {
                message.push(0);
                if writer.write_all(&message).await.is_err() {
                    break;
                }
            }
            writer_closed.store(true, Ordering::SeqCst);
        });

        // Reader task: splits the byte stream at NUL bytes and hands each answer
        // to the caller waiting for that id.
        let (reader_pending, reader_closed, reader_ended) =
            (pending.clone(), closed.clone(), ended_sessions.clone());
        tokio::spawn(async move {
            let mut buffer: Vec<u8> = Vec::with_capacity(64 * 1024);
            let mut chunk = vec![0u8; 64 * 1024];
            'read: loop {
                let count = match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                buffer.extend_from_slice(&chunk[..count]);
                while let Some(end) = buffer.iter().position(|&b| b == 0) {
                    let message: Vec<u8> = buffer.drain(..=end).collect();
                    handle_message(&message[..end], &reader_pending, &reader_ended);
                }
                if buffer.len() > MAX_MESSAGE {
                    break 'read;
                }
            }
            reader_closed.store(true, Ordering::SeqCst);
            // Dropping the waiters makes every pending call fail right away.
            lock(&reader_pending).clear();
        });

        Ok(Self { outgoing, pending, next_id: AtomicU64::new(1), closed, ended_sessions })
    }

    /// `true` once the pipe is gone. The browser must be started again then.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// `true` when the page of `session` was closed or crashed.
    pub fn session_ended(&self, session: &str) -> bool {
        lock(&self.ended_sessions).contains(session)
    }

    /// Sends one CDP command (to a page when `session` is set) and returns
    /// its `result` object.
    pub async fn call(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        if self.is_closed() {
            bail!("connection to the player was closed");
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (waiter, answer) = oneshot::channel();
        lock(&self.pending).insert(id, waiter);

        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        if self.outgoing.send(message.to_string().into_bytes()).is_err() {
            lock(&self.pending).remove(&id);
            bail!("connection to the player was closed");
        }

        let response = match tokio::time::timeout(CALL_TIMEOUT, answer).await {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => bail!("connection to the player was closed"),
            Err(_) => {
                lock(&self.pending).remove(&id);
                bail!("the player did not answer in time ({method})");
            }
        };

        if let Some(error) = response.get("error") {
            let text = error.get("message").and_then(Value::as_str).unwrap_or("unknown error");
            bail!("browser error in {method}: {text}");
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }
}

/// One message from the browser: an answer (has `id`) or an event.
fn handle_message(bytes: &[u8], pending: &Pending, ended: &Mutex<HashSet<String>>) {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else { return };
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        // The caller may have given up (timeout); then nobody is waiting.
        if let Some(waiter) = lock(pending).remove(&id) {
            let _ = waiter.send(value);
        }
        return;
    }
    // Events: riff only needs to know when its page goes away.
    let session = match value.get("method").and_then(Value::as_str) {
        Some("Target.detachedFromTarget") => value.pointer("/params/sessionId"),
        Some("Inspector.targetCrashed" | "Inspector.detached") => value.get("sessionId"),
        _ => None,
    };
    if let Some(session) = session.and_then(Value::as_str) {
        lock(ended).insert(session.to_string());
    }
}

/// The music page inside the browser (one CDP session).
pub struct Page {
    pub cdp: Arc<Cdp>,
    pub session: String,
}

impl Page {
    /// `true` when this page can no longer be used (browser or page gone).
    pub fn is_closed(&self) -> bool {
        self.cdp.is_closed() || self.cdp.session_ended(&self.session)
    }

    /// Runs JavaScript inside the page and returns its value as JSON.
    ///
    /// Promises are awaited, so `expression` may be an `async` function call.
    /// A thrown JavaScript error becomes a Rust error with the same message.
    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let result = self
            .cdp
            .call(
                Some(&self.session),
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": true,
                    "returnByValue": true,
                    // Lets `play()` work as if the user clicked (autoplay rules).
                    "userGesture": true,
                }),
            )
            .await?;

        if let Some(exception) = result.get("exceptionDetails") {
            let text = exception
                .pointer("/exception/description")
                .and_then(Value::as_str)
                .or_else(|| exception.get("text").and_then(Value::as_str))
                .unwrap_or("unknown JavaScript error");
            // Only the first line; the rest is a JavaScript stack trace.
            bail!("{}", text.lines().next().unwrap_or(text));
        }
        Ok(result.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_reach_their_caller_and_events_mark_ended_pages() {
        let pending: Pending = Arc::default();
        let ended = Mutex::new(HashSet::new());
        let (tx, mut rx) = oneshot::channel();
        lock(&pending).insert(7, tx);
        handle_message(br#"{"id":7,"result":{"ok":true}}"#, &pending, &ended);
        assert_eq!(rx.try_recv().unwrap()["result"]["ok"], true);
        assert!(lock(&pending).is_empty());

        handle_message(br#"{"id":99,"result":{}}"#, &pending, &ended); // nobody waits: ignored
        handle_message(b"not json", &pending, &ended); // ignored, no panic
        handle_message(
            br#"{"method":"Target.detachedFromTarget","params":{"sessionId":"S1"}}"#,
            &pending,
            &ended,
        );
        handle_message(
            br#"{"method":"Inspector.targetCrashed","sessionId":"S2"}"#,
            &pending,
            &ended,
        );
        assert!(lock(&ended).contains("S1") && lock(&ended).contains("S2"));
    }
}
