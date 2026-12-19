use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::job::JobId;
use crate::parser::{
    DOWNLOAD_PROGRESS_TEMPLATE, POSTPROCESS_PROGRESS_TEMPLATE, ParsedOutput, parse_yt_dlp_line,
};

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub yt_dlp_bin: String,
    pub extra_args: Vec<String>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        Self {
            yt_dlp_bin: "yt-dlp".to_string(),
            extra_args: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishStatus {
    Success,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    Progress {
        id: JobId,
        percent: Option<f64>,
        size: Option<String>,
        speed: Option<String>,
        eta: Option<String>,
        title: Option<String>,
        phase: Option<String>,
    },
    Destination {
        id: JobId,
        path: String,
        already_downloaded: bool,
    },
    Log {
        id: JobId,
        is_stderr: bool,
        line: String,
    },
    Finished {
        id: JobId,
        status: FinishStatus,
    },
}

struct ActiveJobHandle {
    cancel_tx: Option<oneshot::Sender<()>>,
    join: JoinHandle<()>,
}

pub struct WorkerPool {
    config: RunnerConfig,
    event_tx: mpsc::UnboundedSender<WorkerEvent>,
    active: HashMap<JobId, ActiveJobHandle>,
}

impl WorkerPool {
    pub fn new(config: RunnerConfig, event_tx: mpsc::UnboundedSender<WorkerEvent>) -> Self {
        Self {
            config,
            event_tx,
            active: HashMap::new(),
        }
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    pub fn is_active(&self, id: JobId) -> bool {
        self.active.contains_key(&id)
    }

    pub fn mark_finished(&mut self, id: JobId) {
        self.active.remove(&id);
    }

    pub fn spawn(&mut self, id: JobId, url: String, output_dir: PathBuf) {
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let config = self.config.clone();
        let tx = self.event_tx.clone();

        let join = tokio::spawn(async move {
            run_yt_dlp_job(id, url, output_dir, config, tx, cancel_rx).await;
        });

        self.active.insert(
            id,
            ActiveJobHandle {
                cancel_tx: Some(cancel_tx),
                join,
            },
        );
    }

    pub fn cancel(&mut self, id: JobId) -> bool {
        if let Some(handle) = self.active.get_mut(&id) {
            if let Some(tx) = handle.cancel_tx.take() {
                let _ = tx.send(());
                return true;
            }
        }
        false
    }

    pub async fn shutdown_all(&mut self) {
        let mut handles = Vec::with_capacity(self.active.len());
        for (_, mut entry) in self.active.drain() {
            if let Some(tx) = entry.cancel_tx.take() {
                let _ = tx.send(());
            }
            handles.push(entry.join);
        }

        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            for handle in handles {
                let _ = handle.await;
            }
        })
        .await;
    }
}

