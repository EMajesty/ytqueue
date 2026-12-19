use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

pub type JobId = u64;

pub const MAX_LOG_LINES: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Running,
    Done,
    Failed(String),
    Cancelled,
}

impl JobStatus {
    pub fn label(&self) -> &'static str {
        match self {
            JobStatus::Queued => "Queued",
            JobStatus::Running => "Running",
            JobStatus::Done => "Done",
            JobStatus::Failed(_) => "Failed",
            JobStatus::Cancelled => "Cancelled",
        }
    }

    pub fn icon(&self) -> &'static str {
        match self {
            JobStatus::Queued => "⋯",
            JobStatus::Running => "▶",
            JobStatus::Done => "✓",
            JobStatus::Failed(_) => "✗",
            JobStatus::Cancelled => "⊘",
        }
    }

    pub fn is_running(&self) -> bool {
        matches!(self, JobStatus::Running)
    }

    pub fn is_queued(&self) -> bool {
        matches!(self, JobStatus::Queued)
    }

    pub fn is_retryable(&self) -> bool {
        matches!(self, JobStatus::Failed(_) | JobStatus::Cancelled)
    }

    pub fn is_clearable(&self) -> bool {
        matches!(self, JobStatus::Done | JobStatus::Cancelled)
    }
}

#[derive(Debug, Clone, Default)]
pub struct JobProgress {
    pub percent: Option<f64>,
    pub size: Option<String>,
    pub speed: Option<String>,
    pub eta: Option<String>,
    pub phase: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    pub is_stderr: bool,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: JobId,
    pub url: String,
    pub title: Option<String>,
    pub destination: Option<String>,
    pub status: JobStatus,
    pub progress: JobProgress,
    pub logs: VecDeque<LogLine>,
    pub started_at: Option<Instant>,
    pub finished_at: Option<Instant>,
}

impl Job {
    pub fn new(id: JobId, url: String) -> Self {
        Self {
            id,
            url,
            title: None,
            destination: None,
            status: JobStatus::Queued,
            progress: JobProgress::default(),
            logs: VecDeque::new(),
            started_at: None,
            finished_at: None,
        }
    }

    pub fn display_name(&self) -> String {
        if let Some(title) = &self.title {
            if !title.trim().is_empty() {
                return title.clone();
            }
        }
        if let Some(dest) = &self.destination {
            if let Some(name) = Path::new(dest).file_name().and_then(|s| s.to_str()) {
                if !name.trim().is_empty() {
                    return name.to_string();
                }
            }
        }
        self.url.clone()
    }

    pub fn push_log(&mut self, is_stderr: bool, text: String) {
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(LogLine { is_stderr, text });
    }

    pub fn elapsed(&self) -> Option<Duration> {
        let start = self.started_at?;
        let end = self.finished_at.unwrap_or_else(Instant::now);
        Some(end.saturating_duration_since(start))
    }

    pub fn mark_running(&mut self) {
        self.status = JobStatus::Running;
        self.progress = JobProgress {
            phase: Some("Starting...".to_string()),
            ..Default::default()
        };
        self.started_at = Some(Instant::now());
        self.finished_at = None;
    }

    pub fn mark_done(&mut self) {
        self.status = JobStatus::Done;
        self.progress.percent = Some(100.0);
        self.progress.speed = None;
        self.progress.eta = Some("00:00".to_string());
        self.progress.phase = Some("Completed".to_string());
        self.finished_at = Some(Instant::now());
    }

    pub fn mark_failed(&mut self, reason: String) {
        self.status = JobStatus::Failed(reason);
        self.progress.speed = None;
        self.progress.eta = None;
        self.progress.phase = None;
        self.finished_at = Some(Instant::now());
    }

    pub fn mark_cancelled(&mut self) {
        self.status = JobStatus::Cancelled;
        self.progress.speed = None;
        self.progress.eta = None;
        self.progress.phase = Some("Cancelled".to_string());
        self.finished_at = Some(Instant::now());
    }

    pub fn reset_for_retry(&mut self) {
        self.status = JobStatus::Queued;
        self.progress = JobProgress::default();
        self.started_at = None;
        self.finished_at = None;
        self.push_log(false, "--- Re-queued for retry ---".to_string());
    }
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{rem:02}")
    } else {
        format!("{mins:02}:{rem:02}")
    }
}
