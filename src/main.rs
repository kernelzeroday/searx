mod client;
mod db;
mod discover;
mod display;
mod merge;

use clap::{Parser, Subcommand};
use colored::Colorize;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "searx", about = "Query public SearXNG instances from the terminal")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    query: Vec<String>,

    #[arg(short, long, default_value_t = 25)]
    number: usize,

    #[arg(short, long, default_value_t = 1)]
    page: u32,

    #[arg(short, long, help = "Pin a specific instance URL")]
    instance: Option<String>,

    #[arg(short, long, default_value = "general",
          help = "Categories: general, images, news, science, files, music, videos, it, social media")]
    categories: String,

    #[arg(short = 'N', long, default_value_t = 5, help = "Number of instances to query concurrently")]
    fanout: usize,

    #[arg(short, long, help = "Verbose debug output")]
    verbose: bool,

    #[arg(long, help = "Skip result cache")]
    no_cache: bool,

    #[arg(short, long, help = "Output as JSON (for piping to jq, scripts, etc.)")]
    json: bool,

    #[arg(long, default_value_t = 60, help = "Seconds before cached results are considered stale")]
    fresh_ttl: i64,

    #[arg(long, default_value_t = 600, help = "Seconds before cached results expire entirely")]
    stale_ttl: i64,

    #[arg(long, default_value_t = 500, help = "Milliseconds to wait for network before returning stale cache")]
    race_timeout: u64,
}

#[derive(Subcommand)]
enum Command {
    /// Discover and validate SearXNG instances
    Discover {
        #[arg(long, help = "Probe a single URL")]
        url: Option<String>,
        #[arg(long, help = "Probe URLs from a file (one per line)")]
        file: Option<PathBuf>,
    },
    /// List known instances with health data
    List,
    /// Show aggregate search statistics
    Stats,
    /// Clean up expired cache and old logs, then VACUUM
    Cleanup,
    /// View and manage the result cache
    Cache {
        #[command(subcommand)]
        action: Option<CacheAction>,
    },
}

#[derive(Subcommand)]
enum CacheAction {
    /// Clear cached results
    Clear {
        /// Clear only results matching this exact query string
        query: Option<String>,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let db = db::Db::open();
    let http = client::build_client();

    match cli.command {
        Some(Command::Discover { url, file }) => {
            discover::discover(
                &http,
                &db,
                url.as_deref(),
                file.as_deref(),
                cli.verbose,
            )
            .await;
        }

        Some(Command::List) => {
            let instances = db.all_instances();
            display::print_instance_list(&instances);
        }

        Some(Command::Stats) => {
            let s = db.stats();
            let cs = db.cache_stats();
            println!("{}", "Search Statistics".bold());
            println!("  Total searches:     {}", s.total_searches);
            println!("  Total results:      {}", s.total_results);
            println!("  Instance queries:   {}", s.total_instance_queries);
            println!("  Cache hits:         {} (fresh: {}, stale: {})",
                s.total_cache_hits,
                s.total_cache_hits.saturating_sub(s.total_stale_hits),
                s.total_stale_hits,
            );
            if s.total_searches > 0 {
                let hit_rate = (s.total_cache_hits as f64 / s.total_searches as f64) * 100.0;
                println!("  Cache hit rate:     {:.1}%", hit_rate);
            }
            println!();
            println!("{}", "Cache".bold());
            println!("  Entries:            {}", cs.entry_count);
            println!("  Cached results:     {}", cs.total_results);
            println!("  Database size:      {}", display::format_bytes(cs.db_size_bytes));
            if let (Some(oldest), Some(newest)) = (cs.oldest_entry_secs, cs.newest_entry_secs) {
                println!("  Oldest entry:       {} ago", display::format_duration(oldest));
                println!("  Newest entry:       {} ago", display::format_duration(newest));
            }
        }

        Some(Command::Cleanup) => {
            db.cleanup();
            db.vacuum();
            println!("{} cache expired, logs pruned, database vacuumed", "Done.".green().bold());
        }

        Some(Command::Cache { action }) => {
            match action {
                None => {
                    let entries = db.cache_list();
                    let stats = db.cache_stats();
                    display::print_cache_list(&entries, &stats);
                }
                Some(CacheAction::Clear { query }) => {
                    let deleted = match query {
                        Some(q) => db.cache_clear_query(&q),
                        None => db.cache_clear_all(),
                    };
                    println!("{} cleared {} cache entries", "Done.".green().bold(), deleted);
                }
            }
        }

        None => {
            if cli.query.is_empty() {
                eprintln!("{}: provide a search query", "error".red().bold());
                eprintln!("  searx <query>          search the web");
                eprintln!("  searx discover         find SearXNG instances");
                eprintln!("  searx list             show known instances");
                eprintln!("  searx stats            show search statistics");
                eprintln!("  searx cache            view cached results");
                eprintln!("  searx --help           full usage");
                std::process::exit(1);
            }

            let query = cli.query.join(" ");
            if query.trim().is_empty() {
                eprintln!("{}: provide a non-empty search query", "error".red().bold());
                std::process::exit(1);
            }
            let policy = merge::CachePolicy {
                fresh_secs: cli.fresh_ttl,
                stale_secs: cli.stale_ttl,
                race_ms: cli.race_timeout,
            };

            if let Some(ref inst) = cli.instance {
                match client::query_instance(&http, inst, &query, cli.page, &cli.categories).await {
                    Ok(ir) => {
                        db.record_success(inst, ir.latency_ms);
                        let merged: Vec<merge::MergedResult> = ir.response.results
                            .into_iter()
                            .map(|r| merge::MergedResult {
                                title: r.title,
                                url: r.url,
                                content: r.content,
                                engines: if !r.engines.is_empty() {
                                    r.engines
                                } else if !r.engine.is_empty() {
                                    vec![r.engine]
                                } else {
                                    vec![]
                                },
                                source_count: 1,
                                score: 0.0,
                            })
                            .collect();
                        if cli.json {
                            display::print_json(&merged);
                        } else {
                            eprintln!("{}", format!("via {} ({}ms)", inst, ir.latency_ms).dimmed());
                            display::print_results(&merged, cli.number);
                        }
                    }
                    Err(e) => {
                        eprintln!("{}: {e}", "error".red().bold());
                        std::process::exit(1);
                    }
                }
                return;
            }

            let output = merge::search(
                &http,
                &db,
                &query,
                cli.page,
                &cli.categories,
                cli.fanout,
                cli.verbose,
                cli.no_cache,
                &policy,
            )
            .await;

            if cli.json {
                display::print_json(&output.results);
            } else {
                match output.source {
                    merge::ResultSource::CacheFresh => {
                        display::print_results_with_label(&output.results, cli.number, "cached");
                    }
                    merge::ResultSource::CacheStaleTimeout => {
                        display::print_results_with_label(&output.results, cli.number, "stale cache — network slow");
                    }
                    merge::ResultSource::NetworkWithCache | merge::ResultSource::NetworkOnly => {
                        display::print_results(&output.results, cli.number);
                    }
                }
            }
        }
    }
}
