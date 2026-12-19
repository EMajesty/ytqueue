use std::path::{Component, PathBuf};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::TableState;
use tokio::sync::mpsc;

use crate::job::{Job, JobId, JobStatus};
use crate::parser::extract_links;
use crate::worker::{FinishStatus, RunnerConfig, WorkerEvent, WorkerPool};

pub const MIN_PARALLEL: usize = 1;
pub const MAX_PARALLEL: usize = 32;
const TOAST_DURATION: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    AddLinks,
    EditOutputDir,
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogView {
    #[default]
    Hidden,
    Split,
    Expanded,
}

#[derive(Debug, Clone, Default)]
pub struct TextInput {
    content: String,
    /// Cursor position measured in Unicode scalar values (chars), not bytes.
    cursor: usize,
}

impl TextInput {
    pub fn new(initial: impl Into<String>) -> Self {
        let content = initial.into();
        let cursor = content.chars().count();
        Self { content, cursor }
    }

    pub fn value(&self) -> &str {
        &self.content
    }

    pub fn cursor_char_index(&self) -> usize {
        self.cursor
    }

    pub fn clear(&mut self) {
        self.content.clear();
        self.cursor = 0;
    }

    fn byte_index(&self) -> usize {
        self.content
            .char_indices()
            .nth(self.cursor)
            .map(|(idx, _)| idx)
            .unwrap_or(self.content.len())
    }

    pub fn insert_char(&mut self, c: char) {
        let idx = self.byte_index();
        self.content.insert(idx, c);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, s: &str) {
        let idx = self.byte_index();
        self.content.insert_str(idx, s);
        self.cursor += s.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.cursor -= 1;
        let idx = self.byte_index();
        self.content.remove(idx);
    }

