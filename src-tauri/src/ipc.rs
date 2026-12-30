use crate::models::{
    AsrProviderKind, CorrectionRule, DaemonPhase, DaemonStatus, FailedRecording, HistoryEntry,
    PendingUpdateInfo, PendingVocabularyWord, RetryFailedResult, SoundCue, SuppressedCorrection,
    SuppressedVocabularyWord, UserStats,
};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::Arc;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

/// Windows Named Pipe endpoint shared between daemon (`ToSay.exe`) and UI (`ToSay.exe --ui`).
pub const IPC_PIPE_NAME: &str = r"\\.\pipe\ToSayDaemonIpc";
/// Isolated QA Named Pipe endpoint used when `--qa-isolated` / `TOSAY_QA_ISOLATED=1` is active.
pub const IPC_PIPE_NAME_QA: &str = r"\\.\pipe\ToSayDaemonIpc_QA";

pub fn active_pipe_name() -> &'static str {
    if crate::storage::is_qa_isolated() {
        IPC_PIPE_NAME_QA
    } else {
        IPC_PIPE_NAME
    }
}

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("Daemon IPC is not reachable: {0}")]
    NotConnected(String),
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Daemon returned error: {0}")]
    Remote(String),
}

pub type Result<T> = std::result::Result<T, IpcError>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcRequest {
    GetDraft,
    DraftAction { action: crate::models::DraftAction },
    Ping,
    GetStatus,
    SetPolishEnabled { enabled: bool },
    SetAsrProvider { provider: AsrProviderKind },
    SetSoundsEnabled { enabled: bool },
    ReloadConfig,
    CopyLastResult,
    CopyLastRaw,
    PlaySoundPreview { cue: SoundCue },
    UndoLearning { batch_id: String },
    ListFailedRecordings,
    RetryFailedRecording {
        id: String,
        provider: Option<AsrProviderKind>,
    },
    DeleteFailedRecording { id: String },
    ClearFailedRecordings,
    CheckUpdate,
    ApplyPendingUpdate { reopen_ui: bool },
    RecalculateCosts,
    Shutdown,
    SubscribeEvents,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Draft { draft: crate::models::DictationDraft },
    Ok,
    Bool { value: bool },
    Count { value: usize },
    Pong { version: String },
    Status { status: DaemonStatus },
    Text { text: String },
    FailedRecordings { items: Vec<FailedRecording> },
    RetryResult { result: Box<RetryFailedResult> },
    UpdateInfo { update: Option<PendingUpdateInfo> },
    Subscribed,
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcEvent {
    DraftChanged { draft: crate::models::DictationDraft },
    StatusChanged { status: DaemonStatus },
    PhaseChanged {
        phase: DaemonPhase,
        message: Option<String>,
    },
    HistoryAdded { entry: HistoryEntry, pasted: bool },
    StatsUpdated { stats: UserStats },
    CorrectionsUpdated { rules: Vec<CorrectionRule> },
    SuppressedCorrectionsUpdated { items: Vec<SuppressedCorrection> },
    VocabularyUpdated { words: Vec<String> },
    PendingVocabularyUpdated { items: Vec<PendingVocabularyWord> },
    SuppressedVocabularyUpdated { items: Vec<SuppressedVocabularyWord> },
    LearningApplied {
        batch_id: String,
        summary: String,
        added_words: Vec<String>,
        #[serde(default)]
        candidate_words: Vec<String>,
        learned_rules: Vec<String>,
        #[serde(default)]
        candidate_rules: Vec<String>,
        #[serde(default)]
        disabled_rules: Vec<String>,
        rules_added: usize,
        words_added: usize,
    },
    ConfigReloaded,
    FailedRecordingsUpdated { items: Vec<FailedRecording> },
    UpdateAvailable { update: Option<PendingUpdateInfo> },
    DaemonStopping,
}

// ---------------------------------------------------------------------------
// Named Pipe Server (runs inside daemon)
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub async fn run_ipc_server<F, Fut>(
    pipe_name: &str,
    event_tx: broadcast::Sender<IpcEvent>,
    handler: F,
    cancel: CancellationToken,
) -> Result<()>
where
    F: Fn(IpcRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = IpcResponse> + Send + 'static,
{
    use tokio::net::windows::named_pipe::ServerOptions;

    let handler = Arc::new(handler);
    let mut server = ServerOptions::new()
        .first_pipe_instance(true)
        .create(pipe_name)?;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = event_tx.send(IpcEvent::DaemonStopping);
                break;
            }
            connect_res = server.connect() => {
                connect_res?;
                let connected = server;
                // Immediately prepare next pipe instance so concurrent clients never block
                server = ServerOptions::new().create(pipe_name)?;

                let handler_clone = Arc::clone(&handler);
                let event_rx = event_tx.subscribe();
                let conn_cancel = cancel.clone();

                tokio::spawn(async move {
                    if let Err(err) = handle_client(connected, handler_clone, event_rx, conn_cancel).await {
                        tracing::debug!("IPC client disconnected: {err}");
                    }
                });
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
async fn handle_client<F, Fut>(
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
    handler: Arc<F>,
    mut event_rx: broadcast::Receiver<IpcEvent>,
    cancel: CancellationToken,
) -> Result<()>
where
    F: Fn(IpcRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = IpcResponse> + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(pipe);
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    loop {
        line.clear();
        let n = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            res = reader.read_line(&mut line) => res?,
        };
        if n == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: IpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let resp = IpcResponse::Error {
                    message: format!("invalid IPC request: {e}"),
                };
                write_json_line(&mut write_half, &resp).await?;
                continue;
            }
        };

        if matches!(req, IpcRequest::SubscribeEvents) {
            write_json_line(&mut write_half, &IpcResponse::Subscribed).await?;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return Ok(()),
                    ev = event_rx.recv() => {
                        match ev {
                            Ok(event) => {
                                write_json_line(&mut write_half, &event).await?;
                                if matches!(event, IpcEvent::DaemonStopping) {
                                    return Ok(());
                                }
                            }
                            Err(broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(broadcast::error::RecvError::Closed) => return Ok(()),
                        }
                    }
                }
            }
        }

        let resp = (handler)(req).await;
        write_json_line(&mut write_half, &resp).await?;
    }
}

