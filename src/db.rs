use crate::merge::MergedResult;
use rusqlite::{Connection, params};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const FALLBACK_INSTANCES: &[&str] = &[
    "https://search.easy-dad.de",
    "https://exil.es",
    "https://searxng.cchaillard.fr",
    "https://search.gielissen.org",
    "https://busqueda.soportesv.com",
    "https://searx.orbitgw.com",
    "https://eryun.top",
    "https://paulbot.duckdns.org",
    "https://prime79.duckdns.org",
    "https://priv.au",
    "https://search.sudonym.net",
    "https://searx.jordangong.com",
    "https://searx.grimr.net",
    "https://search.cclaudel.fr",
    "https://search.server.lgbt",
    "https://datadrive.sard.ca",
    "https://kvant.cloud",
];

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn db_path() -> PathBuf {
    let home = std::env::var("HOME").expect("HOME not set");
    let dir = PathBuf::from(home).join(".config").join("searx");
    std::fs::create_dir_all(&dir).expect("failed to create ~/.config/searx");
    dir.join("searx.db")
}

pub struct Db {
    conn: Connection,
}

#[derive(Debug)]
pub struct InstanceInfo {
    pub url: String,
    pub success_count: u32,
    pub failure_count: u32,
    pub avg_latency_ms: Option<u64>,
    pub last_success: Option<i64>,
    pub last_failure: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Default)]
pub struct Stats {
    pub total_searches: u64,
    pub total_results: u64,
    pub total_instance_queries: u64,
    pub total_cache_hits: u64,
}

impl Db {
    pub fn open() -> Self {
        let path = db_path();
        let conn = Connection::open(&path).expect("failed to open database");

        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA busy_timeout=5000;"
        ).expect("failed to set pragmas");

        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS instances (
                url TEXT PRIMARY KEY,
                last_success INTEGER,
                last_failure INTEGER,
                last_error TEXT,
                success_count INTEGER DEFAULT 0,
                failure_count INTEGER DEFAULT 0,
                avg_latency_ms INTEGER,
                json_api INTEGER DEFAULT 1
            );

            CREATE TABLE IF NOT EXISTS cache (
                query TEXT NOT NULL,
                categories TEXT NOT NULL,
                page INTEGER NOT NULL,
                results_json TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (query, categories, page)
            );

            CREATE TABLE IF NOT EXISTS stats (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                total_searches INTEGER DEFAULT 0,
                total_results INTEGER DEFAULT 0,
                total_instance_queries INTEGER DEFAULT 0,
                total_cache_hits INTEGER DEFAULT 0
            );
            INSERT OR IGNORE INTO stats (id) VALUES (1);