    pub fn delete(&mut self) {
        let len = self.content.chars().count();
        if self.cursor >= len {
            return;
        }
        let idx = self.byte_index();
        self.content.remove(idx);
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let len = self.content.chars().count();
        if self.cursor < len {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.content.chars().count();
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct QueueStats {
    pub total: usize,
    pub queued: usize,
    pub running: usize,
    pub done: usize,
    pub failed: usize,
    pub cancelled: usize,
}

pub struct App {
    pub jobs: Vec<Job>,
    next_job_id: JobId,
    pub selected: usize,
    pub table_state: TableState,
    pub max_parallel: usize,
    pub paused: bool,
    pub output_dir: PathBuf,
    pub mode: InputMode,
    pub link_input: TextInput,
    pub link_modal_notice: Option<String>,
    pub dir_input: TextInput,
    pub log_view: LogView,
    /// Lines scrolled UP from the bottom of the selected job's log (0 = pinned to bottom).
    pub log_scroll_from_bottom: usize,
    pub status_message: Option<(String, Instant)>,
    pub should_quit: bool,
    pub worker_pool: WorkerPool,
}

impl App {
    pub fn new(
        max_parallel: usize,
        output_dir: PathBuf,
        runner_config: RunnerConfig,
        worker_tx: mpsc::UnboundedSender<WorkerEvent>,
    ) -> Self {
        Self {
            jobs: Vec::new(),
            next_job_id: 1,
            selected: 0,
            table_state: TableState::default(),
            max_parallel: max_parallel.clamp(MIN_PARALLEL, MAX_PARALLEL),
            paused: false,
            output_dir: resolve_output_dir(output_dir),
            mode: InputMode::Normal,
            link_input: TextInput::default(),
            link_modal_notice: None,
            dir_input: TextInput::default(),
            log_view: LogView::Hidden,
            log_scroll_from_bottom: 0,
            status_message: None,
            should_quit: false,
            worker_pool: WorkerPool::new(runner_config, worker_tx),
        }
    }

    pub fn stats(&self) -> QueueStats {
        let mut s = QueueStats {
            total: self.jobs.len(),
            ..Default::default()
        };
        for job in &self.jobs {
            match job.status {
                JobStatus::Queued => s.queued += 1,
                JobStatus::Running => s.running += 1,
                JobStatus::Done => s.done += 1,
                JobStatus::Failed(_) => s.failed += 1,
                JobStatus::Cancelled => s.cancelled += 1,
            }
        }
        s
    }

    pub fn running_count(&self) -> usize {
        self.jobs.iter().filter(|j| j.status.is_running()).count()
    }

    pub fn selected_job(&self) -> Option<&Job> {
        self.jobs.get(self.selected)
    }

    pub fn active_toast(&self) -> Option<&str> {
        let (msg, at) = self.status_message.as_ref()?;
        if at.elapsed() <= TOAST_DURATION {
            Some(msg.as_str())
        } else {
            None
        }
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.status_message = Some((msg.into(), Instant::now()));
    }

    pub fn enqueue_links(&mut self, links: Vec<String>) -> usize {
        let count = links.len();
        if count == 0 {
            return 0;
        }
        for url in links {
            let id = self.next_job_id;
            self.next_job_id += 1;
            self.jobs.push(Job::new(id, url));
        }
        self.selected = self.jobs.len() - 1;
        self.table_state.select(Some(self.selected));
        self.log_scroll_from_bottom = 0;
        self.dispatch_pending();
        count
    }

    pub fn enqueue_from_text(&mut self, text: &str) -> usize {
        let links = extract_links(text);
        self.enqueue_links(links)
    }

    pub fn dispatch_pending(&mut self) {
        if self.paused {
            return;
        }

        while self.running_count() < self.max_parallel {
            let next_idx = self.jobs.iter().position(|j| j.status.is_queued());
            let Some(idx) = next_idx else {
                break;
            };
            let job = &mut self.jobs[idx];
            job.mark_running();
            let id = job.id;
            let url = job.url.clone();
            self.worker_pool.spawn(id, url, self.output_dir.clone());
        }
    }

    pub fn increase_parallel(&mut self) {
        if self.max_parallel < MAX_PARALLEL {
            self.max_parallel += 1;
            self.set_toast(format!("Parallel instances: {}", self.max_parallel));
            self.dispatch_pending();
        } else {
            self.set_toast(format!("Already at max parallel limit ({MAX_PARALLEL})"));
        }
    }

    pub fn decrease_parallel(&mut self) {
        if self.max_parallel > MIN_PARALLEL {
            self.max_parallel -= 1;
            if self.running_count() > self.max_parallel {
                self.set_toast(format!(
                    "Parallel instances: {} (active jobs will finish)",
                    self.max_parallel
                ));
            } else {
                self.set_toast(format!("Parallel instances: {}", self.max_parallel));
            }
        } else {
            self.set_toast(format!("Minimum parallel instances is {MIN_PARALLEL}"));
        }
    }

    pub fn toggle_pause(&mut self) {
        self.paused = !self.paused;
        if self.paused {
            self.set_toast("Queue paused (running downloads will finish)");
        } else {
            self.set_toast("Queue resumed");
            self.dispatch_pending();
        }
    }

    pub fn handle_worker_event(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Progress {
                id,
                percent,
                size,
                speed,
                eta,
                title,
                phase,
            } => {
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                    if let Some(p) = percent {
                        job.progress.percent = Some(p);
                    }
                    if size.is_some() {
                        job.progress.size = size;
                    }
                    if speed.is_some() {
                        job.progress.speed = speed;
                    }
                    if eta.is_some() {
                        job.progress.eta = eta;
                    }
                    if let Some(t) = title {
                        job.title = Some(t);
                    }
                    if phase.is_some() {
                        job.progress.phase = phase;
                    }
                }
            }
            WorkerEvent::Destination {
                id,
                path,
                already_downloaded,
            } => {
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                    job.destination = Some(path);
                    if already_downloaded {
                        job.progress.percent = Some(100.0);
                        job.progress.phase = Some("Already downloaded".to_string());
                    }
                }
            }
            WorkerEvent::Log {
                id,
                is_stderr,
                line,
            } => {
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                    job.push_log(is_stderr, line);
                }
            }
            WorkerEvent::Finished { id, status } => {
                self.worker_pool.mark_finished(id);
                if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
                    match status {
                        FinishStatus::Success => job.mark_done(),
                        FinishStatus::Failed(reason) => job.mark_failed(reason),
                        FinishStatus::Cancelled => job.mark_cancelled(),
                    }
                }
                self.dispatch_pending();
            }
        }
    }

    pub fn handle_paste(&mut self, raw: String) {
        let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
        match self.mode {
            InputMode::Normal => {
                let added = self.enqueue_from_text(&normalized);
                if added > 0 {
                    self.set_toast(format!(
                        "Queued {added} link{}",
                        if added == 1 { "" } else { "s" }
                    ));
                } else {
                    self.set_toast("No valid links found in pasted text");
                }
            }
            InputMode::AddLinks => {
                self.link_input.insert_str(&normalized);
                self.link_modal_notice = None;
            }
            InputMode::EditOutputDir => {
                let first_line = normalized.lines().next().unwrap_or("").trim();
                self.dir_input.insert_str(first_line);
            }
            InputMode::Help => {}
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        // Global Ctrl+C handling
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            match self.mode {
                InputMode::Normal => {
                    self.should_quit = true;
                }
                _ => {
                    self.mode = InputMode::Normal;
                }
            }
            return;
        }

        match self.mode {
            InputMode::Normal => self.handle_normal_key(key),
            InputMode::AddLinks => self.handle_add_links_key(key),
            InputMode::EditOutputDir => self.handle_edit_dir_key(key),
            InputMode::Help => self.handle_help_key(key),
        }
    }

    fn handle_normal_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Char('q'), _) => self.should_quit = true,
            (KeyCode::Char('a'), _) | (KeyCode::Char('i'), _) => {
                self.link_input.clear();
                self.link_modal_notice = None;
                self.mode = InputMode::AddLinks;
            }
            (KeyCode::Char('o'), _) => {
                self.dir_input = TextInput::new(self.output_dir.to_string_lossy().to_string());
                self.mode = InputMode::EditOutputDir;
            }
            (KeyCode::Char('?'), _) | (KeyCode::Char('h'), _) => {
                self.mode = InputMode::Help;
            }
            (KeyCode::Char('+'), _) | (KeyCode::Char('='), _) | (KeyCode::Char(']'), _) => {
                self.increase_parallel();
            }
            (KeyCode::Char('-'), _) | (KeyCode::Char('['), _) => {
                self.decrease_parallel();
            }
            (KeyCode::Char('p'), _) | (KeyCode::Char(' '), _) => {
                self.toggle_pause();
            }
            (KeyCode::Char('j'), KeyModifiers::NONE) | (KeyCode::Down, KeyModifiers::NONE) => {
                self.select_next();
            }
            (KeyCode::Char('k'), KeyModifiers::NONE) | (KeyCode::Up, KeyModifiers::NONE) => {
                self.select_prev();
            }
            (KeyCode::Char('g'), _) | (KeyCode::Home, _) => {
                if !self.jobs.is_empty() {
                    self.selected = 0;
                    self.log_scroll_from_bottom = 0;
                }
            }
            (KeyCode::Char('G'), _) | (KeyCode::End, _) => {
                if !self.jobs.is_empty() {
                    self.selected = self.jobs.len() - 1;
                    self.log_scroll_from_bottom = 0;
                }
            }
            (KeyCode::Char('J'), _) | (KeyCode::Down, KeyModifiers::SHIFT) => {
                self.move_selected_down();
            }
            (KeyCode::Char('K'), _) | (KeyCode::Up, KeyModifiers::SHIFT) => {
                self.move_selected_up();
            }
            (KeyCode::Char('c'), _) => {
                self.cancel_selected();
            }
            (KeyCode::Char('r'), KeyModifiers::NONE) => {
                self.retry_selected();
            }
            (KeyCode::Char('R'), _) => {
                self.retry_all_failed();
            }
            (KeyCode::Char('d'), KeyModifiers::NONE) | (KeyCode::Delete, _) => {
                self.remove_selected();
            }
            (KeyCode::Char('C'), _) => {
                self.clear_finished();
            }
            (KeyCode::Char('l'), _) => {
                self.log_view = match self.log_view {
                    LogView::Hidden => LogView::Split,
                    LogView::Split | LogView::Expanded => LogView::Hidden,
                };
            }
            (KeyCode::Enter, _) => {
                self.log_view = match self.log_view {
                    LogView::Expanded => LogView::Split,
                    LogView::Hidden | LogView::Split => LogView::Expanded,
                };
            }
            (KeyCode::PageUp, _) | (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.scroll_logs_up(5);
            }
            (KeyCode::PageDown, _) | (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                self.scroll_logs_down(5);
            }
            (KeyCode::Esc, _) => {
                if self.log_view != LogView::Hidden {
                    self.log_view = LogView::Hidden;
                }
            }
            _ => {}
        }
    }

    fn handle_add_links_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.mode = InputMode::Normal;
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                self.mode = InputMode::Normal;
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.link_input.clear();
                self.link_modal_notice = None;
            }
            (KeyCode::Char('j'), KeyModifiers::CONTROL) => {
                self.link_input.insert_char('\n');
                self.link_modal_notice = None;
            }
            (KeyCode::Enter, mods)
                if mods.contains(KeyModifiers::SHIFT) || mods.contains(KeyModifiers::ALT) =>
            {
                self.link_input.insert_char('\n');
                self.link_modal_notice = None;
            }
            (KeyCode::Enter, _) => {
                let raw = self.link_input.value().trim().to_string();
                if raw.is_empty() {
                    return;
                }
                let added = self.enqueue_from_text(&raw);
                self.link_input.clear();
                if added > 0 {
                    let msg = format!(
                        "Queued {added} link{} — paste more or press Esc to close",
                        if added == 1 { "" } else { "s" }
                    );
                    self.link_modal_notice = Some(msg);
                    self.set_toast(format!(
                        "Queued {added} link{}",
                        if added == 1 { "" } else { "s" }
                    ));
                } else {
                    self.link_modal_notice = Some(
                        "No valid links recognized (expected http(s)://, youtu.be/..., etc.)"
                            .to_string(),
                    );
                }
            }
            (KeyCode::Backspace, _) => {
                self.link_input.backspace();
                self.link_modal_notice = None;
            }
            (KeyCode::Delete, _) => {
                self.link_input.delete();
                self.link_modal_notice = None;
            }
            (KeyCode::Left, _) => self.link_input.move_left(),
            (KeyCode::Right, _) => self.link_input.move_right(),
            (KeyCode::Home, _) => self.link_input.move_home(),
            (KeyCode::End, _) => self.link_input.move_end(),
            (KeyCode::Char(c), mods)
                if !mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT) =>
            {
                self.link_input.insert_char(c);
                self.link_modal_notice = None;
            }
            _ => {}
        }
    }

    fn handle_edit_dir_key(&mut self, key: KeyEvent) {
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                self.mode = InputMode::Normal;
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.dir_input.clear();
            }
            (KeyCode::Enter, _) => {
                let raw = self.dir_input.value().trim();
                let target = if raw.is_empty() {
                    PathBuf::from(".")
                } else {
                    PathBuf::from(raw)
                };
                self.output_dir = resolve_output_dir(target);
                self.set_toast(format!("Output dir: {}", self.output_dir.display()));
                self.mode = InputMode::Normal;
            }
            (KeyCode::Backspace, _) => self.dir_input.backspace(),
            (KeyCode::Delete, _) => self.dir_input.delete(),
            (KeyCode::Left, _) => self.dir_input.move_left(),
            (KeyCode::Right, _) => self.dir_input.move_right(),
            (KeyCode::Home, _) => self.dir_input.move_home(),
            (KeyCode::End, _) => self.dir_input.move_end(),
            (KeyCode::Char(c), mods)
                if !mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT) =>
            {
                self.dir_input.insert_char(c);
            }
            _ => {}
        }
    }

    fn handle_help_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('h') | KeyCode::Char('q')
            | KeyCode::Enter => {
                self.mode = InputMode::Normal;
            }
            _ => {}
        }
    }

    fn select_next(&mut self) {
        if !self.jobs.is_empty() && self.selected + 1 < self.jobs.len() {
            self.selected += 1;
            self.log_scroll_from_bottom = 0;
        }
    }

    fn select_prev(&mut self) {
        if !self.jobs.is_empty() && self.selected > 0 {
            self.selected -= 1;
            self.log_scroll_from_bottom = 0;
        }
    }

    fn move_selected_up(&mut self) {
        if self.selected > 0 && self.selected < self.jobs.len() {
            self.jobs.swap(self.selected, self.selected - 1);
            self.selected -= 1;
        }
    }

    fn move_selected_down(&mut self) {
        if self.selected + 1 < self.jobs.len() {
            self.jobs.swap(self.selected, self.selected + 1);
            self.selected += 1;
        }
    }

    fn cancel_selected(&mut self) {
        let Some(job) = self.jobs.get(self.selected) else {
            return;
        };
        let id = job.id;
        if job.status.is_running() {
            if self.worker_pool.cancel(id) {
                self.set_toast(format!("Cancelling job #{id}..."));
            }
        } else if job.status.is_queued() {
            if let Some(j) = self.jobs.get_mut(self.selected) {
                j.mark_cancelled();
                self.set_toast(format!("Cancelled queued job #{id}"));
            }
        } else {
            self.set_toast("Selected job is not running or queued");
        }
    }

    fn retry_selected(&mut self) {
        let Some(job) = self.jobs.get_mut(self.selected) else {
            return;
        };
        if job.status.is_retryable() {
            let id = job.id;
            job.reset_for_retry();
            self.set_toast(format!("Re-queued job #{id}"));
            self.dispatch_pending();
        } else {
            self.set_toast("Only failed or cancelled jobs can be retried");
        }
    }

    fn retry_all_failed(&mut self) {
        let mut count = 0;
        for job in &mut self.jobs {
            if job.status.is_retryable() {
                job.reset_for_retry();
                count += 1;
            }
        }
        if count > 0 {
            self.set_toast(format!("Re-queued {count} job(s)"));
            self.dispatch_pending();
        } else {
            self.set_toast("No failed or cancelled jobs to retry");
        }
    }

    fn remove_selected(&mut self) {
        let Some(job) = self.jobs.get(self.selected) else {
            return;
        };
        if job.status.is_running() {
            self.set_toast("Job is running — press 'c' to cancel it first");
            return;
        }
        let id = job.id;
        self.jobs.remove(self.selected);
        if self.selected >= self.jobs.len() && !self.jobs.is_empty() {
            self.selected = self.jobs.len() - 1;
        }
        self.log_scroll_from_bottom = 0;
        self.set_toast(format!("Removed job #{id}"));
    }

    fn clear_finished(&mut self) {
        let before = self.jobs.len();
        self.jobs.retain(|j| !j.status.is_clearable());
        let removed = before - self.jobs.len();
        if self.jobs.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.jobs.len() {
            self.selected = self.jobs.len() - 1;
        }
        if removed > 0 {
            self.set_toast(format!("Cleared {removed} finished job(s)"));
        } else {
            self.set_toast("No finished jobs to clear");
        }
    }

    fn scroll_logs_up(&mut self, amount: usize) {
        if let Some(job) = self.jobs.get(self.selected) {
            let max_scroll = job.logs.len().saturating_sub(1);
            self.log_scroll_from_bottom = (self.log_scroll_from_bottom + amount).min(max_scroll);
        }
    }

    fn scroll_logs_down(&mut self, amount: usize) {
        self.log_scroll_from_bottom = self.log_scroll_from_bottom.saturating_sub(amount);
    }
}

pub fn resolve_output_dir(path: PathBuf) -> PathBuf {
    let raw = path.to_string_lossy();
    let expanded = expand_tilde(&raw);

    let abs = if expanded.is_absolute() {
        expanded
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(expanded)
    } else {
        expanded
    };

    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home);
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}
