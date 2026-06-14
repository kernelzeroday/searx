use serde::Deserialize;
use std::fmt;
use std::time::{Duration, Instant};

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

pub fn build_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent(USER_AGENT)
        .build()
        .expect("failed to build HTTP client")
}

#[derive(Debug, Deserialize)]
pub struct SearchResponse {
    pub results: Vec<SearchResult>,
    #[serde(default)]
    pub number_of_results: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub engines: Vec<String>,
    #[serde(default)]
    pub positions: Vec<u32>,
    #[serde(default, alias = "publishedDate")]
    pub published_date: Option<String>,
}

pub struct InstanceResult {
    pub instance_url: String,
    pub response: SearchResponse,
    pub latency_ms: u64,
}

#[derive(Debug)]
pub enum QueryError {
    Http(u16, String),
    Network(String),
    Parse(String),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            QueryError::Http(code, url) => write!(f, "{url}: HTTP {code}"),
            QueryError::Network(msg) => write!(f, "{msg}"),
            QueryError::Parse(msg) => write!(f, "{msg}"),
        }
    }
}

pub async fn query_instance(
    client: &reqwest::Client,
    base_url: &str,
    query: &str,
    page: u32,
    categories: &str,
) -> Result<InstanceResult, QueryError> {
    let url = format!("{}/search", base_url.trim_end_matches('/'));
    let start = Instant::now();

    let resp = client
        .get(&url)
        .query(&[
            ("q", query),
            ("format", "json"),
            ("pageno", &page.to_string()),
            ("categories", categories),
        ])
        .send()
        .await
        .map_err(|e| QueryError::Network(format!("{base_url}: {e}")))?;

    let status = resp.status().as_u16();
    if !resp.status().is_success() {
        return Err(QueryError::Http(status, base_url.to_string()));
    }

    let response: SearchResponse = resp
        .json()
        .await
        .map_err(|e| QueryError::Parse(format!("{base_url}: {e}")))?;

    let latency_ms = start.elapsed().as_millis() as u64;

    Ok(InstanceResult {
        instance_url: base_url.to_string(),
        response,
        latency_ms,
    })
}
