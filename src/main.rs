use std::io::{self, Stdout};
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::mpsc;
use tokio::time;

use ytqueue::app::{App, MAX_PARALLEL, MIN_PARALLEL};
use ytqueue::worker::{RunnerConfig, WorkerEvent};

#[derive(Parser, Debug)]
#[command(
    name = "ytqueue",
    version,
    about = "Terminal UI to queue and run yt-dlp downloads in parallel"
)]
struct Cli {
    /// Initial number of parallel yt-dlp instances (adjustable live with +/-)
    #[arg(short = 'j', long = "parallel", default_value_t = 3)]
    parallel: usize,

    /// Output directory passed to yt-dlp (-P)
    #[arg(short = 'o', long = "output-dir", default_value = ".")]
    output_dir: PathBuf,

    /// Path or name of the yt-dlp executable
    #[arg(long = "yt-dlp-bin", default_value = "yt-dlp")]
    yt_dlp_bin: String,

    /// Extra arguments forwarded to every yt-dlp invocation (use `--` or repeat `--arg`)
    #[arg(long = "arg", allow_hyphen_values = true)]
    yt_dlp_args: Vec<String>,

    /// Optional initial URLs to enqueue on startup
    urls: Vec<String>,
}

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste)?;
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend)?;
        Ok(Self { terminal })
    }

    fn restore(&mut self) -> io::Result<()> {
        disable_raw_mode()?;
        execute!(
            self.terminal.backend_mut(),
            DisableBracketedPaste,
            LeaveAlternateScreen
        )?;
        self.terminal.show_cursor()?;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn install_panic_hook() {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = disable_raw_mode();
        let mut stdout = io::stdout();
        let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen);
        original_hook(panic_info);
    }));
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let cli = Cli::parse();

    install_panic_hook();

    let (worker_tx, mut worker_rx) = mpsc::unbounded_channel::<WorkerEvent>();
    let runner_config = RunnerConfig {
        yt_dlp_bin: cli.yt_dlp_bin,
        extra_args: cli.yt_dlp_args,
    };

    let parallel = cli.parallel.clamp(MIN_PARALLEL, MAX_PARALLEL);
    let mut app = App::new(parallel, cli.output_dir, runner_config, worker_tx);

    if !cli.urls.is_empty() {
        let joined = cli.urls.join("\n");
        let added = app.enqueue_from_text(&joined);
        if added > 0 {
            app.set_toast(format!("Queued {added} initial link(s)"));
        }
    }

    let mut guard = TerminalGuard::enter()?;
    let run_result = run_event_loop(&mut guard.terminal, &mut app, &mut worker_rx).await;

    // Gracefully terminate any running yt-dlp subprocesses before exiting
    app.worker_pool.shutdown_all().await;
    drop(guard);

    run_result
}

async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    worker_rx: &mut mpsc::UnboundedReceiver<WorkerEvent>,
) -> io::Result<()> {
    let mut events = EventStream::new();
    let mut tick = time::interval(Duration::from_millis(120));

    loop {
        terminal.draw(|f| ytqueue::ui::render(f, app))?;

        if app.should_quit {
            break;
        }

        tokio::select! {
            maybe_event = events.next() => {
                match maybe_event {
                    Some(Ok(Event::Key(key))) => {
                        // Ignore key release events on terminals with enhanced keyboard protocols
                        if key.kind == KeyEventKind::Press || key.kind == KeyEventKind::Repeat {
                            app.handle_key(key);
                        }
                    }
                    Some(Ok(Event::Paste(data))) => {
                        app.handle_paste(data);
                    }
                    Some(Ok(Event::Resize(_, _))) => {}
                    Some(Err(_)) | None => break,
                    _ => {}
                }
            }
            Some(worker_event) = worker_rx.recv() => {
                app.handle_worker_event(worker_event);
                // Drain any additional queued worker events before redrawing
                while let Ok(more) = worker_rx.try_recv() {
                    app.handle_worker_event(more);
                }
            }
            _ = tick.tick() => {
                // Periodic redraw for live elapsed timers and toast expiration
            }
        }
    }

    Ok(())
}
