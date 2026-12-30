use crate::config::{AppConfig, WebSearchConfig};
use crate::state::AppState;
use anyhow::{Context, Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use url::Url;

const MAX_RESULTS_CAP: usize = 20;
const MAX_TIMEOUT_SECS: u64 = 30;
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/133.0.0.0 Safari/537.36";

#[derive(Debug, Deserialize)]
pub struct WebSearchArgs {
    pub query: String,
    pub max_results: Option<usize>,
    #[serde(default)]
    pub allowed_domains: Vec<String>,
    #[serde(default)]
    pub blocked_domains: Vec<String>,
    pub time_range: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug)]
enum HttpSearchOutcome {
    Results(Vec<SearchHit>),
    RateLimited(String),
    CaptchaBlocked(String),
}

pub async fn execute(state: &AppState, raw_args: Value) -> Result<String> {
    let args: WebSearchArgs =
        serde_json::from_value(raw_args).context("invalid builtin__web_search arguments")?;
    let query = args.query.trim();
    if query.chars().count() < 2 {
        bail!("builtin__web_search 'query' must be at least 2 characters long");
    }

    let cfg = state.config.read().web_search.clone();
    let max_results = args
        .max_results
        .unwrap_or(cfg.max_results)
        .clamp(1, MAX_RESULTS_CAP);
    let timeout = Duration::from_secs(cfg.timeout_secs.clamp(5, MAX_TIMEOUT_SECS));
    let time_range = normalize_time_range(args.time_range.as_deref())?;

    let started = Instant::now();
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(4))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(BROWSER_USER_AGENT)
        .build()
        .context("failed building HTTP client for web search")?;

    let effective_query = build_query_with_domain_hints(query, &args.allowed_domains);
    let (provider_used, raw_hits) = run_provider_pipeline(
        &client,
        &cfg,
        query,
        &effective_query,
        max_results,
        time_range,
        timeout,
    )
    .await?;

    let filtered = filter_and_dedupe_hits(
        raw_hits,
        &args.allowed_domains,
        &args.blocked_domains,
        max_results,
    );
    let elapsed_ms = started.elapsed().as_millis();

    if filtered.is_empty() {
        return Ok(format!(
            "No web search results found for \"{query}\" (provider: {provider_used}, {elapsed_ms}ms)."
        ));
    }

    let mut out = format!(
        "Search results for \"{query}\" (provider: {provider_used}, {} result(s), {elapsed_ms}ms):\n\n",
        filtered.len()
    );
    for (i, hit) in filtered.iter().enumerate() {
        out.push_str(&format!("{}. **{}**\n", i + 1, hit.title));
        out.push_str(&format!("   URL: {}\n", hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet));
        }
        out.push('\n');
    }
    out.push_str("Sources:\n");
    for hit in &filtered {
        out.push_str(&format!("- [{}]({})\n", hit.title, hit.url));
    }

    Ok(state
        .spillovers
        .compact_or_spill("ToolSearch:web_search", query, &out, 16_000))
}

fn normalize_time_range(raw: Option<&str>) -> Result<Option<&'static str>> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => Ok(None),
        Some("day" | "d" | "24h") => Ok(Some("day")),
        Some("week" | "w" | "7d") => Ok(Some("week")),
        Some("month" | "m" | "30d") => Ok(Some("month")),
        Some("year" | "y" | "365d") => Ok(Some("year")),
        Some(other) => bail!(
            "invalid time_range '{other}'. Supported values: day, week, month, year"
        ),
    }
}

fn build_query_with_domain_hints(query: &str, allowed_domains: &[String]) -> String {
    if allowed_domains.len() == 1 && !query.to_ascii_lowercase().contains("site:") {
        let dom = normalize_domain(&allowed_domains[0]);
        if !dom.is_empty() {
            return format!("site:{dom} {query}");
        }
    }
    query.to_string()
}

