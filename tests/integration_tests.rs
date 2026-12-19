use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use ytqueue::app::{App, InputMode, LogView, TextInput};
use ytqueue::job::JobStatus;
use ytqueue::parser::{ParsedOutput, extract_links, parse_yt_dlp_line};
use ytqueue::ui;
use ytqueue::worker::{RunnerConfig, WorkerEvent};

#[test]
fn extract_links_handles_multiline_markdown_and_dedup() {
    let raw = r#"
        # comment line to ignore https://ignored.example.com/1
        Check out these videos:
        https://www.youtube.com/watch?v=dQw4w9WgXcQ
        - [Cool Talk](https://youtu.be/abc123XYZ),
        <https://vimeo.com/123456789>
        https://www.youtube.com/watch?v=dQw4w9WgXcQ
        https://en.wikipedia.org/wiki/Rust_(programming_language)
        youtu.be/shortLink99
    "#;

    let links = extract_links(raw);
    assert_eq!(
        links,
        vec![
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/abc123XYZ",
            "https://vimeo.com/123456789",
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            "youtu.be/shortLink99",
        ]
    );
}

#[test]
fn parse_structured_progress_preserves_pipes_in_title() {
    let line = "__YTQ__| 42.5%| 50.00MiB|  4.20MiB/s|00:07|downloading|My Song | Official Video | 4K";
    match parse_yt_dlp_line(line) {
        ParsedOutput::Progress {
            percent,
            size,
            speed,
            eta,
            title,
            phase,
        } => {
            assert_eq!(percent, Some(42.5));
            assert_eq!(size.as_deref(), Some("50.00MiB"));
            assert_eq!(speed.as_deref(), Some("4.20MiB/s"));
            assert_eq!(eta.as_deref(), Some("00:07"));
            assert_eq!(title.as_deref(), Some("My Song | Official Video | 4K"));
            assert_eq!(phase.as_deref(), Some("Downloading"));
        }
        other => panic!("expected Progress, got {other:?}"),
    }
}

#[test]
fn parse_postprocess_and_destination_and_standard_progress() {
    match parse_yt_dlp_line("__YTQ_PP__|started|Merger") {
        ParsedOutput::Progress { percent, phase, .. } => {
            assert_eq!(percent, Some(100.0));
            assert_eq!(phase.as_deref(), Some("Post-processing (Merger)"));
        }
        other => panic!("expected Postprocess progress, got {other:?}"),
    }

    match parse_yt_dlp_line("[download] Destination: /tmp/My Video [id].mp4") {
        ParsedOutput::Destination {
            path,
            already_downloaded,
        } => {
            assert_eq!(path, "/tmp/My Video [id].mp4");
            assert!(!already_downloaded);
        }
        other => panic!("expected Destination, got {other:?}"),
    }

    match parse_yt_dlp_line("[Merger] Merging formats into \"final_output.mkv\"") {
        ParsedOutput::Destination {
            path,
            already_downloaded,
        } => {
            assert_eq!(path, "final_output.mkv");
            assert!(!already_downloaded);
        }
        other => panic!("expected Merger destination, got {other:?}"),
    }

    match parse_yt_dlp_line("[download]  63.4% of  120.50MiB at    8.10MiB/s ETA 00:05") {
        ParsedOutput::Progress {
            percent,
            size,
            speed,
            eta,
            ..
        } => {
            assert_eq!(percent, Some(63.4));
            assert_eq!(size.as_deref(), Some("120.50MiB"));
            assert_eq!(speed.as_deref(), Some("8.10MiB/s"));
            assert_eq!(eta.as_deref(), Some("00:05"));
        }
        other => panic!("expected standard progress, got {other:?}"),
    }
}

#[test]
fn text_input_handles_unicode_safely() {
    let mut input = TextInput::new("héllo🚀");
    input.move_left();
    input.insert_char('!');
    assert_eq!(input.value(), "héllo!🚀");
    input.backspace();
    assert_eq!(input.value(), "héllo🚀");
    input.move_home();
    input.delete();
    assert_eq!(input.value(), "éllo🚀");
}

fn shared_mock_yt_dlp() -> PathBuf {
    static SCRIPT: OnceLock<PathBuf> = OnceLock::new();
    SCRIPT
        .get_or_init(|| {
            let dir = std::env::temp_dir().join(format!("ytqueue_test_{}", std::process::id()));
            let _ = fs::create_dir_all(&dir);
            let script_path = dir.join("mock-yt-dlp.sh");
            let body = r#"#!/bin/sh
for last; do true; done
url="$last"
name="${url##*/}"
case "$url" in
  *fail*)
    echo "ERROR: Video unavailable" >&2
    exit 1
    ;;
  *slow*)
    echo "__YTQ__| 10.0%| 100.00MiB|  1.00MiB/s|01:30|downloading|Slow Video"
    sleep 10
    exit 0
    ;;
esac
echo "[youtube] Extracting URL: $url"
echo "[download] Destination: video_${name}.mp4"
echo "__YTQ__| 25.0%| 10.00MiB|  2.00MiB/s|00:04|downloading|Title for ${name}"
sleep 0.25
echo "__YTQ__|100.0%| 10.00MiB|  5.00MiB/s|00:00|finished|Title for ${name}"
exit 0
"#;
            fs::write(&script_path, body).expect("write mock script");
            let mut perms = fs::metadata(&script_path).expect("metadata").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&script_path, perms).expect("chmod");
            script_path
        })
        .clone()
}

