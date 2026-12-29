//! The shared async engine: TLS server, multicast discovery, and transfer sessions.
//! Adapted from the CLI's verified network/send/receive logic without any TUI coupling.

use crate::storage::Storage;
use crate::{Command, EventQueue, ReceiveDecision, push_event};
use anyhow::Result;
use bytes::Bytes;
use futures_util::StreamExt;
use localsend::discovery::{
    DEFAULT_DISCOVERY_TIMEOUT, DeviceIdentity, DiscoveryConfig, DiscoveryEvent, DiscoveryHandle,
    HttpChannel, StatefulDevice,
};
use localsend::http::client::v2::LsHttpClientV2;
use localsend::http::client::ClientError;
use localsend::http::dto_v2::PrepareUploadRequestDtoV2;
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{
    PrepareUploadDecisionV2, ServerEventV2, SessionEndReasonV2,
};
use localsend::http::server::web::WebConfig;
use localsend::http::server::{ServerConfigV2, ServerHandle, start_with_port};
use localsend::model::discovery::ProtocolType;
use localsend::model::transfer::{FileContent, FileDto};
use localsend::multicast::{DEFAULT_MULTICAST_GROUP, DEFAULT_MULTICAST_GROUP_V6, DEFAULT_PORT};
use localsend::reqwest;
use localsend::util::filename;
use localsend::util::interface::{InterfaceFilter, local_interface_addresses};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

enum InternalEvent {
    FileResult {
        session_id: String,
        file_id: String,
        result: Result<(), String>,
    },
    SendFinished {
        success: bool,
        message: String,
    },
}

struct ReceiveSession {
    id: String,
    alias: String,
    files: HashMap<String, FileDto>,
    total: u64,
    in_progress: HashMap<String, Arc<AtomicU64>>,
    finished: u64,
    ended: Option<SessionEndReasonV2>,
    started: Instant,
    last_progress: u64,
}

impl ReceiveSession {
    fn done_bytes(&self) -> u64 {
        self.finished
            + self
                .in_progress
                .values()
                .map(|p| p.load(Ordering::Relaxed))
                .sum::<u64>()
    }
}

struct SendSession {
    alias: String,
    total: u64,
    progress: Arc<AtomicU64>,
    by_peer: Arc<AtomicBool>,
    cancel: CancellationToken,
    started: Instant,
    last_progress: u64,
}

struct PendingOffer {
    alias: String,
    fingerprint: String,
    files: HashMap<String, FileDto>,
    decision_tx: oneshot::Sender<PrepareUploadDecisionV2>,
}

struct State {
    storage: Arc<Storage>,
    server: Arc<ServerHandle>,
    discovery: Arc<DiscoveryHandle>,
    events: EventQueue,
    status: Arc<Mutex<Value>>,
    internal_tx: mpsc::Sender<InternalEvent>,
    pending: HashMap<String, PendingOffer>,
    receive: Option<ReceiveSession>,
    send: Option<SendSession>,
    devices: Vec<Value>,
    last_progress_emit: Instant,
}