async fn run_provider_pipeline(
    client: &reqwest::Client,
    cfg: &WebSearchConfig,
    raw_query: &str,
    effective_query: &str,
    max_results: usize,
    time_range: Option<&str>,
    timeout: Duration,
) -> Result<(String, Vec<SearchHit>)> {
    let provider = cfg.provider.trim().to_ascii_lowercase();
    let api_key = AppConfig::resolve_secret(cfg.api_key.as_deref());

    match provider.as_str() {
        "searxng" => {
            let base = cfg
                .searxng_url
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .context("[web_search] provider='searxng' requires 'searxng_url' in config.toml")?;
            let hits = search_searxng(client, base, effective_query, max_results, time_range).await?;
            return Ok(("searxng".to_string(), hits));
        }
        "brave" => {
            let key = api_key
                .or_else(|| std::env::var("BRAVE_API_KEY").ok().filter(|s| !s.is_empty()))
                .context("[web_search] provider='brave' requires api_key or BRAVE_API_KEY")?;
            let hits = search_brave(client, &key, effective_query, max_results, time_range).await?;
            return Ok(("brave".to_string(), hits));
        }
        "tavily" => {
            let key = api_key
                .or_else(|| std::env::var("TAVILY_API_KEY").ok().filter(|s| !s.is_empty()))
                .context("[web_search] provider='tavily' requires api_key or TAVILY_API_KEY")?;
            let hits = search_tavily(client, &key, raw_query, max_results, time_range).await?;
            return Ok(("tavily".to_string(), hits));
        }
        "serper" => {
            let key = api_key
                .or_else(|| std::env::var("SERPER_API_KEY").ok().filter(|s| !s.is_empty()))
                .context("[web_search] provider='serper' requires api_key or SERPER_API_KEY")?;
            let hits = search_serper(client, &key, effective_query, max_results, time_range).await?;
            return Ok(("serper".to_string(), hits));
        }
        "auto" => {
            // Prefer explicit configured API/self-hosted provider if present
            if let Some(base) = cfg.searxng_url.as_deref().filter(|s| !s.trim().is_empty())
                && let Ok(hits) =
                    search_searxng(client, base, effective_query, max_results, time_range).await
                && !hits.is_empty()
            {
                return Ok(("searxng".to_string(), hits));
            }
            if let Ok(key) = std::env::var("BRAVE_API_KEY")
                && !key.trim().is_empty()
                && let Ok(hits) =
                    search_brave(client, &key, effective_query, max_results, time_range).await
                && !hits.is_empty()
            {
                return Ok(("brave".to_string(), hits));
            }
            if let Ok(key) = std::env::var("TAVILY_API_KEY")
                && !key.trim().is_empty()
                && let Ok(hits) =
                    search_tavily(client, &key, raw_query, max_results, time_range).await
                && !hits.is_empty()
            {
                return Ok(("tavily".to_string(), hits));
            }
            if let Ok(key) = std::env::var("SERPER_API_KEY")
                && !key.trim().is_empty()
                && let Ok(hits) =
                    search_serper(client, &key, effective_query, max_results, time_range).await
                && !hits.is_empty()
            {
                return Ok(("serper".to_string(), hits));
            }
        }
        "duckduckgo" | "ddg" | "bing" => {}
        other => bail!(
            "unsupported [web_search] provider '{other}'. Use: auto, duckduckgo, bing, searxng, brave, tavily, or serper"
        ),
    }

    // Keyless HTTP primary: DuckDuckGo HTML -> DuckDuckGo Lite -> Bing HTML
    let mut last_block_reason: Option<String> = None;

    if provider != "bing" {
        match search_ddg_html(client, effective_query, time_range).await {
            Ok(HttpSearchOutcome::Results(hits)) if !hits.is_empty() => {
                return Ok(("duckduckgo-html".to_string(), hits));
            }
            Ok(HttpSearchOutcome::RateLimited(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::CaptchaBlocked(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::Results(_)) => {}
            Err(err) => {
                tracing::debug!("duckduckgo-html search failed: {err:#}");
                last_block_reason = Some(format!("DDG HTML error: {err}"));
            }
        }

        match search_ddg_lite(client, effective_query, time_range).await {
            Ok(HttpSearchOutcome::Results(hits)) if !hits.is_empty() => {
                return Ok(("duckduckgo-lite".to_string(), hits));
            }
            Ok(HttpSearchOutcome::RateLimited(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::CaptchaBlocked(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::Results(_)) => {}
            Err(err) => {
                tracing::debug!("duckduckgo-lite search failed: {err:#}");
                last_block_reason = Some(format!("DDG Lite error: {err}"));
            }
        }
    }

    if provider != "duckduckgo" && provider != "ddg" {
        match search_bing_html(client, effective_query, max_results, time_range).await {
            Ok(HttpSearchOutcome::Results(hits)) if !hits.is_empty() => {
                return Ok(("bing-html".to_string(), hits));
            }
            Ok(HttpSearchOutcome::RateLimited(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::CaptchaBlocked(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::Results(_)) => {}
            Err(err) => {
                tracing::debug!("bing-html search failed: {err:#}");
                last_block_reason = Some(format!("Bing HTML error: {err}"));
            }
        }
    }

    // Optional local Chrome / headless Chromium fallback when HTTP search is rate-limited/empty.
    // Respects CAPTCHA gates strictly: never attempts to solve or bypass anti-bot challenges.
    if cfg.chrome_fallback {
        match search_via_local_chrome(cfg, effective_query, time_range, timeout).await {
            Ok(HttpSearchOutcome::Results(hits)) if !hits.is_empty() => {
                return Ok(("chrome-fallback".to_string(), hits));
            }
            Ok(HttpSearchOutcome::CaptchaBlocked(reason)) => {
                bail!(
                    "Web search was blocked by an anti-bot/CAPTCHA gate ({reason}). LACA does not bypass CAPTCHAs. Configure an API/self-hosted provider in config.toml under [web_search] (searxng, brave, tavily, or serper) for reliable searches."
                );
            }
            Ok(HttpSearchOutcome::RateLimited(reason)) => {
                last_block_reason = Some(reason);
            }
            Ok(HttpSearchOutcome::Results(_)) => {}
            Err(err) => {
                tracing::debug!("chrome web search fallback unavailable: {err:#}");
            }
        }
    }

    if let Some(reason) = last_block_reason
        && (reason.to_ascii_lowercase().contains("captcha")
            || reason.to_ascii_lowercase().contains("rate-limit")
            || reason.to_ascii_lowercase().contains("429")
            || reason.to_ascii_lowercase().contains("202"))
    {
        bail!(
            "Keyless web search was rate-limited or gated ({reason}). Try again shortly or configure a search provider in config.toml under [web_search] (searxng, brave, tavily, or serper)."
        );
    }

    Ok(("duckduckgo".to_string(), Vec::new()))
}

fn ddg_df_param(time_range: Option<&str>) -> Option<&'static str> {
    match time_range {
        Some("day") => Some("d"),
        Some("week") => Some("w"),
        Some("month") => Some("m"),
        Some("year") => Some("y"),
        _ => None,
    }
}

async fn search_ddg_html(
    client: &reqwest::Client,
    query: &str,
    time_range: Option<&str>,
) -> Result<HttpSearchOutcome> {
    let mut form = vec![("q", query), ("kl", "us-en")];
    if let Some(df) = ddg_df_param(time_range) {
        form.push(("df", df));
    }
    let resp = client
        .post("https://html.duckduckgo.com/html/")
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Referer", "https://html.duckduckgo.com/")
        .form(&form)
        .send()
        .await?;
    let status = resp.status();
    let html = resp.text().await?;
    if status.as_u16() == 429 || status.as_u16() == 202 || status.as_u16() == 403 {
        if looks_like_captcha_page(&html) {
            return Ok(HttpSearchOutcome::CaptchaBlocked(format!(
                "DuckDuckGo HTML returned HTTP {status} anti-bot challenge"
            )));
        }
        return Ok(HttpSearchOutcome::RateLimited(format!(
            "DuckDuckGo HTML returned HTTP {status}"
        )));
    }
    let hits = parse_ddg_html(&html);
    if !hits.is_empty() {
        return Ok(HttpSearchOutcome::Results(hits));
    }
    if looks_like_captcha_page(&html) {
        return Ok(HttpSearchOutcome::CaptchaBlocked(
            "DuckDuckGo HTML returned an anti-bot challenge".to_string(),
        ));
    }
    Ok(HttpSearchOutcome::Results(hits))
}

async fn search_ddg_lite(
    client: &reqwest::Client,
    query: &str,
    time_range: Option<&str>,
) -> Result<HttpSearchOutcome> {
    let mut form = vec![("q", query), ("kl", "us-en")];
    if let Some(df) = ddg_df_param(time_range) {
        form.push(("df", df));
    }
    let resp = client
        .post("https://lite.duckduckgo.com/lite/")
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Referer", "https://lite.duckduckgo.com/")
        .form(&form)
        .send()
        .await?;
    let status = resp.status();
    let html = resp.text().await?;
    if status.as_u16() == 429 || status.as_u16() == 202 || status.as_u16() == 403 {
        if looks_like_captcha_page(&html) {
            return Ok(HttpSearchOutcome::CaptchaBlocked(format!(
                "DuckDuckGo Lite returned HTTP {status} anti-bot challenge"
            )));
        }
        return Ok(HttpSearchOutcome::RateLimited(format!(
            "DuckDuckGo Lite returned HTTP {status}"
        )));
    }
    let hits = parse_ddg_lite(&html);
    if !hits.is_empty() {
        return Ok(HttpSearchOutcome::Results(hits));
    }
    if looks_like_captcha_page(&html) {
        return Ok(HttpSearchOutcome::CaptchaBlocked(
            "DuckDuckGo Lite returned an anti-bot challenge".to_string(),
        ));
    }
    Ok(HttpSearchOutcome::Results(hits))
}

async fn search_bing_html(
    client: &reqwest::Client,
    query: &str,
    max_results: usize,
    time_range: Option<&str>,
) -> Result<HttpSearchOutcome> {
    let count = max_results.clamp(5, 20);
    let mut req_url = format!(
        "https://www.bing.com/search?q={}&count={count}&setlang=en-US",
        urlencoding::encode(query)
    );
    if let Some(ex1) = match time_range {
        Some("day") => Some("ez1"),
        Some("week") => Some("ez2"),
        Some("month") => Some("ez3"),
        Some("year") => Some("ez5_1"),
        _ => None,
    } {
        req_url.push_str(&format!("&filters=ex1%3a%22{ex1}%22"));
    }
    let resp = client
        .get(&req_url)
        .header("Accept", "text/html,application/xhtml+xml")
        .header("Accept-Language", "en-US,en;q=0.9")
        .send()
        .await?;
    let status = resp.status();
    let html = resp.text().await?;
    if status.as_u16() == 429 || status.as_u16() == 403 {
        if looks_like_captcha_page(&html) {
            return Ok(HttpSearchOutcome::CaptchaBlocked(format!(
                "Bing HTML returned HTTP {status} anti-bot challenge"
            )));
        }
        return Ok(HttpSearchOutcome::RateLimited(format!(
            "Bing HTML returned HTTP {status}"
        )));
    }
    let hits = parse_bing_html(&html);
    if !hits.is_empty() {
        return Ok(HttpSearchOutcome::Results(hits));
    }
    if looks_like_captcha_page(&html) {
        return Ok(HttpSearchOutcome::CaptchaBlocked(
            "Bing HTML returned an anti-bot challenge".to_string(),
        ));
    }
    Ok(HttpSearchOutcome::Results(hits))
}

async fn search_via_local_chrome(
    _cfg: &WebSearchConfig,
    query: &str,
    time_range: Option<&str>,
    timeout: Duration,
) -> Result<HttpSearchOutcome> {
    let Some(chrome_exe) = find_local_chrome_binary() else {
        bail!("no local Chrome/Chromium/Edge binary found for fallback");
    };
    let mut url = format!(
        "https://www.bing.com/search?q={}&setlang=en-US",
        urlencoding::encode(query)
    );
    if let Some(ex1) = match time_range {
        Some("day") => Some("ez1"),
        Some("week") => Some("ez2"),
        Some("month") => Some("ez3"),
        _ => None,
    } {
        url.push_str(&format!("&filters=ex1%3a%22{ex1}%22"));
    }

    let mut cmd = tokio::process::Command::new(&chrome_exe);
    cmd.args([
        "--headless=new",
        "--disable-gpu",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-extensions",
        "--virtual-time-budget=5000",
        "--dump-dom",
        &url,
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let cap = timeout.min(Duration::from_secs(12));
    let out = tokio::time::timeout(cap, cmd.output())
        .await
        .context("local Chrome fallback timed out")?
        .context("failed spawning local Chrome for fallback")?;
    let dom = String::from_utf8_lossy(&out.stdout);
    let hits = parse_bing_html(&dom);
    if !hits.is_empty() {
        return Ok(HttpSearchOutcome::Results(hits));
    }
    let ddg_hits = parse_ddg_html(&dom);
    if !ddg_hits.is_empty() {
        return Ok(HttpSearchOutcome::Results(ddg_hits));
    }
    if looks_like_captcha_page(&dom) {
        return Ok(HttpSearchOutcome::CaptchaBlocked(
            "Chrome fallback page contained a CAPTCHA/anti-bot challenge".to_string(),
        ));
    }
    Ok(HttpSearchOutcome::Results(Vec::new()))
}

fn find_local_chrome_binary() -> Option<PathBuf> {
    #[cfg(windows)]
    let candidates = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    #[cfg(target_os = "macos")]
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ];
    #[cfg(all(unix, not(target_os = "macos")))]
    let candidates = [
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ];

    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(windows)]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join(r"Google\Chrome\Application\chrome.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    for bin in ["google-chrome", "chromium", "chrome", "msedge"] {
        if let Some(p) = crate::lsp::config::find_executable(bin) {
            return Some(p);
        }
    }
    None
}

async fn search_searxng(
    client: &reqwest::Client,
    base_url: &str,
    query: &str,
    max_results: usize,
    time_range: Option<&str>,
) -> Result<Vec<SearchHit>> {
    let base = base_url.trim_end_matches('/');
    let mut req_url = format!("{base}/search?q={}&format=json", urlencoding::encode(query));
    if let Some(tr) = time_range {
        req_url.push_str(&format!("&time_range={tr}"));
    }
    let resp = client.get(&req_url).send().await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("SearXNG returned HTTP {status}");
    }
    let body: Value = resp.json().await?;
    Ok(parse_searxng_json(&body, max_results))
}

async fn search_brave(
    client: &reqwest::Client,
    api_key: &str,
    query: &str,
    max_results: usize,
    time_range: Option<&str>,
) -> Result<Vec<SearchHit>> {
    let mut req_url = format!(
        "https://api.search.brave.com/res/v1/web/search?q={}&count={max_results}",
        urlencoding::encode(query)
    );
    if let Some(freshness) = match time_range {
        Some("day") => Some("pd"),
        Some("week") => Some("pw"),
        Some("month") => Some("pm"),
        Some("year") => Some("py"),
        _ => None,
    } {
        req_url.push_str(&format!("&freshness={freshness}"));
    }
    let resp = client
        .get(&req_url)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", api_key)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("Brave Search API returned HTTP {status}");
    }
    let body: Value = resp.json().await?;
    Ok(parse_brave_json(&body, max_results))
}

async fn search_tavily(
    client: &reqwest::Client,
    api_key: &str,
    query: &str,
    max_results: usize,
    time_range: Option<&str>,
) -> Result<Vec<SearchHit>> {
    let mut payload = json!({
        "api_key": api_key,
        "query": query,
        "max_results": max_results,
        "search_depth": "basic"
    });
    if let Some(tr) = time_range {
        payload["time_range"] = json!(tr);
    }
    let resp = client
        .post("https://api.tavily.com/search")
        .json(&payload)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("Tavily Search API returned HTTP {status}");
    }
    let body: Value = resp.json().await?;
    Ok(parse_tavily_json(&body, max_results))
}

async fn search_serper(
    client: &reqwest::Client,
    api_key: &str,
    query: &str,
    max_results: usize,
    time_range: Option<&str>,
) -> Result<Vec<SearchHit>> {
    let mut payload = json!({
        "q": query,
        "num": max_results
    });
    if let Some(tbs) = match time_range {
        Some("day") => Some("qdr:d"),
        Some("week") => Some("qdr:w"),
        Some("month") => Some("qdr:m"),
        Some("year") => Some("qdr:y"),
        _ => None,
    } {
        payload["tbs"] = json!(tbs);
    }
    let resp = client
        .post("https://google.serper.dev/search")
        .header("X-API-KEY", api_key)
        .json(&payload)
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("Serper Search API returned HTTP {status}");
    }
    let body: Value = resp.json().await?;
    Ok(parse_serper_json(&body, max_results))
}

pub fn looks_like_captcha_page(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.contains("anomaly-modal")
        || lower.contains("g-recaptcha")
        || lower.contains("cf-turnstile")
        || lower.contains("hcaptcha")
        || lower.contains("please verify you are human")
        || lower.contains("bots use duckduckgo too")
        || lower.contains("unfortunately, bots use duckduckgo")
}

pub fn parse_ddg_html(html: &str) -> Vec<SearchHit> {
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static SNIPPET_RE: OnceLock<Regex> = OnceLock::new();
    let link_re = LINK_RE.get_or_init(|| {
        Regex::new(r#"(?is)<a[^>]*class="[^"]*result__a[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#)
            .unwrap()
    });
    let snippet_re = SNIPPET_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<(?:a|div|span)[^>]*class="[^"]*result__snippet[^"]*"[^>]*>(.*?)</(?:a|div|span)>"#,
        )
        .unwrap()
    });

    let link_matches: Vec<_> = link_re.captures_iter(html).collect();
    let mut hits = Vec::with_capacity(link_matches.len());

    for (idx, cap) in link_matches.iter().enumerate() {
        let raw_href = decode_html_entities(&cap[1]);
        let Some(clean_url) = unwrap_ddg_url(&raw_href) else {
            continue;
        };
        let title = collapse_ws(&strip_html_tags(&decode_html_entities(&cap[2])));
        if title.is_empty() {
            continue;
        }
        let start = cap.get(0).map(|m| m.end()).unwrap_or(0);
        let end = link_matches
            .get(idx + 1)
            .and_then(|next| next.get(0))
            .map(|m| m.start())
            .unwrap_or(html.len())
            .min(start.saturating_add(4096));
        let window = &html[start..end];
        let snippet = snippet_re
            .captures(window)
            .map(|sc| collapse_ws(&strip_html_tags(&decode_html_entities(&sc[1]))))
            .unwrap_or_default();

        hits.push(SearchHit {
            title,
            url: clean_url,
            snippet,
        });
    }
    hits
}