async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<()>
where
    W: AsyncWriteExt + Unpin,
    T: Serialize,
{
    let mut payload = serde_json::to_string(value)?;
    payload.push('\n');
    writer.write_all(payload.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Named Pipe Client (used by `--ui` Tauri commands & event bridge)
// ---------------------------------------------------------------------------

#[cfg(windows)]
async fn open_pipe_with_retry(
    pipe_name: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    use tokio::time::{sleep, Duration};

    const ERROR_PIPE_BUSY: i32 = 231;

    for attempt in 0..5 {
        match ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(client),
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < 4 => {
                sleep(Duration::from_millis(30)).await;
            }
            Err(e) => return Err(IpcError::NotConnected(e.to_string())),
        }
    }
    Err(IpcError::NotConnected("pipe busy".to_string()))
}

#[cfg(windows)]
pub async fn send_request(request: &IpcRequest) -> Result<IpcResponse> {
    send_request_to(active_pipe_name(), request).await
}

#[cfg(windows)]
pub async fn send_request_to(pipe_name: &str, request: &IpcRequest) -> Result<IpcResponse> {
    let client = open_pipe_with_retry(pipe_name).await?;
    let (read_half, mut write_half) = tokio::io::split(client);
    write_json_line(&mut write_half, request).await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Err(IpcError::NotConnected("daemon closed pipe".to_string()));
    }
    let resp: IpcResponse = serde_json::from_str(line.trim())?;
    Ok(resp)
}