async fn pump_until<F>(
    app: &mut App,
    rx: &mut mpsc::UnboundedReceiver<WorkerEvent>,
    timeout: Duration,
    mut predicate: F,
) where
    F: FnMut(&App) -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while !predicate(app) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for condition; jobs={:?}", app.jobs);
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Some(ev)) => app.handle_worker_event(ev),
            Ok(None) => panic!("worker event channel closed unexpectedly"),
            Err(_) => panic!("timed out waiting for worker event; jobs={:?}", app.jobs),
        }
    }
}

#[tokio::test]
async fn parallel_limit_dynamic_scaling_and_progress_streaming() {
    let script = shared_mock_yt_dlp();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let cfg = RunnerConfig {
        yt_dlp_bin: script.to_string_lossy().to_string(),
        extra_args: vec![],
    };

    let mut app = App::new(1, PathBuf::from("."), cfg, tx);

    // Paste 4 links directly in Normal mode
    app.handle_paste(
        "https://example.com/v1\nhttps://example.com/v2\nhttps://example.com/v3\nhttps://example.com/v4"
            .to_string(),
    );

    assert_eq!(app.jobs.len(), 4);
    assert_eq!(app.running_count(), 1);
    assert_eq!(app.stats().queued, 3);

    // Dynamically increase parallelism from 1 -> 3 using '+' key
    app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::NONE));
    assert_eq!(app.max_parallel, 3);
    assert_eq!(app.running_count(), 3);
    assert_eq!(app.stats().queued, 1);

    // Wait for all 4 jobs to finish
    pump_until(&mut app, &mut rx, Duration::from_secs(5), |a| {
        a.stats().done == 4
    })
    .await;

    assert_eq!(app.jobs[0].title.as_deref(), Some("Title for v1"));
    assert_eq!(app.jobs[0].destination.as_deref(), Some("video_v1.mp4"));
    assert_eq!(app.jobs[3].title.as_deref(), Some("Title for v4"));

    app.worker_pool.shutdown_all().await;
}

