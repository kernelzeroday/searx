use crate::client;
use crate::db::Db;
use crate::display;
use colored::Colorize;
use serde::Deserialize;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

#[derive(Debug)]
pub struct ProbeResult {
    pub url: String,
    pub ok: bool,
    pub latency_ms: Option<u64>,
    pub error: Option<String>,
    pub result_count: Option<usize>,
}

pub async fn discover(
    client: &reqwest::Client,
    db: &Db,
    url: Option<&str>,
    file: Option<&Path>,
    verbose: bool,
) {
    let urls = if let Some(u) = url {
        vec![u.to_string()]
    } else if let Some(path) = file {
        let content = std::fs::read_to_string(path).expect("failed to read file");
        content.lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect()
    } else {
        if verbose {
            display::verbose("fetching instance list from searx.space...");
        }
        match fetch_searx_space(client).await {
            Ok(urls) => {
                if verbose {
                    display::verbose(&format!("got {} instances from searx.space", urls.len()));
                }
                urls
            }
            Err(e) => {
                eprintln!("{}: {e}", "error".red().bold());
                return;
            }
        }
    };

    if urls.is_empty() {
        println!("{}", "No URLs to probe.".yellow());
        return;
    }

    println!("Probing {} instances...\n", urls.len());

    let sem = Arc::new(Semaphore::new(20));
    let mut set = JoinSet::new();

    for u in urls {
        let c = client.clone();
        let s = sem.clone();
        set.spawn(async move {
            let _permit = s.acquire().await.unwrap();
            probe_instance(&c, &u).await
        });
    }

    let total = set.len();
    let mut results: Vec<ProbeResult> = Vec::new();
    let is_tty = std::io::stderr().is_terminal();
    while let Some(Ok(result)) = set.join_next().await {
        results.push(result);
        if is_tty && total > 1 {
            let ok = results.iter().filter(|r| r.ok).count();
            eprint!("\r[{}/{}] {} working so far...   ", results.len(), total, ok);
            std::io::Write::flush(&mut std::io::stderr()).ok();
        }
    }
    if is_tty && total > 1 {
        eprint!("\r{}\r", " ".repeat(50));
        std::io::Write::flush(&mut std::io::stderr()).ok();
    }

    results.sort_by(|a, b| {
        b.ok.cmp(&a.ok).then_with(|| {
            a.latency_ms.unwrap_or(u64::MAX).cmp(&b.latency_ms.unwrap_or(u64::MAX))
        })
    });

    let ok_count = results.iter().filter(|r| r.ok).count();

    println!(
        "{:<50} {:>7} {:>8}  {}",
        "INSTANCE".bold(),
        "STATUS".bold(),
        "LATENCY".bold(),
        "DETAILS".bold(),
    );
    println!("{}", "─".repeat(90).dimmed());

    for r in &results {
        let status = if r.ok {
            "OK".green().to_string()
        } else {
            "FAIL".red().to_string()
        };
        let latency = r.latency_ms
            .map(|ms| format!("{ms}ms"))
            .unwrap_or_else(|| "—".into());
        let detail = if r.ok {
            format!("{} results", r.result_count.unwrap_or(0))
        } else {
            r.error.clone().unwrap_or_default()
        };
        let detail_truncated = if detail.len() > 30 {
            format!("{}...", &detail[..30])
        } else {
            detail
        };

        println!(
            "{:<50} {:>7} {:>8}  {}",
            r.url,
            status,
            latency,
            detail_truncated.dimmed(),
        );

        if r.ok {
            db.add_instance(&r.url);
            db.record_success(&r.url, r.latency_ms.unwrap_or(0));
        }
    }

    println!(
        "\n{} {ok_count}/{} instances support JSON API",
        "Done.".green().bold(),
        results.len(),
    );
}

async fn probe_instance(client: &reqwest::Client, base_url: &str) -> ProbeResult {
    match client::query_instance(client, base_url, "test", 1, "general").await {
        Ok(ir) => ProbeResult {
            url: base_url.to_string(),
            ok: true,
            latency_ms: Some(ir.latency_ms),
            error: None,
            result_count: Some(ir.response.results.len()),
        },
        Err(e) => ProbeResult {
            url: base_url.to_string(),
            ok: false,
            latency_ms: None,
            error: Some(e.to_string()),
            result_count: None,
        },
    }
}

#[derive(Deserialize)]
struct SearxSpaceResponse {
    instances: HashMap<String, serde_json::Value>,
}

use std::collections::HashMap;

async fn fetch_searx_space(client: &reqwest::Client) -> Result<Vec<String>, String> {
    let resp = client
        .get("https://searx.space/data/instances.json")
        .send()
        .await
        .map_err(|e| format!("failed to fetch searx.space: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("searx.space returned HTTP {}", resp.status()));
    }

    let data: SearxSpaceResponse = resp
        .json()
        .await
        .map_err(|e| format!("failed to parse searx.space response: {e}"))?;

    let urls: Vec<String> = data
        .instances
        .keys()
        .filter(|u| u.starts_with("https://"))
        .cloned()
        .collect();

    Ok(urls)
}
