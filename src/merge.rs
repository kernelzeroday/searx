use crate::client::{self, QueryError};
use crate::db::Db;
use crate::display;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;
use tokio::task::JoinSet;
use url::Url;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergedResult {
    pub title: String,
    pub url: String,
    pub content: String,
    pub engines: Vec<String>,
    pub source_count: usize,
    pub score: f64,
}

pub struct SearchOutput {
    pub results: Vec<MergedResult>,
    pub source: ResultSource,
}

pub enum ResultSource {
    CacheFresh,
    CacheStaleTimeout,
    NetworkWithCache,
    NetworkOnly,
}

pub struct CachePolicy {
    pub fresh_secs: i64,
    pub stale_secs: i64,
    pub race_ms: u64,
}

impl Default for CachePolicy {
    fn default() -> Self {
        CachePolicy { fresh_secs: 60, stale_secs: 600, race_ms: 500 }
    }
}

fn normalize_url(raw: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw) else {
        return raw.to_lowercase();
    };

    if let Some(host) = parsed.host_str() {
        let clean_host = host.strip_prefix("www.").unwrap_or(host).to_string();
        parsed.set_host(Some(&clean_host)).ok();
    }

    let path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(if path.is_empty() { "/" } else { &path });

    let filtered_params: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !k.starts_with("utm_") && k.as_ref() != "ref" && k.as_ref() != "fbclid")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    if filtered_params.is_empty() {
        parsed.set_query(None);
    } else {
        let qs: Vec<String> = filtered_params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        parsed.set_query(Some(&qs.join("&")));
    }

    parsed.set_fragment(None);
    parsed.to_string().to_lowercase()
}

pub async fn search(
    client: &reqwest::Client,
    db: &Db,
    query: &str,
    page: u32,
    categories: &str,
    fanout: usize,
    verbose: bool,
    no_cache: bool,
    policy: &CachePolicy,
) -> SearchOutput {
    let cached = if !no_cache { db.cache_load(query, categories, page) } else { None };

    match &cached {
        Some(entry) if entry.age_secs < policy.fresh_secs => {
            db.bump_stats(1, 0, 0, 1, 0);
            if verbose {
                display::verbose(&format!(
                    "tier 1 (fresh cache, {}s old) for \"{query}\"",
                    entry.age_secs
                ));
                db.log("info", &format!("cache fresh: {query}"));
            }
            return SearchOutput {
                results: entry.results.clone(),
                source: ResultSource::CacheFresh,
            };
        }

        Some(entry) if entry.age_secs < policy.stale_secs => {
            if verbose {
                display::verbose(&format!(
                    "tier 2 (stale cache, {}s old) — racing network vs {}ms timeout",
                    entry.age_secs, policy.race_ms
                ));
            }

            let network_fut = do_network_fetch(client, db, query, page, categories, fanout, verbose);

            match tokio::time::timeout(Duration::from_millis(policy.race_ms), network_fut).await {
                Ok(net) => {
                    if verbose {
                        display::verbose("network won the race — merging with cache");
                    }
                    let merged = merge_cached_into_fresh(&net.results, &entry.results);
                    db.cache_put(query, categories, page, &merged);
                    db.bump_stats(1, merged.len() as u64, net.queries, 0, 0);
                    SearchOutput { results: merged, source: ResultSource::NetworkWithCache }
                }
                Err(_) => {
                    if verbose {
                        display::verbose("network too slow — returning stale cache");
                    }
                    db.bump_stats(1, 0, 0, 1, 1);
                    SearchOutput {
                        results: entry.results.clone(),
                        source: ResultSource::CacheStaleTimeout,
                    }
                }
            }
        }

        _ => {
            if verbose {
                let reason = if cached.is_some() { "expired cache" } else { "cache miss" };
                display::verbose(&format!("tier 3 ({reason}) — full network fetch"));
            }

            let net = do_network_fetch(client, db, query, page, categories, fanout, verbose).await;
            if !net.results.is_empty() {
                db.cache_put(query, categories, page, &net.results);
            }
            db.bump_stats(1, net.results.len() as u64, net.queries, 0, 0);
            SearchOutput { results: net.results, source: ResultSource::NetworkOnly }
        }
    }
}

struct NetworkOutput {
    results: Vec<MergedResult>,
    queries: u64,
}