#[tokio::test]
async fn cancel_and_retry_and_error_capture() {
    let script = shared_mock_yt_dlp();

    let (tx, mut rx) = mpsc::unbounded_channel();
    let cfg = RunnerConfig {
        yt_dlp_bin: script.to_string_lossy().to_string(),
        extra_args: vec![],
    };

    let mut app = App::new(2, PathBuf::from("."), cfg, tx);
    app.enqueue_from_text("https://example.com/fail_vid\nhttps://example.com/slow_vid");

    // Wait until job 1 fails and job 2 emits progress
    pump_until(&mut app, &mut rx, Duration::from_secs(5), |a| {
        matches!(a.jobs[0].status, JobStatus::Failed(_)) && a.jobs[1].progress.percent.is_some()
    })
    .await;

    assert_eq!(
        app.jobs[0].status,
        JobStatus::Failed("ERROR: Video unavailable".to_string())
    );

    // Select job 2 and cancel it with 'c'
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected, 1);
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));

    pump_until(&mut app, &mut rx, Duration::from_secs(5), |a| {
        a.jobs[1].status == JobStatus::Cancelled
    })
    .await;

    // Retry the cancelled job with 'r', then shut down cleanly
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    assert_eq!(app.jobs[1].status, JobStatus::Running);

    app.worker_pool.shutdown_all().await;
}

#[test]
fn add_links_modal_and_ui_rendering_smoke_tests() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(3, PathBuf::from("./downloads"), RunnerConfig::default(), tx);
    app.paused = true; // Keep jobs queued without spawning real yt-dlp in sync UI test

    // Open Add Links modal, paste two links, press Enter, then Esc
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert_eq!(app.mode, InputMode::AddLinks);
    app.handle_paste("https://youtu.be/one\nhttps://youtu.be/two".to_string());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.jobs.len(), 2);
    assert_eq!(app.mode, InputMode::AddLinks);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.mode, InputMode::Normal);

    // Populate diverse statuses for rendering coverage
    app.jobs[0].status = JobStatus::Running;
    app.jobs[0].progress.percent = Some(55.5);
    app.jobs[0].progress.speed = Some("3.20MiB/s".to_string());
    app.jobs[0].progress.eta = Some("00:14".to_string());
    app.jobs[0].push_log(false, "[youtube] Extracting URL".to_string());
    app.jobs[0].push_log(true, "WARNING: test warning".to_string());

    for (w, h) in [(120, 36), (80, 24), (50, 24), (36, 20), (30, 12)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();

        app.mode = InputMode::Normal;
        app.log_view = LogView::Hidden;
        terminal.draw(|f| ui::render(f, &mut app)).unwrap();

        app.log_view = LogView::Split;
        terminal.draw(|f| ui::render(f, &mut app)).unwrap();

        app.log_view = LogView::Expanded;
        terminal.draw(|f| ui::render(f, &mut app)).unwrap();
        app.log_view = LogView::Hidden;

        app.mode = InputMode::AddLinks;
        terminal.draw(|f| ui::render(f, &mut app)).unwrap();

        app.mode = InputMode::EditOutputDir;
        terminal.draw(|f| ui::render(f, &mut app)).unwrap();

        app.mode = InputMode::Help;
        terminal.draw(|f| ui::render(f, &mut app)).unwrap();
    }
}

