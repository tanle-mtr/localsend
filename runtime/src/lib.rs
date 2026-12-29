//! Shared, UI-free LocalSend runtime used by every native client.
//!
//! A [`Runtime`] owns a background Tokio runtime running the TLS HTTP server,
//! multicast discovery and transfer sessions. Host applications (WinUI, WPF,
//! SwiftUI, GTK, Compose) only start it, poll JSON events and send commands.
//! All methods are synchronous so every FFI binding follows the same contract.

mod engine;
mod storage;

pub use storage::{DeviceKind, Options};

use anyhow::Result;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Maximum number of queued events kept for a host that polls slowly.
const MAX_EVENTS: usize = 512;

/// Decision for an incoming transfer request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiveDecision {
    Accept = 1,
    Decline = 2,
    AcceptAndPair = 3,
}

impl ReceiveDecision {
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Accept),
            2 => Some(Self::Decline),
            3 => Some(Self::AcceptAndPair),
            _ => None,
        }
    }
}

pub(crate) enum Command {
    SendFiles {
        fingerprint: String,
        paths: Vec<String>,
    },
    SendText {
        fingerprint: String,
        text: String,
    },
    DecideReceive {
        session_id: String,
        decision: ReceiveDecision,
    },
    CancelSend,
    PairDevice(String),
    SetAlias(String),
    Shutdown,
}

pub(crate) type EventQueue = Arc<Mutex<VecDeque<Value>>>;

pub(crate) fn push_event(queue: &EventQueue, event: Value) {
    if let Ok(mut q) = queue.lock() {
        if q.len() >= MAX_EVENTS {
            q.pop_front();
        }
        q.push_back(event);
    }
}

/// A running LocalSend node. Call [`Runtime::stop`] before dropping.
pub struct Runtime {
    tokio_rt: tokio::runtime::Runtime,
    cmd_tx: std::sync::mpsc::Sender<Command>,
    events: EventQueue,
    status: Arc<Mutex<Value>>,
}

impl Runtime {
    /// Starts the server and discovery using the host-supplied options.
    pub fn start(options: Options) -> Result<Self> {
        let storage = Arc::new(storage::Storage::load(&options)?);
        let tokio_rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .thread_name("localsend-runtime")
            .build()?;
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Command>();
        let events: EventQueue = Arc::new(Mutex::new(VecDeque::new()));
        let status = Arc::new(Mutex::new(serde_json::json!({
            "alias": storage.identity.alias,
            "fingerprint": storage.identity.fingerprint,
            "port": storage.identity.port,
            "destination": storage.destination.to_string_lossy(),
            "devices": [],
            "transfers": [],
        })));

        let engine_storage = storage.clone();
        let engine_events = events.clone();
        let error_events = events.clone();
        let engine_status = status.clone();
        tokio_rt.spawn(async move {
            // Bridge the blocking command channel into Tokio's async world.
            let (async_tx, async_rx) = tokio::sync::mpsc::channel::<Command>(64);
            std::thread::spawn(move || {
                for cmd in cmd_rx {
                    if async_tx.blocking_send(cmd).is_err() {
                        break;
                    }
                }
            });
            if let Err(err) = engine::run(engine_storage, async_rx, engine_events, engine_status).await
            {
                push_event(
                    &error_events,
                    serde_json::json!({"type": "error", "message": format!("{err:#}")}),
                );
            }
        });

        Ok(Self {
            tokio_rt,
            cmd_tx,
            events,
            status,
        })
    }

    /// Drains up to `max` queued events without blocking.
    pub fn poll_events(&self, max: usize) -> Vec<Value> {
        let mut out = Vec::new();
        if let Ok(mut queue) = self.events.lock() {
            for _ in 0..max {
                match queue.pop_front() {
                    Some(event) => out.push(event),
                    None => break,
                }
            }
        }
        out
    }

    /// Current status snapshot: identity, discovered devices and active transfers.
    pub fn status_json(&self) -> String {
        match self.status.lock() {
            Ok(value) => value.to_string(),
            Err(_) => "{}".to_string(),
        }
    }

    /// Only the discovered device list, as a JSON array.
    pub fn devices_json(&self) -> String {
        match self.status.lock() {
            Ok(value) => value
                .get("devices")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([]))
                .to_string(),
            Err(_) => "[]".to_string(),
        }
    }

    pub fn send_files(&self, fingerprint: &str, paths: Vec<String>) -> Result<()> {
        self.cmd_tx
            .send(Command::SendFiles {
                fingerprint: fingerprint.to_string(),
                paths,
            })
            .map_err(|_| anyhow::anyhow!("runtime is stopped"))
    }

    pub fn send_text(&self, fingerprint: &str, text: String) -> Result<()> {
        self.cmd_tx
            .send(Command::SendText {
                fingerprint: fingerprint.to_string(),
                text,
            })
            .map_err(|_| anyhow::anyhow!("runtime is stopped"))
    }

    pub fn decide_receive(&self, session_id: &str, decision: ReceiveDecision) -> Result<()> {
        self.cmd_tx
            .send(Command::DecideReceive {
                session_id: session_id.to_string(),
                decision,
            })
            .map_err(|_| anyhow::anyhow!("runtime is stopped"))
    }

    pub fn cancel_send(&self) -> Result<()> {
        self.cmd_tx
            .send(Command::CancelSend)
            .map_err(|_| anyhow::anyhow!("runtime is stopped"))
    }

    /// Adds a device fingerprint to the auto-accept (paired) list.
    pub fn pair_device(&self, fingerprint: String) -> Result<()> {
        self.cmd_tx
            .send(Command::PairDevice(fingerprint))
            .map_err(|_| anyhow::anyhow!("runtime is stopped"))
    }

    pub fn set_alias(&self, alias: String) -> Result<()> {
        self.cmd_tx
            .send(Command::SetAlias(alias))
            .map_err(|_| anyhow::anyhow!("runtime is stopped"))
    }

    /// Stops background tasks and releases the listening port.
    pub fn stop(self) {
        let _ = self.cmd_tx.send(Command::Shutdown);
        self.tokio_rt.shutdown_timeout(Duration::from_secs(2));
    }
}
