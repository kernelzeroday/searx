use crate::db::InstanceInfo;
use crate::merge::MergedResult;
use colored::Colorize;
use std::io::{IsTerminal, Write, stderr};

pub fn html_to_text(html: &str) -> String {
    html.replace("<b>", "")
        .replace("</b>", "")
        .replace("<em>", "")
        .replace("</em>", "")
        .replace("<strong>", "")
        .replace("</strong>", "")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("<br>", " ")
        .replace("<br/>", " ")
        .replace("<br />", " ")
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
            let truncated = if snippet.len() > 200 {
                format!("{}...", &snippet[..200])
            } else {
                snippet
            };
            println!("  {}", truncated.dimmed());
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

pub fn print_results_cached(results: &[MergedResult], limit: usize) {
    eprintln!("{}", "(cached)".dimmed());
    print_results(results, limit);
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
        let error = inst.last_error.as_deref().unwrap_or("—");
        let error_display = if error.len() > 25 {
            format!("{}...", &error[..25])
        } else {
            error.to_string()
        };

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

use std::sync::OnceLock;
use std::time::Instant;

static VERBOSE_START: OnceLock<Instant> = OnceLock::new();

pub fn verbose(msg: &str) {
    let start = VERBOSE_START.get_or_init(Instant::now);
    let elapsed = start.elapsed().as_millis();
    eprintln!("{} {}", format!("[+{elapsed}ms]").dimmed(), msg);
}