pub(crate) async fn run(
    storage: Arc<Storage>,
    mut cmd_rx: mpsc::Receiver<Command>,
    events: EventQueue,
    status: Arc<Mutex<Value>>,
) -> Result<()> {
    let (server_tx, mut server_rx) = mpsc::channel::<ServerEventV2>(32);
    let (server_stop_tx, server_stop_rx) = oneshot::channel::<()>();
    let server = Arc::new(
        start_with_port(
            storage.identity.port,
            Some(storage.identity.tls_config()),
            storage.identity.client_info(),
            None,
            Some(ServerConfigV2 {
                pin: None,
                verify_checksums: true,
                event_tx: server_tx.clone(),
            }),
            WebConfig::default(),
            server_stop_rx,
        )
        .await?,
    );

    let (discovery_tx, mut discovery_rx) = mpsc::channel::<DiscoveryEvent>(32);
    let (discovery_stop_tx, discovery_stop_rx) = oneshot::channel::<()>();
    let discovery = Arc::new(
        localsend::discovery::start(
            DiscoveryConfig {
                group: DEFAULT_MULTICAST_GROUP,
                group_v6: Some(DEFAULT_MULTICAST_GROUP_V6),
                port: DEFAULT_PORT,
                interface_filter: InterfaceFilter::default(),
                device: storage.identity.multicast_device(),
                identity: DeviceIdentity {
                    cert_pem: storage.identity.cert_pem.clone(),
                    private_key_pem: storage.identity.key_pem.clone(),
                },
                timeout: DEFAULT_DISCOVERY_TIMEOUT,
                event_tx: Some(discovery_tx),
            },
            discovery_stop_rx,
        )
        .await,
    );

    let (internal_tx, mut internal_rx) = mpsc::channel::<InternalEvent>(64);

    // Initial discovery: announce, probe known peers, then scan local subnets.
    {
        let discovery = discovery.clone();
        let events = events.clone();
        let port = storage.identity.port;
        tokio::spawn(async move {
            let ips = local_interface_addresses(&InterfaceFilter::default()).unwrap_or_default();
            if let Err(err) = discovery
                .discover_staged(Vec::<HttpChannel>::new(), ips, port, ProtocolType::Https, Duration::from_secs(1))
                .await
            {
                push_event(
                    &events,
                    json!({"type": "log", "level": "warn", "message": format!("Discovery: {err}")}),
                );
            }
        });
    }

    let mut state = State {
        storage: storage.clone(),
        server,
        discovery,
        events: events.clone(),
        status,
        internal_tx,
        pending: HashMap::new(),
        receive: None,
        send: None,
        devices: Vec::new(),
        last_progress_emit: Instant::now(),
    };

    push_event(
        &events,
        json!({
            "type": "ready",
            "alias": storage.identity.alias,
            "fingerprint": storage.identity.fingerprint,
            "port": state.server.port(),
            "destination": storage.destination.to_string_lossy(),
        }),
    );
    state.refresh_devices();
    state.publish_status();

    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut announce_tick = tokio::time::interval(Duration::from_secs(15));
    announce_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            Some(cmd) = cmd_rx.recv() => {
                if matches!(cmd, Command::Shutdown) {
                    break;
                }
                state.handle_command(cmd).await;
            }
            Some(event) = server_rx.recv() => state.handle_server_event(event),
            Some(event) = discovery_rx.recv() => state.handle_discovery_event(event),
            Some(event) = internal_rx.recv() => state.handle_internal(event),
            _ = tick.tick() => {
                state.refresh_devices();
                state.emit_progress();
                state.publish_status();
            }
            _ = announce_tick.tick() => {
                state.discovery.announce().await;
            }
        }
    }

    let _ = discovery_stop_tx.send(());
    let _ = server_stop_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(1), state.server.wait_stopped()).await;
    let _ = tokio::time::timeout(Duration::from_secs(1), state.discovery.wait_stopped()).await;
    Ok(())
}

impl State {
    fn log(&self, level: &str, message: impl AsRef<str>) {
        push_event(
            &self.events,
            json!({"type": "log", "level": level, "message": message.as_ref()}),
        );
    }

    fn publish_status(&self) {
        if let Ok(mut guard) = self.status.lock() {
            guard["devices"] = json!(self.devices);
            let transfers = json!([]);
            if let Some(receive) = &self.receive {
                guard["transfers"] = json!([{
                    "direction": "receive",
                    "session_id": receive.id,
                    "alias": receive.alias,
                    "bytes": receive.done_bytes(),
                    "total": receive.total,
                }]);
            } else if let Some(send) = &self.send {
                guard["transfers"] = json!([{
                    "direction": "send",
                    "alias": send.alias,
                    "bytes": send.progress.load(Ordering::Relaxed),
                    "total": send.total,
                }]);
            } else {
                guard["transfers"] = transfers;
            }
        }
    }

    fn refresh_devices(&mut self) {
        let devices: Vec<Value> = self
            .discovery
            .devices()
            .iter()
            .filter_map(|d| device_json(d, &self.storage.paired))
            .collect();
        if devices != self.devices {
            self.devices = devices.clone();
            push_event(&self.events, json!({"type": "devices", "devices": devices}));
        }
    }

