/// A tokio-native async batch log processor for use with tonic gRPC OTLP exporters.
///
/// Unlike [`opentelemetry_sdk::logs::BatchLogProcessor`] (which uses a background OS thread
/// and `futures_executor::block_on`), this processor runs a tokio task and awaits the
/// exporter natively, so tonic's HTTP/2 connection management works correctly on every batch.
///
/// [`opentelemetry_sdk::logs::SimpleLogProcessor`] also uses `block_on` but on the *calling*
/// tokio worker thread, which deadlocks the runtime when multiple concurrent requests each
/// try to export while holding the global exporter mutex.
///
/// # Requirements
/// - Must be created from within a tokio runtime context (the spawned task inherits it).
/// - `force_flush` / `shutdown_with_timeout` use `block_in_place` + `Handle::block_on` so
///   they can be called from async code on a multi-thread runtime, or `blocking_recv` when
///   called from a non-tokio thread.
#[cfg(feature = "otel_logs")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
#[cfg(feature = "otel_logs")]
use std::time::Duration;

#[cfg(feature = "otel_logs")]
use opentelemetry::InstrumentationScope;
#[cfg(feature = "otel_logs")]
use opentelemetry_sdk::{
    Resource,
    error::{OTelSdkError, OTelSdkResult},
    logs::{LogBatch, LogExporter, LogProcessor, SdkLogRecord},
};
#[cfg(feature = "otel_logs")]
use tokio::sync::{mpsc, oneshot};

#[cfg(feature = "otel_logs")]
type LogItem = Box<(SdkLogRecord, InstrumentationScope)>;

#[cfg(feature = "otel_logs")]
enum Cmd {
    ForceFlush(oneshot::Sender<OTelSdkResult>),
    Shutdown(oneshot::Sender<OTelSdkResult>),
    SetResource(Arc<Resource>),
}

/// Async batch log processor backed by a tokio task.
#[cfg(feature = "otel_logs")]
pub struct TokioBatchLogProcessor {
    log_tx: mpsc::Sender<LogItem>,
    cmd_tx: mpsc::Sender<Cmd>,
    is_shutdown: AtomicBool,
}

#[cfg(feature = "otel_logs")]
impl std::fmt::Debug for TokioBatchLogProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokioBatchLogProcessor").finish()
    }
}

#[cfg(feature = "otel_logs")]
impl TokioBatchLogProcessor {
    /// Create a new processor.
    ///
    /// `max_batch_size`: export when this many records accumulate (default 512).
    /// `scheduled_delay`: export at most this often even if batch is not full (default 1 s).
    ///
    /// Must be called from within a tokio runtime (e.g. inside `#[tokio::main]`).
    pub fn new<E>(exporter: E, max_batch_size: usize, scheduled_delay: Duration) -> Self
    where
        E: LogExporter + Send + 'static,
    {
        let (log_tx, log_rx) = mpsc::channel(4096);
        let (cmd_tx, cmd_rx) = mpsc::channel(64);

        tokio::spawn(run(
            exporter,
            log_rx,
            cmd_rx,
            max_batch_size,
            scheduled_delay,
        ));

        TokioBatchLogProcessor {
            log_tx,
            cmd_tx,
            is_shutdown: AtomicBool::new(false),
        }
    }
}

/// Export `batch` via the exporter; always clears it afterwards.
#[cfg(feature = "otel_logs")]
async fn export_batch<E: LogExporter>(exporter: &E, batch: &mut Vec<LogItem>) -> OTelSdkResult {
    if batch.is_empty() {
        return Ok(());
    }
    let refs: Vec<(&SdkLogRecord, &InstrumentationScope)> =
        batch.iter().map(|b| (&b.0, &b.1)).collect();
    let result = exporter.export(LogBatch::new(&refs)).await;
    batch.clear();
    result
}

/// Background tokio task: receives log items and commands, batches and exports.
#[cfg(feature = "otel_logs")]
async fn run<E: LogExporter>(
    mut exporter: E,
    mut log_rx: mpsc::Receiver<LogItem>,
    mut cmd_rx: mpsc::Receiver<Cmd>,
    max_batch_size: usize,
    scheduled_delay: Duration,
) {
    let mut batch: Vec<LogItem> = Vec::with_capacity(max_batch_size);
    let mut interval = tokio::time::interval(scheduled_delay);
    // The first tick fires immediately; skip it so we wait a full period first.
    interval.tick().await;

    loop {
        tokio::select! {
            biased; // check commands first so flush/shutdown are never starved

            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    Cmd::ForceFlush(reply) => {
                        let result = export_batch(&exporter, &mut batch).await;
                        let _ = reply.send(result);
                    }
                    Cmd::Shutdown(reply) => {
                        let result = export_batch(&exporter, &mut batch).await;
                        let _ = exporter.shutdown();
                        let _ = reply.send(result);
                        return; // task ends
                    }
                    Cmd::SetResource(resource) => {
                        exporter.set_resource(&resource);
                    }
                }
            }

            Some(item) = log_rx.recv() => {
                batch.push(item);
                if batch.len() >= max_batch_size {
                    let _ = export_batch(&exporter, &mut batch).await;
                }
            }

            _ = interval.tick() => {
                let _ = export_batch(&exporter, &mut batch).await;
            }

            else => break, // all senders dropped
        }
    }
}

/// Wait for a oneshot response, working from both async (block_in_place) and sync contexts.
#[cfg(feature = "otel_logs")]
fn wait_for(rx: oneshot::Receiver<OTelSdkResult>) -> OTelSdkResult {
    let fallback = Err(OTelSdkError::InternalFailure(
        "TokioBatchLogProcessor background task ended".into(),
    ));
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        // Called from inside a tokio async context: use block_in_place so the scheduler
        // can continue running other tasks while we wait for the background task.
        tokio::task::block_in_place(|| handle.block_on(rx).unwrap_or(fallback))
    } else {
        // Called from a plain OS thread (e.g., tests or non-async shutdown).
        rx.blocking_recv().unwrap_or(fallback)
    }
}

#[cfg(feature = "otel_logs")]
impl LogProcessor for TokioBatchLogProcessor {
    fn emit(&self, record: &mut SdkLogRecord, instrumentation: &InstrumentationScope) {
        if self.is_shutdown.load(Ordering::Relaxed) {
            return;
        }
        // try_send is non-blocking; drop the record silently if the channel is full.
        let _ = self
            .log_tx
            .try_send(Box::new((record.clone(), instrumentation.clone())));
    }

    fn force_flush(&self) -> OTelSdkResult {
        if self.is_shutdown.load(Ordering::Relaxed) {
            return Err(OTelSdkError::AlreadyShutdown);
        }
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.try_send(Cmd::ForceFlush(tx)).is_err() {
            return Err(OTelSdkError::InternalFailure(
                "TokioBatchLogProcessor command channel full".into(),
            ));
        }
        wait_for(rx)
    }

    fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
        self.is_shutdown.store(true, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.try_send(Cmd::Shutdown(tx)).is_err() {
            return Err(OTelSdkError::InternalFailure(
                "TokioBatchLogProcessor command channel full or already shut down".into(),
            ));
        }
        wait_for(rx)
    }

    fn set_resource(&mut self, resource: &Resource) {
        let resource = Arc::new(resource.clone());
        // Best-effort; if the task has already exited the command is dropped.
        let _ = self.cmd_tx.try_send(Cmd::SetResource(resource));
    }
}