pub fn parse_ddg_lite(html: &str) -> Vec<SearchHit> {
    static LINK_RE: OnceLock<Regex> = OnceLock::new();
    static SNIPPET_RE: OnceLock<Regex> = OnceLock::new();
    let link_re = LINK_RE.get_or_init(|| {
        Regex::new(
            r#"(?is)<a[^>]*href="([^"]+)"[^>]*class="[^"]*result-link[^"]*"[^>]*>(.*?)</a>|<a[^>]*class="[^"]*result-link[^"]*"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#,
        )
        .unwrap()
    });
    let snippet_re = SNIPPET_RE.get_or_init(|| {
        Regex::new(r#"(?is)<td[^>]*class="[^"]*result-snippet[^"]*"[^>]*>(.*?)</td>"#).unwrap()
    });

    let link_matches: Vec<_> = link_re.captures_iter(html).collect();
    let mut hits = Vec::with_capacity(link_matches.len());

    for (idx, cap) in link_matches.iter().enumerate() {
        let (raw_href, raw_title) = if let (Some(h), Some(t)) = (cap.get(1), cap.get(2)) {
            (h.as_str(), t.as_str())
        } else if let (Some(h), Some(t)) = (cap.get(3), cap.get(4)) {
            (h.as_str(), t.as_str())
        } else {
            continue;
        };
        let Some(clean_url) = unwrap_ddg_url(&decode_html_entities(raw_href)) else {
            continue;
        };
        let title = collapse_ws(&strip_html_tags(&decode_html_entities(raw_title)));
        if title.is_empty() {
            continue;
        }
        let start = cap.get(0).map(|m| m.end()).unwrap_or(0);
        let end = link_matches
            .get(idx + 1)
            .and_then(|next| next.get(0))
            .map(|m| m.start())
            .unwrap_or(html.len())
            .min(start.saturating_add(4096));
        let window = &html[start..end];
        let snippet = snippet_re
            .captures(window)
            .map(|sc| collapse_ws(&strip_html_tags(&decode_html_entities(&sc[1]))))
            .unwrap_or_default();

        hits.push(SearchHit {
            title,
            url: clean_url,
            snippet,
        });
    }
    hits
}

pub fn unwrap_bing_url(raw: &str) -> Option<String> {
    use base64::Engine as _;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if parsed
        .host_str()
        .is_some_and(|h| h.ends_with("bing.com"))
        && parsed.path().starts_with("/ck/a")
    {
        for (k, v) in parsed.query_pairs() {
            if k == "u" {
                let encoded = v.strip_prefix("a1").unwrap_or(&v);
                if let Ok(bytes) = base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(encoded)
                    .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(encoded))
                    .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(encoded))
                    .or_else(|_| base64::engine::general_purpose::STANDARD.decode(encoded))
                    && let Ok(decoded) = String::from_utf8(bytes)
                    && (decoded.starts_with("http://") || decoded.starts_with("https://"))
                {
                    return Some(decoded);
                }
            }
        }
        return None;
    }
    if matches!(parsed.scheme(), "http" | "https") {
        return Some(parsed.to_string());
    }
    None
}