/// Subscribes to live `IpcEvent` notifications from the daemon on a dedicated Named Pipe connection.
#[cfg(windows)]
pub async fn subscribe_events<F>(
    pipe_name: &str,
    cancel: CancellationToken,
    mut on_event: F,
) -> Result<()>
where
    F: FnMut(IpcEvent) + Send,
{
    let client = open_pipe_with_retry(pipe_name).await?;
    let (read_half, mut write_half) = tokio::io::split(client);
    write_json_line(&mut write_half, &IpcRequest::SubscribeEvents).await?;

    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Err(IpcError::NotConnected("pipe closed before ack".to_string()));
    }
    let ack: IpcResponse = serde_json::from_str(line.trim())?;
    if !matches!(ack, IpcResponse::Subscribed) {
        return Err(IpcError::Remote(format!("unexpected subscribe ack: {ack:?}")));
    }

    loop {
        line.clear();
        let n = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            res = reader.read_line(&mut line) => res?,
        };
        if n == 0 {
            return Ok(());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<IpcEvent>(trimmed) {
            let stopping = matches!(event, IpcEvent::DaemonStopping);
            on_event(event);
            if stopping {
                return Ok(());
            }
        }
    }
}

#[cfg(not(windows))]
pub async fn run_ipc_server<F, Fut>(
    _pipe_name: &str,
    _event_tx: broadcast::Sender<IpcEvent>,
    _handler: F,
    _cancel: CancellationToken,
) -> Result<()>
where
    F: Fn(IpcRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = IpcResponse> + Send + 'static,
{
    Ok(())
}

#[cfg(not(windows))]
pub async fn send_request(_request: &IpcRequest) -> Result<IpcResponse> {
    Err(IpcError::NotConnected("non-windows platform".to_string()))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::models::APP_VERSION;
    use tokio::time::{timeout, Duration};

    #[tokio::test]
    async fn named_pipe_rpc_and_event_stream_roundtrip() {
        let pipe = format!(r"\\.\pipe\ToSayTestIpc_{}", uuid::Uuid::new_v4());
        let (tx, _rx) = broadcast::channel::<IpcEvent>(16);
        let cancel = CancellationToken::new();

        let server_pipe = pipe.clone();
        let server_tx = tx.clone();
        let server_cancel = cancel.clone();
        let server_task = tokio::spawn(async move {
            run_ipc_server(
                &server_pipe,
                server_tx,
                |req| async move {
                    match req {
                        IpcRequest::Ping => IpcResponse::Pong {
                            version: APP_VERSION.to_string(),
                        },
                        _ => IpcResponse::Ok,
                    }
                },
                server_cancel,
            )
            .await
        });

        // Give server a moment to bind the pipe instance
        tokio::time::sleep(Duration::from_millis(40)).await;

        // Test RPC
        let resp = send_request_to(&pipe, &IpcRequest::Ping).await.unwrap();
        assert_eq!(
            resp,
            IpcResponse::Pong {
                version: APP_VERSION.to_string()
            }
        );

        // Test Event Subscription
        let (ev_done_tx, ev_done_rx) = tokio::sync::oneshot::channel();
        let mut ev_done_tx = Some(ev_done_tx);
        let sub_pipe = pipe.clone();
        let sub_cancel = cancel.clone();
        let sub_task = tokio::spawn(async move {
            let _ = subscribe_events(&sub_pipe, sub_cancel, move |ev| {
                if matches!(ev, IpcEvent::ConfigReloaded) {
                    if let Some(done) = ev_done_tx.take() {
                        let _ = done.send(());
                    }
                }
            })
            .await;
        });

        tokio::time::sleep(Duration::from_millis(40)).await;
        let _ = tx.send(IpcEvent::ConfigReloaded);

        timeout(Duration::from_secs(2), ev_done_rx)
            .await
            .expect("event timed out")
            .expect("channel dropped");

        cancel.cancel();
        let _ = timeout(Duration::from_secs(2), server_task).await;
        let _ = timeout(Duration::from_secs(2), sub_task).await;
    }
}