    fn emit_progress(&mut self) {
        if self.last_progress_emit.elapsed() < Duration::from_millis(60) {
            return;
        }
        if let Some(receive) = &mut self.receive {
            let bytes = receive.done_bytes();
            if bytes != receive.last_progress {
                receive.last_progress = bytes;
                push_event(
                    &self.events,
                    json!({
                        "type": "progress",
                        "direction": "receive",
                        "session_id": receive.id,
                        "alias": receive.alias,
                        "bytes": bytes,
                        "total": receive.total,
                    }),
                );
                self.last_progress_emit = Instant::now();
            }
        }
        if let Some(send) = &mut self.send {
            let bytes = send.progress.load(Ordering::Relaxed);
            if bytes != send.last_progress {
                send.last_progress = bytes;
                push_event(
                    &self.events,
                    json!({
                        "type": "progress",
                        "direction": "send",
                        "alias": send.alias,
                        "bytes": bytes,
                        "total": send.total,
                    }),
                );
                self.last_progress_emit = Instant::now();
            }
        }
    }

    fn handle_discovery_event(&mut self, event: DiscoveryEvent) {
        match event {
            DiscoveryEvent::Discovered { device } | DiscoveryEvent::Updated { device } => {
                let _ = device;
                self.refresh_devices();
            }
            DiscoveryEvent::MulticastFailed => {
                self.log("warn", "Multicast failed; HTTP discovery remains active");
            }
        }
    }

    async fn handle_command(&mut self, cmd: Command) {
        match cmd {
            Command::SendFiles { fingerprint, paths } => self.start_send_files(&fingerprint, paths).await,
            Command::SendText { fingerprint, text } => self.start_send_text(&fingerprint, text).await,
            Command::DecideReceive { session_id, decision } => self.decide_receive(&session_id, decision),
            Command::CancelSend => {
                if let Some(send) = &self.send {
                    send.cancel.cancel();
                }
            }
            Command::PairDevice(fingerprint) => {
                self.storage.paired.insert(fingerprint);
                self.refresh_devices();
                push_event(&self.events, json!({"type": "paired"}));
            }
            Command::SetAlias(alias) => {
                let alias = alias.trim().to_string();
                if alias.is_empty() {
                    return;
                }
                // Alias lives in the identity Arc shared by the running server;
                // persist the desired name for the next start as a lightweight file.
                let path = self.storage.dir.join("alias.txt");
                let _ = std::fs::write(&path, &alias);
                push_event(
                    &self.events,
                    json!({"type": "alias_saved", "alias": alias, "restart_required": true}),
                );
            }
            Command::Shutdown => {}
        }
    }

    fn start_receive_session(
        &mut self,
        id: String,
        alias: String,
        _fingerprint: String,
        files: HashMap<String, FileDto>,
    ) {
        let total = files.values().map(|f| f.size).sum();
        push_event(
            &self.events,
            json!({
                "type": "transfer_start",
                "direction": "receive",
                "session_id": id,
                "alias": alias,
                "total": total,
                "files": files.values().map(|f| json!({
                    "id": f.id,
                    "name": f.file_name,
                    "size": f.size,
                })).collect::<Vec<_>>(),
            }),
        );
        self.receive = Some(ReceiveSession {
            id,
            alias,
            files,
            total,
            in_progress: HashMap::new(),
            finished: 0,
            ended: None,
            started: Instant::now(),
            last_progress: 0,
        });
    }