pub fn parse_bing_html(html: &str) -> Vec<SearchHit> {
    static ALGO_RE: OnceLock<Regex> = OnceLock::new();
    static H2_RE: OnceLock<Regex> = OnceLock::new();
    static SNIPPET_RE: OnceLock<Regex> = OnceLock::new();
    let algo_re = ALGO_RE.get_or_init(|| {
        Regex::new(r#"(?is)<li[^>]*class="[^"]*b_algo[^"]*"[^>]*>(.*?)</li>"#).unwrap()
    });
    let h2_re = H2_RE.get_or_init(|| {
        Regex::new(r#"(?is)<h2[^>]*>\s*<a[^>]*href="([^"]+)"[^>]*>(.*?)</a>\s*</h2>"#).unwrap()
    });
    let snippet_re = SNIPPET_RE.get_or_init(|| {
        Regex::new(r#"(?is)<div[^>]*class="[^"]*b_caption[^"]*"[^>]*>.*?<p[^>]*>(.*?)</p>"#)
            .unwrap()
    });

    let mut hits = Vec::new();
    for cap in algo_re.captures_iter(html) {
        let block = &cap[1];
        let Some(h2) = h2_re.captures(block) else {
            continue;
        };
        let raw_href = decode_html_entities(&h2[1]);
        let Some(clean_url) = unwrap_bing_url(&raw_href) else {
            continue;
        };
        let title = collapse_ws(&strip_html_tags(&decode_html_entities(&h2[2])));
        if title.is_empty() {
            continue;
        }
        let snippet = snippet_re
            .captures(block)
            .map(|sc| collapse_ws(&strip_html_tags(&decode_html_entities(&sc[1]))))
            .unwrap_or_default();
        hits.push(SearchHit {
            title,
            url: clean_url,
            snippet,
        });
    }
    hits
}

pub fn unwrap_ddg_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else if trimmed.starts_with('/') {
        format!("https://duckduckgo.com{trimmed}")
    } else {
        trimmed.to_string()
    };

    if let Ok(parsed) = Url::parse(&normalized) {
        if parsed
            .host_str()
            .is_some_and(|h| h.ends_with("duckduckgo.com"))
            && parsed.path().starts_with("/l/")
        {
            for (k, v) in parsed.query_pairs() {
                if k == "uddg" && (v.starts_with("http://") || v.starts_with("https://")) {
                    return Some(v.into_owned());
                }
            }
            return None;
        }
        if matches!(parsed.scheme(), "http" | "https") {
            return Some(parsed.to_string());
        }
    }
    None
}

pub fn parse_searxng_json(body: &Value, max_results: usize) -> Vec<SearchHit> {
    body.get("results")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_string();
                    let title = item.get("title")?.as_str()?.trim().to_string();
                    if url.is_empty() || title.is_empty() {
                        return None;
                    }
                    let snippet = item
                        .get("content")
                        .and_then(|v| v.as_str())
                        .map(|s| collapse_ws(&strip_html_tags(s)))
                        .unwrap_or_default();
                    Some(SearchHit {
                        title,
                        url,
                        snippet,
                    })
                })
                .take(max_results.saturating_mul(2))
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_brave_json(body: &Value, max_results: usize) -> Vec<SearchHit> {
    body.pointer("/web/results")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_string();
                    let title = item.get("title")?.as_str()?.trim().to_string();
                    if url.is_empty() || title.is_empty() {
                        return None;
                    }
                    let snippet = item
                        .get("description")
                        .and_then(|v| v.as_str())
                        .map(|s| collapse_ws(&strip_html_tags(s)))
                        .unwrap_or_default();
                    Some(SearchHit {
                        title,
                        url,
                        snippet,
                    })
                })
                .take(max_results.saturating_mul(2))
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_tavily_json(body: &Value, max_results: usize) -> Vec<SearchHit> {
    body.get("results")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let url = item.get("url")?.as_str()?.trim().to_string();
                    let title = item.get("title")?.as_str()?.trim().to_string();
                    if url.is_empty() || title.is_empty() {
                        return None;
                    }
                    let snippet = item
                        .get("content")
                        .and_then(|v| v.as_str())
                        .map(collapse_ws)
                        .unwrap_or_default();
                    Some(SearchHit {
                        title,
                        url,
                        snippet,
                    })
                })
                .take(max_results.saturating_mul(2))
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_serper_json(body: &Value, max_results: usize) -> Vec<SearchHit> {
    body.get("organic")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let url = item.get("link")?.as_str()?.trim().to_string();
                    let title = item.get("title")?.as_str()?.trim().to_string();
                    if url.is_empty() || title.is_empty() {
                        return None;
                    }
                    let snippet = item
                        .get("snippet")
                        .and_then(|v| v.as_str())
                        .map(collapse_ws)
                        .unwrap_or_default();
                    Some(SearchHit {
                        title,
                        url,
                        snippet,
                    })
                })
                .take(max_results.saturating_mul(2))
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_domain(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(&trimmed);
    let host = without_scheme.split('/').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    host.trim_start_matches("www.").trim_matches('.').to_string()
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let h = h.strip_prefix("www.").unwrap_or(&h);
    let d = normalize_domain(domain);
    if d.is_empty() {
        return false;
    }
    h == d || h.ends_with(&format!(".{d}"))
}

