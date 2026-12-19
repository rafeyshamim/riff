//! A tiny Chrome DevTools Protocol (CDP) client.
//!
//! CDP is the protocol browser dev tools use. It works over a WebSocket and
//! exchanges JSON messages:
//!
//! ```text
//! riff  ── {"id":1,"method":"Runtime.evaluate","params":{...}} ──▶  browser
//! riff  ◀── {"id":1,"result":{...}} ───────────────────────────────  browser
//! ```
//!
//! Every request gets a unique `id`; the browser answers with the same `id`.
//! We keep a map `id -> waiting caller` so many requests can be in flight at once.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{connect_async, tungstenite::Message};

/// How long we wait for the browser to answer one request.
const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// Requests that are waiting for an answer, by request id.
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>;

/// One open CDP connection (to a page or to the browser itself).
pub struct Cdp {
    /// Messages to send; a background task writes them to the socket.
    outgoing: mpsc::UnboundedSender<String>,
    pending: Pending,
    next_id: AtomicU64,
    /// Set to `true` when the socket is gone (browser closed or crashed).
    closed: Arc<AtomicBool>,
}

impl Cdp {
    /// Opens a WebSocket to `ws_url` (for example `ws://127.0.0.1:9333/devtools/page/…`).
    pub async fn connect(ws_url: &str) -> Result<Self> {
        let (socket, _) = connect_async(ws_url)
            .await
            .with_context(|| format!("could not connect to {ws_url}"))?;
        let (mut sink, mut stream) = socket.split();

        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::default();
        let closed = Arc::new(AtomicBool::new(false));

        // Writer task: sends queued messages. Ends when this `Cdp` is dropped.
        let writer_closed = closed.clone();
        tokio::spawn(async move {
            while let Some(text) = outgoing_rx.recv().await {
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            writer_closed.store(true, Ordering::SeqCst);
            let _ = sink.close().await;
        });

        // Reader task: hands each answer to the caller waiting for that id.
        let reader_pending = pending.clone();
        let reader_closed = closed.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else { continue };
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                // Messages without an id are events; riff does not need them.
                let Some(id) = value.get("id").and_then(Value::as_u64) else { continue };
                if let Some(waiter) = reader_pending.lock().unwrap().remove(&id) {
                    let _ = waiter.send(value);
                }
            }
            reader_closed.store(true, Ordering::SeqCst);
            // Dropping the waiters makes every pending call fail right away.
            reader_pending.lock().unwrap().clear();
        });

        Ok(Self { outgoing, pending, next_id: AtomicU64::new(1), closed })
    }

    /// `true` once the connection is gone. A new one must be opened then.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Sends one CDP command and returns its `result` object.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        if self.is_closed() {
            bail!("connection to the player was closed");
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (waiter, answer) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, waiter);

        let message = json!({ "id": id, "method": method, "params": params }).to_string();
        if self.outgoing.send(message).is_err() {
            self.pending.lock().unwrap().remove(&id);
            bail!("connection to the player was closed");
        }

        let response = match tokio::time::timeout(CALL_TIMEOUT, answer).await {
            Ok(Ok(value)) => value,
            Ok(Err(_)) => bail!("connection to the player was closed"),
            Err(_) => {
                self.pending.lock().unwrap().remove(&id);
                bail!("the player did not answer in time ({method})");
            }
        };

        if let Some(error) = response.get("error") {
            let text = error.get("message").and_then(Value::as_str).unwrap_or("unknown error");
            bail!("browser error in {method}: {text}");
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Runs JavaScript inside the page and returns its value as JSON.
    ///
    /// Promises are awaited, so `expression` may be an `async` function call.
    /// A thrown JavaScript error becomes a Rust error with the same message.
    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let result = self
            .call(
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