    fn handle_server_event(&mut self, event: ServerEventV2) {
        match event {
            ServerEventV2::Register { ip, info } => {
                let _ = (ip, info);
                self.refresh_devices();
            }
            ServerEventV2::PrepareUpload {
                session_id,
                ip,
                info,
                cert_fingerprint,
                files,
                decision_tx,
            } => {
                self.refresh_devices();
                let alias = single_line(&info.alias);
                let fingerprint = cert_fingerprint.unwrap_or_else(|| info.fingerprint.clone());

                // A single text file with an embedded preview needs no download.
                if files.len() == 1 && files.values().all(|f| f.preview.is_some()) {
                    let text = files.values().next().and_then(|f| f.preview.clone()).unwrap_or_default();
                    let _ = decision_tx.send(PrepareUploadDecisionV2::Accept(HashSet::new()));
                    push_event(
                        &self.events,
                        json!({"type": "message", "alias": alias, "text": text}),
                    );
                    return;
                }

                let auto_accept = self.storage.paired.contains(&fingerprint);
                if auto_accept {
                    let ids: HashSet<String> = files.keys().cloned().collect();
                    if decision_tx.send(PrepareUploadDecisionV2::Accept(ids)).is_ok() {
                        self.start_receive_session(session_id, alias, fingerprint, files);
                    }
                } else {
                    let total: u64 = files.values().map(|f| f.size).sum();
                    self.pending.insert(
                        session_id.clone(),
                        PendingOffer {
                            alias: alias.clone(),
                            fingerprint: fingerprint.clone(),
                            files: files.clone(),
                            decision_tx,
                        },
                    );
                    push_event(
                        &self.events,
                        json!({
                            "type": "receive_request",
                            "session_id": session_id,
                            "alias": alias,
                            "sender_ip": ip.to_string(),
                            "fingerprint": fingerprint,
                            "total": total,
                            "files": files.values().map(|f| json!({
                                "id": f.id,
                                "name": f.file_name,
                                "size": f.size,
                            })).collect::<Vec<_>>(),
                        }),
                    );
                }
            }
            ServerEventV2::FileUpload {
                session_id,
                file_id,
                file,
                target_tx,
            } => self.handle_file_upload(session_id, file_id, file, target_tx),
            ServerEventV2::SessionEnd { session_id, reason } => {
                if let Some(session) = self.receive.as_mut()
                    && session.id == session_id
                {
                    session.ended = Some(reason);
                    self.finish_receive_if_done();
                }
            }
            ServerEventV2::PrepareUploadAborted { session_id } => {
                self.pending.remove(&session_id);
                push_event(
                    &self.events,
                    json!({"type": "request_aborted", "session_id": session_id}),
                );
            }
            ServerEventV2::CancelReceived { ip, session_id } => {
                self.log(
                    "info",
                    format!("Remote cancel from {ip} for session {session_id}"),
                );
            }
            ServerEventV2::ListenerFailed { error } => {
                self.log("error", format!("Server listener failed: {error}"));
            }
        }
    }