pub fn filter_and_dedupe_hits(
    hits: Vec<SearchHit>,
    allowed_domains: &[String],
    blocked_domains: &[String],
    max_results: usize,
) -> Vec<SearchHit> {
    let allowed: Vec<String> = allowed_domains
        .iter()
        .map(|d| normalize_domain(d))
        .filter(|d| !d.is_empty())
        .collect();
    let blocked: Vec<String> = blocked_domains
        .iter()
        .map(|d| normalize_domain(d))
        .filter(|d| !d.is_empty())
        .collect();

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for hit in hits {
        let Ok(parsed) = Url::parse(&hit.url) else {
            continue;
        };
        if !matches!(parsed.scheme(), "http" | "https") {
            continue;
        }
        let Some(host) = parsed.host_str() else {
            continue;
        };
        // Skip DDG internal ad redirects
        if host.ends_with("duckduckgo.com") && parsed.path().starts_with("/y.js") {
            continue;
        }
        if !allowed.is_empty() && !allowed.iter().any(|d| host_matches_domain(host, d)) {
            continue;
        }
        if blocked.iter().any(|d| host_matches_domain(host, d)) {
            continue;
        }
        let key = hit.url.trim_end_matches('/').to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        out.push(hit);
        if out.len() >= max_results {
            break;
        }
    }
    out
}

