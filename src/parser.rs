use std::collections::HashSet;

pub const PROGRESS_PREFIX: &str = "__YTQ__|";
pub const POSTPROCESS_PREFIX: &str = "__YTQ_PP__|";

pub const DOWNLOAD_PROGRESS_TEMPLATE: &str = "download:__YTQ__|%(progress._percent_str)s|%(progress._total_bytes_str,progress._total_bytes_estimate_str)s|%(progress._speed_str)s|%(progress._eta_str)s|%(progress.status)s|%(info.title)s";
pub const POSTPROCESS_PROGRESS_TEMPLATE: &str =
    "postprocess:__YTQ_PP__|%(progress.status)s|%(progress.postprocessor)s";

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedOutput {
    Progress {
        percent: Option<f64>,
        size: Option<String>,
        speed: Option<String>,
        eta: Option<String>,
        title: Option<String>,
        phase: Option<String>,
    },
    Destination {
        path: String,
        already_downloaded: bool,
    },
    LogLine(String),
}

/// Extract URLs / yt-dlp targets from pasted or typed text.
///
/// Supports:
/// - Newline or whitespace-separated URLs
/// - Markdown links `[title](https://...)`
/// - Angle-bracketed / quoted URLs `<https://...>`, `"https://..."`
/// - Copying mixed text (prose + URLs): if explicit URLs are found, only those are extracted
/// - Bare domains/search targets (e.g. `youtu.be/...`, `www.youtube.com/...`, `ytsearch:...`)
pub fn extract_links(input: &str) -> Vec<String> {
    let mut explicit_urls = Vec::new();
    let mut fallback_candidates = Vec::new();

    for raw_line in input.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // Handle markdown links like [text](https://example.com) anywhere in the line
        let mut rest = line;
        while let Some(idx) = rest.find("](") {
            let after = &rest[idx + 2..];
            if let Some(end) = after.find(')') {
                let inner = clean_token(&after[..end]);
                if is_explicit_url(&inner) {
                    explicit_urls.push(inner);
                }
                rest = &after[end + 1..];
            } else {
                break;
            }
        }

        for raw_token in line.split_whitespace() {
            // Skip tokens that are markdown link fragments already extracted above
            if let Some(md_idx) = raw_token.find("](") {
                let after = &raw_token[md_idx + 2..];
                let inner = clean_token(after.trim_end_matches(')'));
                if is_explicit_url(&inner) {
                    explicit_urls.push(inner);
                    continue;
                }
            }

            let token = clean_token(raw_token);
            if token.is_empty() {
                continue;
            }

            if is_explicit_url(&token) {
                explicit_urls.push(token);
            } else if is_shorthand_target(&token) {
                fallback_candidates.push(token);
            }
        }
    }

    let chosen = if !explicit_urls.is_empty() {
        // Include shorthand targets only if they don't look like plain words;
        // explicit URLs + shorthand targets together handle mixed pastes like
        // "https://youtube.com/... \n youtu.be/..."
        let mut combined = explicit_urls;
        combined.extend(fallback_candidates);
        combined
    } else {
        fallback_candidates
    };

    // Deduplicate while preserving order
    let mut seen = HashSet::new();
    let mut result = Vec::with_capacity(chosen.len());
    for item in chosen {
        if seen.insert(item.clone()) {
            result.push(item);
        }
    }
    result
}

fn clean_token(raw: &str) -> String {
    let mut s = raw.trim();
    // Strip leading wrappers
    s = s.trim_start_matches(|c| matches!(c, '<' | '"' | '\'' | '(' | '['));

    // Strip trailing wrappers carefully (keep balanced parentheses in URLs)
    loop {
        let before = s;
        s = s.trim_end_matches(|c| matches!(c, '>' | '"' | '\'' | ',' | ';'));
        if s.ends_with(')') {
            let opens = s.chars().filter(|&c| c == '(').count();
            let closes = s.chars().filter(|&c| c == ')').count();
            if closes > opens {
                s = &s[..s.len() - 1];
            }
        }
        if s.ends_with(']') {
            let opens = s.chars().filter(|&c| c == '[').count();
            let closes = s.chars().filter(|&c| c == ']').count();
            if closes > opens {
                s = &s[..s.len() - 1];
            }
        }
        if s == before {
            break;
        }
    }

    s.to_string()
}

fn is_explicit_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && s.len() > 10
        && s.contains('.')
}

fn is_shorthand_target(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("www.") && s.contains('/') && s.len() > 6 {
        return true;
    }
    if lower.starts_with("youtu.be/") && s.len() > "youtu.be/".len() {
        return true;
    }
    if (lower.starts_with("youtube.com/") || lower.starts_with("m.youtube.com/")) && s.len() > 14 {
        return true;
    }
    if lower.starts_with("ytsearch") && s.contains(':') {
        return true;
    }
    false
}