    fn handle_file_upload(
        &mut self,
        session_id: String,
        file_id: String,
        file: FileDto,
        target_tx: oneshot::Sender<FileUploadTarget>,
    ) {
        let Some(session) = self.receive.as_mut().filter(|s| s.id == session_id) else {
            return;
        };

        let path = unique_path(&self.storage.destination, &file.file_name);
        let progress = Arc::new(AtomicU64::new(0));
        session
            .in_progress
            .insert(file_id.clone(), progress.clone());

        let (progress_tx, mut progress_rx) = mpsc::channel::<u64>(16);
        tokio::spawn(async move {
            while let Some(written) = progress_rx.recv().await {
                progress.store(written, Ordering::Relaxed);
            }
        });

        let (result_tx, result_rx) = oneshot::channel::<Result<(), String>>();
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let result = match result_rx.await {
                Ok(result) => result,
                Err(_) => Err("Upload aborted".to_string()),
            };
            let _ = internal_tx
                .send(InternalEvent::FileResult {
                    session_id,
                    file_id,
                    result,
                })
                .await;
        });

        let _ = target_tx.send(FileUploadTarget::Path {
            path,
            result_tx,
            progress_tx: Some(progress_tx),
        });
    }

    fn handle_internal(&mut self, event: InternalEvent) {
        match event {
            InternalEvent::FileResult {
                session_id,
                file_id,
                result,
            } => {
                let Some(session) = self.receive.as_mut().filter(|s| s.id == session_id) else {
                    return;
                };
                session.in_progress.remove(&file_id);
                match result {
                    Ok(()) => {
                        session.finished += session
                            .files
                            .get(&file_id)
                            .map(|f| f.size)
                            .unwrap_or(0);
                    }
                    Err(err) => {
                        let alias = session.alias.clone();
                        self.log(
                            "error",
                            format!("{alias}: Failed to receive {file_id}: {err}"),
                        );
                    }
                }
                self.finish_receive_if_done();
            }
            InternalEvent::SendFinished { success, message } => {
                if let Some(send) = self.send.take() {
                    push_event(
                        &self.events,
                        json!({
                            "type": "transfer_done",
                            "direction": "send",
                            "alias": send.alias,
                            "success": success,
                            "message": message,
                        }),
                    );
                }
                if !success {
                    self.log("warn", message);
                }
            }
        }
    }

    fn decide_receive(&mut self, session_id: &str, decision: ReceiveDecision) {
        let Some(offer) = self.pending.remove(session_id) else {
            return;
        };
        match decision {
            ReceiveDecision::Decline => {
                let _ = offer.decision_tx.send(PrepareUploadDecisionV2::Decline);
                push_event(
                    &self.events,
                    json!({"type": "receive_declined", "session_id": session_id}),
                );
            }
            ReceiveDecision::Accept | ReceiveDecision::AcceptAndPair => {
                let ids: HashSet<String> = offer.files.keys().cloned().collect();
                if offer
                    .decision_tx
                    .send(PrepareUploadDecisionV2::Accept(ids))
                    .is_ok()
                {
                    self.start_receive_session(
                        session_id.to_string(),
                        offer.alias,
                        offer.fingerprint.clone(),
                        offer.files,
                    );
                    if decision == ReceiveDecision::AcceptAndPair {
                        self.storage.paired.insert(offer.fingerprint);
                        self.refresh_devices();
                    }
                }
            }
        }
    }

    fn finish_receive_if_done(&mut self) {
        let done = self
            .receive
            .as_ref()
            .is_some_and(|s| s.ended.is_some() && s.in_progress.is_empty());
        if !done {
            return;
        }
        let session = self.receive.take().unwrap();
        let success = matches!(session.ended, Some(SessionEndReasonV2::Finished));
        push_event(
            &self.events,
            json!({
                "type": "transfer_done",
                "direction": "receive",
                "session_id": session.id,
                "alias": session.alias,
                "success": success,
                "bytes": session.finished,
                "total": session.total,
                "duration_ms": session.started.elapsed().as_millis(),
            }),
        );
    }

    async fn start_send_files(&mut self, fingerprint: &str, paths: Vec<String>) {
        let Some(device) = self.discovery.device_by_fingerprint(fingerprint) else {
            self.log("error", format!("Device not found: {fingerprint}"));
            return;
        };
        let mut by_id = HashMap::new();
        let mut sources = HashMap::new();
        for raw in paths {
            let path = PathBuf::from(&raw);
            for entry in collect_path(&path) {
                match entry {
                    Ok((file_path, name)) => {
                        let id = Uuid::new_v4().to_string();
                        let size = std::fs::metadata(&file_path)
                            .map(|m| m.len())
                            .unwrap_or(0);
                        let file_type = mime_guess::from_path(&file_path)
                            .first_or_octet_stream()
                            .to_string();
                        by_id.insert(
                            id.clone(),
                            FileDto {
                                id: id.clone(),
                                file_name: name,
                                size,
                                file_type,
                                sha256: None,
                                preview: None,
                                metadata: None,
                            },
                        );
                        sources.insert(id, FileSource::Path(file_path));
                    }
                    Err((failed, reason)) => {
                        self.log("error", format!("{}: {reason}", failed.display()));
                    }
                }
            }
        }
        if by_id.is_empty() {
            self.log("error", "No valid files to send");
            return;
        }
        self.launch_send(device, by_id, sources).await;
    }

    async fn start_send_text(&mut self, fingerprint: &str, text: String) {
        let Some(device) = self.discovery.device_by_fingerprint(fingerprint) else {
            self.log("error", format!("Device not found: {fingerprint}"));
            return;
        };
        if text.is_empty() {
            self.log("error", "Cannot send empty text");
            return;
        }
        let id = Uuid::new_v4().to_string();
        let bytes = Bytes::from(text);
        let preview = (bytes.len() <= 64_000)
            .then(|| String::from_utf8_lossy(&bytes).into_owned());
        let mut by_id = HashMap::new();
        by_id.insert(
            id.clone(),
            FileDto {
                id: id.clone(),
                file_name: format!("{id}.txt"),
                size: bytes.len() as u64,
                file_type: "text/plain".to_string(),
                sha256: None,
                preview,
                metadata: None,
            },
        );
        let mut sources = HashMap::new();
        sources.insert(id, FileSource::Bytes(bytes));
        self.launch_send(device, by_id, sources).await;
    }

    async fn launch_send(
        &mut self,
        device: StatefulDevice,
        files: HashMap<String, FileDto>,
        sources: HashMap<String, FileSource>,
    ) {
        let alias = single_line(&device.device.alias);
        let total: u64 = files.values().map(|f| f.size).sum();
        let progress = Arc::new(AtomicU64::new(0));
        let by_peer = Arc::new(AtomicBool::new(false));
        let cancel = CancellationToken::new();
        push_event(
            &self.events,
            json!({
                "type": "transfer_start",
                "direction": "send",
                "alias": alias,
                "total": total,
                "files": files.len(),
            }),
        );
        self.send = Some(SendSession {
            alias: alias.clone(),
            total,
            progress: progress.clone(),
            by_peer: by_peer.clone(),
            cancel: cancel.clone(),
            started: Instant::now(),
            last_progress: 0,
        });

        let identity = self.storage.identity.clone();
        let internal_tx = self.internal_tx.clone();
        tokio::spawn(async move {
            let (success, message) = run_send(identity, device, files, sources, progress, by_peer, cancel).await;
            let _ = internal_tx
                .send(InternalEvent::SendFinished { success, message })
                .await;
        });
    }
}