fn strip_html_tags(input: &str) -> String {
    static TAG_RE: OnceLock<Regex> = OnceLock::new();
    let re = TAG_RE.get_or_init(|| Regex::new(r"(?is)<[^>]+>").unwrap());
    re.replace_all(input, " ").into_owned()
}

fn decode_html_entities(input: &str) -> String {
    let basic = input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ");

    static DEC_RE: OnceLock<Regex> = OnceLock::new();
    static HEX_RE: OnceLock<Regex> = OnceLock::new();
    let dec_re = DEC_RE.get_or_init(|| Regex::new(r"&#(\d{1,7});").unwrap());
    let hex_re = HEX_RE.get_or_init(|| Regex::new(r"&#[xX]([0-9a-fA-F]{1,6});").unwrap());

    let step1 = dec_re.replace_all(&basic, |caps: &regex::Captures| {
        caps[1]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| caps[0].to_string())
    });
    hex_re
        .replace_all(&step1, |caps: &regex::Captures| {
            u32::from_str_radix(&caps[1], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned()
}

fn collapse_ws(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ddg_html_and_unwraps_uddg_links() {
        let sample = r##"
        <div class="result">
          <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdoc.rust-lang.org%2Fbook%2F&amp;rut=123">The Rust <b>Programming</b> Language</a>
          <a class="result__snippet" href="#">Official Rust book &amp; guide &#39;2026&#39;.</a>
        </div>
        <div class="result">
          <a class="result__a" href="https://example.com/blog">Example Blog</a>
          <div class="result__snippet">Another snippet.</div>
        </div>
        "##;
        let hits = parse_ddg_html(sample);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].title, "The Rust Programming Language");
        assert_eq!(hits[0].url, "https://doc.rust-lang.org/book/");
        assert_eq!(hits[0].snippet, "Official Rust book & guide '2026'.");
        assert_eq!(hits[1].url, "https://example.com/blog");
    }

    #[test]
    fn parses_ddg_lite_results() {
        let sample = r#"
        <tr><td><a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Ftokio" class='result-link'>Tokio Docs</a></td></tr>
        <tr><td class='result-snippet'>Async runtime for Rust.</td></tr>
        "#;
        // Replace single quotes to double quotes like live DDG Lite HTML
        let sample_dq = sample.replace('\'', "\"");
        let hits = parse_ddg_lite(&sample_dq);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://docs.rs/tokio");
        assert_eq!(hits[0].snippet, "Async runtime for Rust.");
    }

    #[test]
    fn domain_filtering_supports_subdomains_and_deduplication() {
        let hits = vec![
            SearchHit {
                title: "Rust Docs".into(),
                url: "https://doc.rust-lang.org/std/".into(),
                snippet: "std".into(),
            },
            SearchHit {
                title: "Rust Docs Dup".into(),
                url: "https://doc.rust-lang.org/std".into(),
                snippet: "dup".into(),
            },
            SearchHit {
                title: "Blocked".into(),
                url: "https://spam.example.com/post".into(),
                snippet: "no".into(),
            },
            SearchHit {
                title: "Other".into(),
                url: "https://docs.rs/serde".into(),
                snippet: "serde".into(),
            },
        ];
        let allowed = filter_and_dedupe_hits(
            hits.clone(),
            &["rust-lang.org".into()],
            &[],
            10,
        );
        assert_eq!(allowed.len(), 1);
        assert_eq!(allowed[0].url, "https://doc.rust-lang.org/std/");

        let blocked = filter_and_dedupe_hits(hits, &[], &["example.com".into()], 10);
        assert_eq!(blocked.len(), 2);
    }

    #[test]
    fn detects_captcha_markers() {
        assert!(looks_like_captcha_page("<div class='anomaly-modal'>verify</div>"));
        assert!(looks_like_captcha_page("Please verify you are human"));
        assert!(!looks_like_captcha_page("<a class='result__a'>Normal result</a>"));
    }

    #[test]
    fn parses_bing_html_and_unwraps_a1_base64_urls() {
        let sample = r##"
        <li class="b_algo">
          <h2><a target="_blank" href="https://www.bing.com/ck/a?!&amp;u=a1aHR0cHM6Ly9ydXN0LWxhbmcub3JnL3Rvb2xzL2luc3RhbGwv&amp;ntb=1">Install <strong>Rust</strong></a></h2>
          <div class="b_caption"><p>Official Rust installer &amp; rustup guide.</p></div>
        </li>
        "##;
        let hits = parse_bing_html(sample);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Install Rust");
        assert_eq!(hits[0].url, "https://rust-lang.org/tools/install/");
        assert_eq!(hits[0].snippet, "Official Rust installer & rustup guide.");
    }
}