            CREATE TABLE IF NOT EXISTS log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp INTEGER NOT NULL,
                level TEXT NOT NULL,
                message TEXT NOT NULL
            );"
        ).expect("failed to create schema");

        let db = Db { conn };
        db.seed_fallback();
        db.maybe_cleanup();
        db
    }

    fn seed_fallback(&self) {
        let count: i64 = self.conn
            .query_row("SELECT COUNT(*) FROM instances", [], |r| r.get(0))
            .unwrap_or(0);

        if count == 0 {
            let mut stmt = self.conn
                .prepare("INSERT OR IGNORE INTO instances (url) VALUES (?1)")
                .unwrap();
            for url in FALLBACK_INSTANCES {
                stmt.execute(params![url]).ok();
            }
        }
    }

    fn maybe_cleanup(&self) {
        let n: i64 = self.conn
            .query_row("SELECT total_searches FROM stats WHERE id = 1", [], |r| r.get(0))
            .unwrap_or(0);
        if n % 10 == 0 {
            self.cleanup();
        }
    }

    pub fn cleanup(&self) {
        let cutoff = now() - 3600;
        self.conn.execute("DELETE FROM cache WHERE created_at < ?1", params![cutoff]).ok();
        self.conn.execute(
            "DELETE FROM log WHERE id <= (SELECT MAX(id) - 1000 FROM log)", []
        ).ok();
    }

    pub fn pick_instances(&self, n: usize) -> Vec<String> {
        let mut stmt = self.conn
            .prepare(
                "SELECT url, success_count, failure_count, avg_latency_ms, last_failure
                 FROM instances WHERE json_api = 1"
            )
            .unwrap();

        let mut scored: Vec<(String, f64)> = stmt
            .query_map([], |row| {
                let url: String = row.get(0)?;
                let succ: f64 = row.get::<_, i64>(1)? as f64;
                let fail: f64 = row.get::<_, i64>(2)? as f64;
                let latency: f64 = row.get::<_, Option<i64>>(3)?.unwrap_or(500) as f64;
                let last_fail: Option<i64> = row.get(4)?;

                let total = succ + fail;
                let ratio = if total > 0.0 { succ / total } else { 0.5 };
                let recency_penalty = match last_fail {
                    Some(ts) => {
                        let age = (now() - ts) as f64;
                        if age < 300.0 { 20.0 } else { 0.0 }
                    }
                    None => 0.0,
                };
                let jitter = rand::random::<f64>() * 10.0;
                let score = ratio * 100.0 - latency / 50.0 - recency_penalty + jitter;

                Ok((url, score))
            })
            .unwrap()
            .filter_map(|r| r.ok())
            .collect();

        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        scored.into_iter().take(n).map(|(url, _)| url).collect()
    }

    pub fn record_success(&self, url: &str, latency_ms: u64) {
        self.conn.execute(
            "UPDATE instances SET
                last_success = ?2,
                success_count = success_count + 1,
                avg_latency_ms = CASE
                    WHEN avg_latency_ms IS NULL THEN ?3
                    ELSE (avg_latency_ms * 3 + ?3) / 4
                END
             WHERE url = ?1",
            params![url, now(), latency_ms as i64],
        ).ok();
    }

    pub fn record_failure(&self, url: &str, error: &str) {
        self.conn.execute(
            "UPDATE instances SET
                last_failure = ?2,
                last_error = ?3,
                failure_count = failure_count + 1
             WHERE url = ?1",
            params![url, now(), error],
        ).ok();
    }

    pub fn mark_no_json_api(&self, url: &str) {
        self.conn.execute(
            "UPDATE instances SET json_api = 0 WHERE url = ?1",
            params![url],
        ).ok();
    }

    pub fn cache_get(&self, query: &str, categories: &str, page: u32, max_age_secs: i64) -> Option<Vec<MergedResult>> {
        let cutoff = now() - max_age_secs;
        let json: String = self.conn.query_row(
            "SELECT results_json FROM cache
             WHERE query = ?1 AND categories = ?2 AND page = ?3 AND created_at > ?4",
            params![query, categories, page as i64, cutoff],
            |row| row.get(0),
        ).ok()?;
        serde_json::from_str(&json).ok()
    }

    pub fn cache_put(&self, query: &str, categories: &str, page: u32, results: &[MergedResult]) {
        let json = serde_json::to_string(results).unwrap();
        self.conn.execute(
            "INSERT OR REPLACE INTO cache (query, categories, page, results_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![query, categories, page as i64, json, now()],
        ).ok();
    }

    pub fn bump_stats(&self, searches: u64, results: u64, queries: u64, cache_hits: u64) {
        self.conn.execute(
            "UPDATE stats SET
                total_searches = total_searches + ?1,
                total_results = total_results + ?2,
                total_instance_queries = total_instance_queries + ?3,
                total_cache_hits = total_cache_hits + ?4
             WHERE id = 1",
            params![searches as i64, results as i64, queries as i64, cache_hits as i64],
        ).ok();
    }

    pub fn stats(&self) -> Stats {
        self.conn.query_row(
            "SELECT total_searches, total_results, total_instance_queries, total_cache_hits
             FROM stats WHERE id = 1",
            [],
            |row| Ok(Stats {
                total_searches: row.get::<_, i64>(0)? as u64,
                total_results: row.get::<_, i64>(1)? as u64,
                total_instance_queries: row.get::<_, i64>(2)? as u64,
                total_cache_hits: row.get::<_, i64>(3)? as u64,
            }),
        ).unwrap_or_default()
    }

    pub fn log(&self, level: &str, message: &str) {
        self.conn.execute(
            "INSERT INTO log (timestamp, level, message) VALUES (?1, ?2, ?3)",
            params![now(), level, message],
        ).ok();
    }

    pub fn all_instances(&self) -> Vec<InstanceInfo> {
        let mut stmt = self.conn
            .prepare(
                "SELECT url, success_count, failure_count, avg_latency_ms,
                        last_success, last_failure, last_error
                 FROM instances ORDER BY success_count DESC"
            )
            .unwrap();

        stmt.query_map([], |row| {
            Ok(InstanceInfo {
                url: row.get(0)?,
                success_count: row.get::<_, i64>(1)? as u32,
                failure_count: row.get::<_, i64>(2)? as u32,
                avg_latency_ms: row.get::<_, Option<i64>>(3)?.map(|v| v as u64),
                last_success: row.get(4)?,
                last_failure: row.get(5)?,
                last_error: row.get(6)?,
            })
        })
        .unwrap()
        .filter_map(|r| r.ok())
        .collect()
    }

    pub fn add_instance(&self, url: &str) {
        self.conn.execute(
            "INSERT OR IGNORE INTO instances (url) VALUES (?1)",
            params![url],
        ).ok();
    }

    pub fn vacuum(&self) {
        self.conn.execute_batch("VACUUM;").ok();
    }
}