fn device_json(device: &StatefulDevice, paired: &crate::storage::Paired) -> Option<Value> {
    let http = device.device.channel.http()?;
    Some(json!({
        "fingerprint": device.device.fingerprint,
        "alias": device.device.alias,
        "host": http.host,
        "port": http.port,
        "protocol": format!("{:?}", http.protocol),
        "device_type": format!("{:?}", device.device.device_type),
        "paired": paired.contains(&device.device.fingerprint),
    }))
}

fn single_line(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\t' | '\n' | '\r' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let name = filename::sanitize_path(file_name, filename::Rules::current());
    let candidate = dir.join(&name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (name.as_str(), String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){extension}")))
        .find(|c| !c.exists())
        .unwrap()
}

type CollectedPath = Result<(PathBuf, String), (PathBuf, String)>;

fn collect_path(path: &Path) -> Vec<CollectedPath> {
    let metadata = match path.metadata() {
        Ok(m) => m,
        Err(err) => return vec![Err((path.to_path_buf(), err.to_string()))],
    };
    if metadata.is_file() {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unnamed".to_string());
        return vec![Ok((path.to_path_buf(), name))];
    }
    if !metadata.is_dir() {
        return vec![Err((path.to_path_buf(), "not a regular file or directory".into()))];
    }
    let root_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "folder".to_string());
    let mut out = Vec::new();
    for entry in walkdir::WalkDir::new(path).into_iter().filter_map(Result::ok) {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = match entry.path().strip_prefix(path) {
            Ok(rel) => rel,
            Err(_) => continue,
        };
        let name = format!(
            "{}/{}",
            root_name,
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        );
        out.push(Ok((entry.path().to_path_buf(), name)));
    }
    out
}

enum FileSource {
    Path(PathBuf),
    Bytes(Bytes),
}

/// Mirrors `cli/src/send_task.rs`: prepare-upload, then one upload per accepted file.
async fn run_send(
    identity: Arc<crate::storage::Identity>,
    device: StatefulDevice,
    files: HashMap<String, FileDto>,
    mut sources: HashMap<String, FileSource>,
    progress: Arc<AtomicU64>,
    by_peer: Arc<AtomicBool>,
    cancel: CancellationToken,
) -> (bool, String) {
    let result = send_inner(identity, device, files, &mut sources, progress, by_peer, cancel).await;
    match result {
        Ok(text) => (true, text),
        Err(err) => {
            let _ = err;
            (false, err)
        }
    }
}