#[test]
fn header_and_footer_wrap_onto_multiple_rows_on_narrow_terminals() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        3,
        PathBuf::from("/home/user/videos/downloads"),
        RunnerConfig::default(),
        tx,
    );
    app.set_toast("Queued 2 links");

    let backend = TestBackend::new(50, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();

    let buf = terminal.backend().buffer();
    let rendered_rows: Vec<String> = (0..24)
        .map(|y| {
            (0..50)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect();
    let full_text = rendered_rows.join("\n");

    // Top bar items that would have been truncated on a single 50-col row are now visible
    assert!(full_text.contains("ytqueue"), "missing app title:\n{full_text}");
    assert!(full_text.contains("Workers: 0/3"), "missing workers:\n{full_text}");
    assert!(full_text.contains("Failed: 0"), "missing failed stat:\n{full_text}");
    assert!(
        full_text.contains("Dir: /home/user/videos/downloads"),
        "missing dir:\n{full_text}"
    );

    // Bottom keybind items and toast are all visible across wrapped rows
    assert!(full_text.contains("[a] Add/Paste"), "missing first keybind:\n{full_text}");
    assert!(full_text.contains("[q] Quit"), "missing last keybind:\n{full_text}");
    assert!(full_text.contains("Queued 2 links"), "missing toast:\n{full_text}");

    // Confirm header took > 3 rows (borders + >=2 content rows) and footer took > 1 row
    let queue_row = rendered_rows
        .iter()
        .position(|r| r.contains("Queue (0)"))
        .expect("queue header present");
    assert!(
        queue_row >= 4,
        "expected wrapped header to take at least 4 rows, Queue started at row {queue_row}:\n{full_text}"
    );
    assert!(
        rendered_rows[23].contains("[q] Quit") || rendered_rows[22].contains("[q] Quit"),
        "expected wrapped footer at bottom:\n{full_text}"
    );
}

#[test]
fn adding_links_scrolls_queue_to_latest_row() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(3, PathBuf::from("."), RunnerConfig::default(), tx);
    app.paused = true;

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();

    // Add more links than can fit in the queue viewport
    for i in 1..=25 {
        app.handle_paste(format!("https://youtu.be/v{i:02}"));
    }

    assert_eq!(app.selected, 24);
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();

    let buf = terminal.backend().buffer();
    let rendered = (0..24)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");

    assert!(
        rendered.contains("https://youtu.be/v25"),
        "expected latest row v25 to be visible:\n{rendered}"
    );
    assert!(
        app.table_state.offset() > 0,
        "expected table to have scrolled down (offset={})",
        app.table_state.offset()
    );

    // Adding one more link after scrolling to top still jumps back down to the new latest row
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE));
    assert_eq!(app.selected, 0);
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();
    assert_eq!(app.table_state.offset(), 0);

    app.handle_paste("https://youtu.be/v26".to_string());
    assert_eq!(app.selected, 25);
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();

    let buf = terminal.backend().buffer();
    let rendered = (0..24)
        .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        rendered.contains("https://youtu.be/v26"),
        "expected newly added v26 to be visible:\n{rendered}"
    );
    assert!(app.table_state.offset() > 0);
}

#[test]
fn log_panel_is_hidden_by_default_and_toggles_cleanly() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(3, PathBuf::from("."), RunnerConfig::default(), tx);
    app.paused = true;
    app.enqueue_from_text("https://youtu.be/test1");

    assert_eq!(app.log_view, LogView::Hidden);

    let backend = TestBackend::new(100, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();

    let render_text = |term: &Terminal<TestBackend>| -> String {
        let buf = term.backend().buffer();
        (0..24)
            .map(|y| (0..100).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    };

    // Default: log panel is hidden
    let hidden_view = render_text(&terminal);
    assert!(!hidden_view.contains("Log #1"), "log panel should be hidden by default:\n{hidden_view}");

    // Press 'l' to show bottom split log panel
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    assert_eq!(app.log_view, LogView::Split);
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();
    let split_view = render_text(&terminal);
    assert!(split_view.contains("Log #1"), "log panel should appear after pressing 'l':\n{split_view}");

    // Press Enter to expand full-height log view
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.log_view, LogView::Expanded);
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();
    let expanded_view = render_text(&terminal);
    assert!(expanded_view.contains("Expanded Logs"));

    // Press Esc to hide logs again
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.log_view, LogView::Hidden);
}

#[test]
fn output_dir_resolves_dot_to_full_absolute_path() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut app = App::new(3, PathBuf::from("."), RunnerConfig::default(), tx);
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(app.output_dir, cwd);
    assert!(app.output_dir.is_absolute());

    let backend = TestBackend::new(140, 24);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| ui::render(f, &mut app)).unwrap();

    let buf = terminal.backend().buffer();
    let header_text: String = (0..6)
        .map(|y| (0..140).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");

    let expected = format!("Dir: {}", cwd.display());
    assert!(
        header_text.contains(&expected),
        "expected full path '{expected}' in header:\n{header_text}"
    );
}