async fn do_network_fetch(
    client: &reqwest::Client,
    db: &Db,
    query: &str,
    page: u32,
    categories: &str,
    fanout: usize,
    verbose: bool,
) -> NetworkOutput {
    let instances = db.pick_instances(fanout);
    if instances.is_empty() {
        if verbose {
            display::verbose("no instances available");
        }
        return NetworkOutput { results: Vec::new(), queries: 0 };
    }

    if verbose {
        display::verbose(&format!("querying {} instances: {}", instances.len(), instances.join(", ")));
    }

    let mut set = JoinSet::new();
    for inst in &instances {
        let c = client.clone();
        let q = query.to_string();
        let cat = categories.to_string();
        let url = inst.clone();
        set.spawn(async move {
            let result = client::query_instance(&c, &url, &q, page, &cat).await;
            (url, result)
        });
    }

    let mut all_results: Vec<(String, Vec<client::SearchResult>)> = Vec::new();
    let mut progress = display::Progress::new(instances.len());
    let mut successes = 0u32;
    let mut total_queries = 0u64;

    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(6);

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            if verbose {
                display::verbose("deadline reached, proceeding with collected results");
            }
            break;
        }

        match tokio::time::timeout(remaining, set.join_next()).await {
            Ok(Some(Ok((url, result)))) => {
                total_queries += 1;
                match result {
                    Ok(ir) => {
                        let count = ir.response.results.len();
                        db.record_success(&url, ir.latency_ms);
                        if verbose {
                            display::verbose(&format!(
                                "{url}: {} results in {}ms", count, ir.latency_ms
                            ));
                            db.log("debug", &format!("{url}: {count} results, {ms}ms", ms = ir.latency_ms));
                        }
                        progress.tick(true, count);
                        all_results.push((url, ir.response.results));
                        successes += 1;
                        if successes >= 3 {
                            if verbose {
                                display::verbose("3 successful responses, proceeding");
                            }
                            break;
                        }
                    }
                    Err(e) => {
                        let err_str = e.to_string();
                        db.record_failure(&url, &err_str);
                        if matches!(e, QueryError::Http(403, _)) {
                            db.mark_no_json_api(&url);
                        }
                        if verbose {
                            display::verbose(&err_str);
                            db.log("warn", &err_str);
                        }
                        progress.tick(false, 0);
                    }
                }
            }
            Ok(Some(Err(_join_err))) => {
                progress.tick(false, 0);
            }
            Ok(None) => break,
            Err(_timeout) => {
                if verbose {
                    display::verbose("deadline reached");
                }
                break;
            }
        }
    }

    set.abort_all();
    progress.finish();

    let results = dedup_and_rank(all_results, verbose, db);
    NetworkOutput { results, queries: total_queries }
}

fn merge_cached_into_fresh(fresh: &[MergedResult], cached: &[MergedResult]) -> Vec<MergedResult> {
    let mut result_map: HashMap<String, MergedResult> = HashMap::new();

    for r in fresh {
        let key = normalize_url(&r.url);
        result_map.insert(key, r.clone());
    }

    for r in cached {
        let key = normalize_url(&r.url);
        if let Some(existing) = result_map.get_mut(&key) {
            existing.score += 2.0;
            for e in &r.engines {
                if !existing.engines.contains(e) {
                    existing.engines.push(e.clone());
                }
            }
        } else {
            let mut bonus = r.clone();
            bonus.score *= 0.5;
            result_map.insert(key, bonus);
        }
    }

    let mut results: Vec<MergedResult> = result_map.into_values().collect();
    results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
    results
}

fn dedup_and_rank(
    instance_results: Vec<(String, Vec<client::SearchResult>)>,
    verbose: bool,
    db: &Db,
) -> Vec<MergedResult> {
    let mut by_url: HashMap<String, MergedEntry> = HashMap::new();
    let total_raw: usize = instance_results.iter().map(|(_, r)| r.len()).sum();

    for (_instance, results) in &instance_results {
        for (pos, r) in results.iter().enumerate() {
            let key = normalize_url(&r.url);
            let entry = by_url.entry(key).or_insert_with(|| MergedEntry {
                title: r.title.clone(),
                url: r.url.clone(),
                content: r.content.clone(),
                engines: Vec::new(),
                source_count: 0,
                positions: Vec::new(),
            });

            entry.source_count += 1;
            entry.positions.push(pos as f64);

            if r.content.len() > entry.content.len() {
                entry.content = r.content.clone();
            }
            if r.title.len() > entry.title.len() {
                entry.title = r.title.clone();
            }

            let engine_names = if !r.engines.is_empty() {
                r.engines.clone()
            } else if !r.engine.is_empty() {
                vec![r.engine.clone()]
            } else {
                vec![]
            };
            for e in engine_names {
                if !entry.engines.contains(&e) {
                    entry.engines.push(e);
                }
            }
        }
    }

    let mut results: Vec<MergedResult> = by_url
        .into_values()
        .map(|e| {
            let avg_pos = e.positions.iter().sum::<f64>() / e.positions.len() as f64;
            let engine_diversity = e.engines.len() as f64;
            let score = (e.source_count as f64) * 10.0
                + engine_diversity * 3.0
                + (20.0 - avg_pos).max(0.0);
            MergedResult {
                title: e.title,
                url: e.url,
                content: e.content,
                engines: e.engines,
                source_count: e.source_count,
                score,
            }
        })
        .collect();

    results.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());

    if verbose {
        let deduped = results.len();
        display::verbose(&format!("dedup: {total_raw} raw -> {deduped} unique results"));
        db.log("info", &format!("dedup: {total_raw} -> {deduped}"));
    }

    results
}

struct MergedEntry {
    title: String,
    url: String,
    content: String,
    engines: Vec<String>,
    source_count: usize,
    positions: Vec<f64>,
}