async fn send_inner(
    identity: Arc<crate::storage::Identity>,
    device: StatefulDevice,
    files: HashMap<String, FileDto>,
    sources: &mut HashMap<String, FileSource>,
    progress: Arc<AtomicU64>,
    by_peer: Arc<AtomicBool>,
    cancel: CancellationToken,
) -> Result<String, String> {
    let alias = single_line(&device.device.alias);
    let Some(http) = device.get_best_channel().and_then(|c| c.http()) else {
        return Err(format!("{alias}: No dialable address"));
    };
    let protocol = http.protocol;
    let expected_fingerprint = match protocol {
        ProtocolType::Https => Some(device.device.fingerprint.clone()),
        ProtocolType::Http => None,
    };
    let client = LsHttpClientV2::try_new(
        &identity.key_pem,
        &identity.cert_pem,
        expected_fingerprint,
        None,
    )
    .map_err(|err| format!("{alias}: Failed to create HTTP client: {err}"))?;

    let offered = files.len();
    let is_message = offered == 1 && files.values().all(|f| f.preview.is_some());
    let payload = PrepareUploadRequestDtoV2 {
        info: identity.register_dto(),
        files: files.clone(),
    };
    let prepared = client
        .prepare_upload(protocol, &http.host, http.port, None, payload, None, cancel.clone())
        .await
        .map_err(|err| match err {
            ClientError::Cancelled => format!("{alias}: Cancelled"),
            ClientError::StatusCode(err) => match err.status {
                401 => format!("{alias}: PIN required"),
                403 => format!("{alias}: Declined"),
                409 => format!("{alias}: Blocked by another session"),
                429 => format!("{alias}: Too many requests"),
                status => format!("{alias}: Request failed with status {status}"),
            },
            other => format!("{alias}: {other}"),
        })?;

    let Some(response) = prepared.response else {
        return if is_message {
            Ok(format!("{alias}: Message sent"))
        } else {
            Err(format!("{alias}: All files were declined"))
        };
    };
    if prepared.status_code != 200
        || response.session_id.is_empty()
        || response.files.is_empty()
    {
        return Err(format!("{alias}: Invalid prepare-upload response"));
    }

    let mut file_ids: Vec<&String> = response.files.keys().collect();
    file_ids.sort_by_key(|id| &files[*id].file_name);

    let started = Instant::now();
    let mut sent_files = 0usize;
    let mut sent_bytes = 0u64;
    for file_id in file_ids {
        let token = &response.files[file_id];
        let file = &files[file_id];
        let content = match sources.remove(file_id.as_str()) {
            Some(FileSource::Path(path)) => FileContent::Path(path),
            Some(FileSource::Bytes(bytes)) => {
                let (tx, rx) = mpsc::channel(1);
                let _ = tx.try_send(bytes);
                FileContent::Stream(rx)
            }
            None => return Err(format!("{alias}: Missing content for {}", file.file_name)),
        };
        let body = {
            let progress = progress.clone();
            let base = sent_bytes;
            upload_body(content, move |written| {
                progress.store(base + written, Ordering::Relaxed);
            })
        };
        match client
            .upload(
                protocol,
                &http.host,
                http.port,
                None,
                &response.session_id,
                file_id,
                token,
                body,
                cancel.clone(),
            )
            .await
        {
            Ok(()) => {
                sent_files += 1;
                sent_bytes += file.size;
                progress.store(sent_bytes, Ordering::Relaxed);
            }
            Err(ClientError::Cancelled) => {
                if !by_peer.load(Ordering::Relaxed) {
                    let _ = client
                        .cancel(protocol, &http.host, http.port, &response.session_id)
                        .await;
                }
                return Err(format!("{alias}: Cancelled ({sent_files} file(s) sent)"));
            }
            Err(err) => {
                let _ = client
                    .cancel(protocol, &http.host, http.port, &response.session_id)
                    .await;
                return Err(format!("{alias}: Failed to upload {}: {err}", file.file_name));
            }
        }
    }
    Ok(format!(
        "{alias}: Sent {sent_files} file(s) in {}ms",
        started.elapsed().as_millis()
    ))
}

fn upload_body(content: FileContent, on_progress: impl Fn(u64) + Send + 'static) -> reqwest::Body {
    let mut sent = 0u64;
    let stream = content.into_stream().map(move |chunk| {
        let chunk = chunk?;
        sent += chunk.len() as u64;
        on_progress(sent);
        Ok::<Bytes, anyhow::Error>(chunk)
    });
    reqwest::Body::wrap_stream(stream)
}
