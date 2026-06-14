use crate::db::{CacheStats, CacheSummary, InstanceInfo};
use crate::merge::MergedResult;
use colored::Colorize;
use std::io::{IsTerminal, Write, stderr};
use std::sync::OnceLock;
use std::time::Instant;

pub fn html_to_text(html: &str) -> String {
    html.replace("<b>", "")
        .replace("</b>", "")
        .replace("<em>", "")
        .replace("</em>", "")
        .replace("<strong>", "")
        .replace("</strong>", "")
        .replace("<span>", "")
        .replace("</span>", "")
        .replace("<p>", "")
        .replace("</p>", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ")
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut end = 0;
    for (i, (idx, _)) in s.char_indices().enumerate() {
        if i >= max_chars {
            return format!("{}...", &s[..end]);
        }
        end = idx;
    }
    s.to_string()
}

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

pub struct Progress {
    is_tty: bool,
    total: usize,
    done: usize,
    results: usize,
    frame: usize,
}

impl Progress {
    pub fn new(total: usize) -> Self {
        let is_tty = stderr().is_terminal();
        if is_tty {
            eprint!("\r{} Querying {} instances...", SPINNER[0], total);
            stderr().flush().ok();
        }
        Progress { is_tty, total, done: 0, results: 0, frame: 0 }
    }

    pub fn tick(&mut self, success: bool, result_count: usize) {
        self.done += 1;
        if success {
            self.results += result_count;
        }
        self.frame += 1;
        if self.is_tty {
            let ch = SPINNER[self.frame % SPINNER.len()];
            eprint!("\r{} [{}/{}] {} results collected...   ", ch, self.done, self.total, self.results);
            stderr().flush().ok();
        }
    }

    pub fn finish(&self) {
        if self.is_tty {
            eprint!("\r{}\r", " ".repeat(60));
            stderr().flush().ok();
        }
    }
}

pub fn print_results(results: &[MergedResult], limit: usize) {
    if results.is_empty() {
        println!("{}", "No results found.".yellow());
        return;
    }

    println!();
    for (i, r) in results.iter().take(limit).enumerate() {
        println!(
            "{} {}",
            format!("{}.", i + 1).dimmed(),
            r.title.bold()
        );
        println!("  {}", r.url.blue().underline());
        if !r.content.is_empty() {
            let snippet = html_to_text(&r.content);
            let display = truncate(&snippet, 200);
            println!("  {}", display.dimmed());
        }
        let mut meta = Vec::new();
        if r.source_count > 1 {
            meta.push(format!("{} sources", r.source_count));
        }
        if !r.engines.is_empty() {
            meta.push(r.engines.join(", "));
        }
        if !meta.is_empty() {
            println!("  {}", format!("[{}]", meta.join(" | ")).dimmed());
        }
        println!();
    }
}

pub fn print_results_with_label(results: &[MergedResult], limit: usize, label: &str) {
    eprintln!("{}", format!("({})", label).dimmed());
    print_results(results, limit);
}

pub fn print_json(results: &[MergedResult]) {
    println!("{}", serde_json::to_string_pretty(results).unwrap());
}

pub fn print_instance_list(instances: &[InstanceInfo]) {
    if instances.is_empty() {
        println!("{}", "No instances in registry. Run `searx discover` to find some.".yellow());
        return;
    }

    println!(
        "{:<45} {:>5} {:>5} {:>8}  {}",
        "INSTANCE".bold(),
        "OK".green().bold(),
        "FAIL".red().bold(),
        "LATENCY".bold(),
        "LAST ERROR".bold(),
    );
    println!("{}", "─".repeat(90).dimmed());

    for inst in instances {
        let latency = inst.avg_latency_ms
            .map(|ms| format!("{ms}ms"))
            .unwrap_or_else(|| "—".into());
        let raw_error = inst.last_error.as_deref().unwrap_or("—");
        let error = raw_error
            .strip_prefix(&inst.url)
            .and_then(|s| s.strip_prefix(": "))
            .unwrap_or(raw_error);
        let error_display = truncate(error, 25);

        println!(
            "{:<45} {:>5} {:>5} {:>8}  {}",
            inst.url,
            inst.success_count.to_string().green(),
            inst.failure_count.to_string().red(),
            latency,
            error_display.dimmed(),
        );
    }
}

pub fn print_cache_list(entries: &[CacheSummary], stats: &CacheStats) {
    if entries.is_empty() {
        println!("{}", "Cache is empty.".yellow());
        return;
    }

    println!(
        "{} — {} entries, {}",
        "Result Cache".bold(),
        stats.entry_count,
        format_bytes(stats.db_size_bytes),
    );
    println!();

    println!(
        "{:<40} {:<12} {:>4} {:>7} {:>8}",
        "QUERY".bold(),
        "CATEGORIES".bold(),
        "PAGE".bold(),
        "RESULTS".bold(),
        "AGE".bold(),
    );
    println!("{}", "─".repeat(75).dimmed());

    for e in entries {
        let query_display = truncate(&e.query, 38);
        println!(
            "{:<40} {:<12} {:>4} {:>7} {:>8}",
            query_display,
            e.categories,
            e.page,
            e.result_count,
            format_duration(e.age_secs),
        );
    }
}

pub fn format_duration(secs: i64) -> String {
    if secs < 0 {
        "0s".to_string()
    } else if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86400)
    }
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1}MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

static VERBOSE_START: OnceLock<Instant> = OnceLock::new();

pub fn verbose(msg: &str) {
    let start = VERBOSE_START.get_or_init(Instant::now);
    let elapsed = start.elapsed().as_millis();
    eprintln!("{} {}", format!("[+{elapsed}ms]").dimmed(), msg);
}