/// Parse a single stdout or stderr line from `yt-dlp`.
pub fn parse_yt_dlp_line(raw_line: &str) -> ParsedOutput {
    let line = raw_line.trim_end_matches(['\r', '\n']);

    // 1. Structured download progress template
    if let Some(rest) = line.strip_prefix(PROGRESS_PREFIX) {
        let parts: Vec<&str> = rest.splitn(6, '|').collect();
        if parts.len() >= 5 {
            let percent = parse_percent(parts[0]);
            let size = clean_metric(parts[1]);
            let speed = clean_metric(parts[2]);
            let eta = clean_metric(parts[3]);
            let status = parts[4].trim();
            let title = parts.get(5).and_then(|t| clean_metric(t));

            let phase = match status {
                "downloading" => Some("Downloading".to_string()),
                "finished" => Some("Processing...".to_string()),
                _ => None,
            };

            return ParsedOutput::Progress {
                percent,
                size,
                speed,
                eta,
                title,
                phase,
            };
        }
    }

    // 2. Structured post-processing template
    if let Some(rest) = line.strip_prefix(POSTPROCESS_PREFIX) {
        let parts: Vec<&str> = rest.splitn(2, '|').collect();
        if parts.len() == 2 {
            let status = parts[0].trim();
            let pp = clean_metric(parts[1]).unwrap_or_else(|| "Post-processor".to_string());
            let phase = match status {
                "started" | "processing" => Some(format!("Post-processing ({pp})")),
                "finished" => Some("Finalizing...".to_string()),
                _ => Some(format!("{pp} ({status})")),
            };
            return ParsedOutput::Progress {
                percent: Some(100.0),
                size: None,
                speed: None,
                eta: None,
                title: None,
                phase,
            };
        }
    }

    let trimmed = line.trim();

    // 3. Destination / Merger / Already downloaded detection
    if let Some(dest) = trimmed.strip_prefix("[download] Destination: ") {
        let path = dest.trim().to_string();
        if !path.is_empty() {
            return ParsedOutput::Destination {
                path,
                already_downloaded: false,
            };
        }
    }

    if let Some(dest) = trimmed.strip_prefix("[ExtractAudio] Destination: ") {
        let path = dest.trim().to_string();
        if !path.is_empty() {
            return ParsedOutput::Destination {
                path,
                already_downloaded: false,
            };
        }
    }

    if let Some(rest) = trimmed.strip_prefix("[Merger] Merging formats into \"") {
        if let Some(path) = rest.strip_suffix('"') {
            if !path.is_empty() {
                return ParsedOutput::Destination {
                    path: path.to_string(),
                    already_downloaded: false,
                };
            }
        }
    }

    if let Some(rest) = trimmed.strip_prefix("[download] ") {
        if let Some(path) = rest.strip_suffix(" has already been downloaded") {
            let path = path.trim().to_string();
            if !path.is_empty() {
                return ParsedOutput::Destination {
                    path,
                    already_downloaded: true,
                };
            }
        }

        // 4. Fallback standard yt-dlp progress line:
        //    [download]  42.3% of   50.00MiB at    2.50MiB/s ETA 00:17
        if let Some(parsed) = parse_standard_progress(rest) {
            return parsed;
        }
    }

    ParsedOutput::LogLine(line.to_string())
}

fn parse_percent(raw: &str) -> Option<f64> {
    let cleaned = raw
        .trim()
        .trim_start_matches('~')
        .trim()
        .trim_end_matches('%')
        .trim();
    cleaned.parse::<f64>().ok().map(|v| v.clamp(0.0, 100.0))
}

fn clean_metric(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("NA")
        || trimmed.eq_ignore_ascii_case("N/A")
        || trimmed.eq_ignore_ascii_case("Unknown")
        || trimmed.eq_ignore_ascii_case("Unknown B/s")
        || trimmed.eq_ignore_ascii_case("None")
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_standard_progress(rest: &str) -> Option<ParsedOutput> {
    let pct_idx = rest.find('%')?;
    let pct_str = rest[..pct_idx].trim();
    let percent = parse_percent(pct_str)?;

    let after_pct = &rest[pct_idx + 1..];
    let size = after_pct
        .split_once(" of ")
        .map(|(_, r)| r.trim())
        .and_then(|r| r.split_whitespace().next())
        .and_then(clean_metric);

    let speed = after_pct
        .split_once(" at ")
        .map(|(_, r)| r.trim())
        .and_then(|r| r.split_whitespace().next())
        .and_then(clean_metric);

    let eta = after_pct
        .split_once(" ETA ")
        .map(|(_, r)| r.trim())
        .and_then(|r| r.split_whitespace().next())
        .and_then(clean_metric);

    Some(ParsedOutput::Progress {
        percent: Some(percent),
        size,
        speed,
        eta,
        title: None,
        phase: Some("Downloading".to_string()),
    })
}