async fn run_yt_dlp_job(
    id: JobId,
    url: String,
    output_dir: PathBuf,
    config: RunnerConfig,
    tx: mpsc::UnboundedSender<WorkerEvent>,
    mut cancel_rx: oneshot::Receiver<()>,
) {
    let mut cmd = Command::new(&config.yt_dlp_bin);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .arg("--newline")
        .arg("--progress")
        .arg("--progress-delta")
        .arg("0.25")
        .arg("--no-colors")
        .arg("--progress-template")
        .arg(DOWNLOAD_PROGRESS_TEMPLATE)
        .arg("--progress-template")
        .arg(POSTPROCESS_PROGRESS_TEMPLATE);

    let dir_str = output_dir.to_string_lossy();
    if !dir_str.is_empty() && dir_str != "." {
        cmd.arg("-P").arg(&output_dir);
    }

    for arg in &config.extra_args {
        cmd.arg(arg);
    }

    cmd.arg("--").arg(&url);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let msg = format!("Failed to spawn '{}': {err}", config.yt_dlp_bin);
            let _ = tx.send(WorkerEvent::Log {
                id,
                is_stderr: true,
                line: msg.clone(),
            });
            let _ = tx.send(WorkerEvent::Finished {
                id,
                status: FinishStatus::Failed(msg),
            });
            return;
        }
    };

    let last_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    let stdout_task = child.stdout.take().map(|stdout| {
        let tx_out = tx.clone();
        let err_ref = Arc::clone(&last_error);
        tokio::spawn(async move {
            read_stream_lines(id, stdout, false, tx_out, err_ref).await;
        })
    });

    let stderr_task = child.stderr.take().map(|stderr| {
        let tx_err = tx.clone();
        let err_ref = Arc::clone(&last_error);
        tokio::spawn(async move {
            read_stream_lines(id, stderr, true, tx_err, err_ref).await;
        })
    });

    let status = tokio::select! {
        _ = &mut cancel_rx => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(t) = stdout_task {
                t.abort();
            }
            if let Some(t) = stderr_task {
                t.abort();
            }
            FinishStatus::Cancelled
        }
        wait_res = child.wait() => {
            if let Some(t) = stdout_task {
                let _ = t.await;
            }
            if let Some(t) = stderr_task {
                let _ = t.await;
            }
            match wait_res {
                Ok(exit) if exit.success() => FinishStatus::Success,
                Ok(exit) => {
                    let captured = last_error.lock().ok().and_then(|g| g.clone());
                    let msg = match captured {
                        Some(err_line) => err_line,
                        None => match exit.code() {
                            Some(code) => format!("Exited with code {code}"),
                            None => "Terminated by signal".to_string(),
                        },
                    };
                    FinishStatus::Failed(msg)
                }
                Err(err) => FinishStatus::Failed(format!("Wait error: {err}")),
            }
        }
    };

    let _ = tx.send(WorkerEvent::Finished { id, status });
}

async fn read_stream_lines<R: AsyncRead + Unpin>(
    id: JobId,
    reader: R,
    is_stderr: bool,
    tx: mpsc::UnboundedSender<WorkerEvent>,
    last_error: Arc<Mutex<Option<String>>>,
) {
    let mut buf_reader = BufReader::new(reader);
    let mut raw_buf = Vec::with_capacity(256);

    loop {
        raw_buf.clear();
        match buf_reader.read_until(b'\n', &mut raw_buf).await {
            Ok(0) => break,
            Ok(_) => {
                let decoded = String::from_utf8_lossy(&raw_buf);
                // Split on '\r' as well in case output uses carriage-return updates
                for segment in decoded.split('\r') {
                    let trimmed_nl = segment.trim_end_matches('\n');
                    if trimmed_nl.is_empty() {
                        continue;
                    }
                    handle_output_line(id, trimmed_nl, is_stderr, &tx, &last_error);
                }
            }
            Err(_) => break,
        }
    }
}

fn handle_output_line(
    id: JobId,
    line: &str,
    is_stderr: bool,
    tx: &mpsc::UnboundedSender<WorkerEvent>,
    last_error: &Arc<Mutex<Option<String>>>,
) {
    if is_stderr {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            if let Ok(mut guard) = last_error.lock() {
                if trimmed.starts_with("ERROR:") || guard.is_none() {
                    *guard = Some(trimmed.to_string());
                }
            }
        }
    }

    match parse_yt_dlp_line(line) {
        ParsedOutput::Progress {
            percent,
            size,
            speed,
            eta,
            title,
            phase,
        } => {
            let _ = tx.send(WorkerEvent::Progress {
                id,
                percent,
                size,
                speed,
                eta,
                title,
                phase,
            });
        }
        ParsedOutput::Destination {
            path,
            already_downloaded,
        } => {
            let _ = tx.send(WorkerEvent::Destination {
                id,
                path,
                already_downloaded,
            });
            let _ = tx.send(WorkerEvent::Log {
                id,
                is_stderr,
                line: line.to_string(),
            });
        }
        ParsedOutput::LogLine(text) => {
            let _ = tx.send(WorkerEvent::Log {
                id,
                is_stderr,
                line: text,
            });
        }
    }
}
