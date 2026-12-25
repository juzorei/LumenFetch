mod cache;
mod extract;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE, COOKIE, ETAG, IF_MODIFIED_SINCE,
    IF_NONE_MATCH, LAST_MODIFIED, LOCATION, RETRY_AFTER,
};
use reqwest::redirect::Policy;
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;
use url::Url;

const DEFAULT_MAX_REDIRECTS: u32 = 10;
const MAX_REDIRECTS_LIMIT: i64 = 20;
const DEFAULT_RETRIES: u8 = 2;
const MAX_RETRIES_LIMIT: i64 = 10;
const DEFAULT_RETRY_DELAY_MS: u64 = 200;
const MAX_RETRY_DELAY_MS: u64 = 2_000;
const DEFAULT_CACHE_TTL_SECS: u64 = 3_600;
const DEFAULT_CRAWL_DEPTH: u8 = 1;
const MAX_CRAWL_DEPTH: i64 = 3;
const DEFAULT_CRAWL_LIMIT: u16 = 20;
const MAX_CRAWL_LIMIT: i64 = 200;
const DEFAULT_CRAWL_CONCURRENCY: u16 = 4;
const MAX_CRAWL_CONCURRENCY: i64 = 64;

const SKIPPED_FILE_EXTENSIONS: &[&str] = &[
    "pdf", "jpg", "jpeg", "png", "gif", "webp", "svg", "ico", "bmp", "tif", "tiff", "avif", "zip",
    "gz", "tgz", "tar", "rar", "7z", "bz2", "xz", "zst", "mp3", "mp4", "m4a", "m4v", "wav", "ogg",
    "oga", "ogv", "webm", "avi", "mov", "mkv", "flv", "wmv", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "odt", "ods", "odp", "rtf", "csv", "exe", "msi", "dmg", "apk", "iso", "bin", "deb",
    "rpm", "jar", "wasm", "css", "js", "mjs", "map", "json", "xml", "rss", "atom", "txt", "woff",
    "woff2", "ttf", "otf", "eot",
];

#[derive(Debug, Parser)]
#[command(
    name = "lumenfetch",
    version,
    about = "Fetch web pages and extract clean Markdown/JSON without a full browser"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Fetch a URL and print it in the requested format.
    Fetch(FetchArgs),
    /// Crawl a site breadth-first and report page metadata.
    Crawl(CrawlArgs),
}

#[derive(Debug, Clone, Args)]
struct HttpArgs {
    /// HTTP timeout in seconds per attempt, including redirects and body reads.
    #[arg(long, default_value_t = 30)]
    timeout: u64,
    /// Custom User-Agent.
    #[arg(long)]
    user_agent: Option<String>,
    /// Extra request header, e.g. --header "Accept-Language: en".
    #[arg(long = "header")]
    headers: Vec<String>,
    /// Respect robots.txt Disallow rules (basic parser).
    #[arg(long)]
    obey_robots: bool,
    /// HTTP(S) or SOCKS proxy URL, e.g. --proxy http://127.0.0.1:8080.
    #[arg(long, value_parser = parse_proxy_arg)]
    proxy: Option<String>,
    /// Cookie header value, e.g. --cookie "session=abc; theme=dark" (repeatable).
    #[arg(long = "cookie", value_parser = parse_cookie_arg)]
    cookies: Vec<String>,
    /// Maximum number of redirects to follow (0 disables redirects).
    #[arg(
        long,
        default_value_t = DEFAULT_MAX_REDIRECTS,
        value_parser = clap::value_parser!(u32).range(0..=MAX_REDIRECTS_LIMIT)
    )]
    max_redirects: u32,
    /// Basic auth credentials in "user:password" form.
    #[arg(long, value_parser = parse_basic_auth_arg)]
    basic_auth: Option<String>,
    /// Retry network errors, HTTP 429 and 5xx responses up to N times (0 disables retries).
    #[arg(
        long,
        default_value_t = DEFAULT_RETRIES,
        value_parser = clap::value_parser!(u8).range(0..=MAX_RETRIES_LIMIT)
    )]
    retries: u8,
    /// Base retry delay in milliseconds for exponential backoff (capped at 2000 ms).
    #[arg(long, default_value_t = DEFAULT_RETRY_DELAY_MS)]
    retry_delay_ms: u64,
    /// Directory for the on-disk HTTP response cache.
    #[arg(long)]
    cache_dir: Option<PathBuf>,
    /// Cache freshness lifetime in seconds (0 always revalidates).
    #[arg(long, default_value_t = DEFAULT_CACHE_TTL_SECS)]
    cache_ttl: u64,
    /// Disable the HTTP response cache even when --cache-dir is set.
    #[arg(long)]
    no_cache: bool,
}

#[derive(Debug, Args)]
struct FetchArgs {
    url: String,
    /// Output format: markdown, text, html or json.
    #[arg(long, default_value = "markdown")]
    format: String,
    /// Truncate markdown/text output to this many characters.
    #[arg(long)]
    max_chars: Option<usize>,
    /// Prefer article/main content for markdown and text.
    #[arg(long)]
    main: bool,
    /// Write output to PATH instead of stdout.
    #[arg(long)]
    output: Option<PathBuf>,
    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Debug, Args)]
struct CrawlArgs {
    url: String,
    /// Maximum link depth to follow from the start URL, 0..=3.
    #[arg(
        long,
        default_value_t = DEFAULT_CRAWL_DEPTH,
        value_parser = clap::value_parser!(u8).range(0..=MAX_CRAWL_DEPTH)
    )]
    depth: u8,
    /// Maximum number of pages to fetch, 1..=200.
    #[arg(
        long,
        default_value_t = DEFAULT_CRAWL_LIMIT,
        value_parser = clap::value_parser!(u16).range(1..=MAX_CRAWL_LIMIT)
    )]
    limit: u16,
    /// Allow following links to other origins (same-origin only by default).
    #[arg(long)]
    allow_external: bool,
    /// Output format: json or jsonl.
    #[arg(long, default_value = "json")]
    format: String,
    /// Write output to PATH instead of stdout.
    #[arg(long)]
    output: Option<PathBuf>,
    /// Maximum number of concurrent requests.
    #[arg(
        long,
        default_value_t = DEFAULT_CRAWL_CONCURRENCY,
        value_parser = clap::value_parser!(u16).range(1..=MAX_CRAWL_CONCURRENCY)
    )]
    concurrency: u16,
    #[command(flatten)]
    http: HttpArgs,
}

#[derive(Debug, Clone)]
struct FetchedPage {
    status: u16,
    content_type: String,
    final_url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    body: String,
}

impl FetchedPage {
    fn from_headers(response: &reqwest::Response) -> Result<Self> {
        let headers = response.headers();
        let etag = single_header(headers, ETAG).filter(|tag| opaque_etag(tag).is_some());
        if response.status() == reqwest::StatusCode::NOT_MODIFIED
            && headers.contains_key(ETAG)
            && etag.is_none()
        {
            bail!(
                "HTTP 304 Not Modified for {} with an invalid or ambiguous ETag",
                response.url()
            );
        }
        Ok(Self {
            status: response.status().as_u16(),
            content_type: header_value(headers, CONTENT_TYPE).unwrap_or_default(),
            final_url: response.url().to_string(),
            etag: etag.map(str::to_owned),
            last_modified: header_value(headers, LAST_MODIFIED),
            body: String::new(),
        })
    }

    fn from_cache(entry: cache::CacheEntry) -> Self {
        Self {
            status: entry.status,
            content_type: entry.content_type,
            final_url: entry.final_url,
            etag: entry.etag,
            last_modified: entry.last_modified,
            body: entry.body,
        }
    }

    fn to_cache_entry(&self, fetched_at: u64) -> cache::CacheEntry {
        cache::CacheEntry {
            version: cache::FORMAT_VERSION,
            status: self.status,
            content_type: self.content_type.clone(),
            final_url: self.final_url.clone(),
            etag: self.etag.clone(),
            last_modified: self.last_modified.clone(),
            fetched_at,
            body: self.body.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct RetryConfig {
    retries: u8,
    base_delay_ms: u64,
}

#[derive(Default)]
struct RequestAttempt {
    retry_index: u32,
    started: Option<Instant>,
}

enum Mode {
    Fetch,
    Crawl { allow_external: bool },
}

enum FetchOutcome {
    Page(FetchedPage),
    Skipped { url: String, reason: &'static str },
}

enum Hop {
    Redirect(Url),
    Page(FetchedPage),
}

struct ClientConfig {
    start_url: Url,
    mode: Mode,
    max_redirects: u32,
    timeout: Duration,
    client: reqwest::Client,
    headers: HeaderMap,
    cookie_header: Option<HeaderValue>,
    basic_auth: Option<(String, String)>,
    retry: RetryConfig,
    cache_dir: Option<PathBuf>,
    cache_enabled: bool,
    cache_ttl: u64,
    obey_robots: bool,
    proxy_label: Option<String>,
    robots_cache: Mutex<HashMap<String, String>>,
}

impl ClientConfig {
    fn from_args(args: &HttpArgs, start_url: &Url, mode: Mode) -> Result<Self> {
        let user_agent = args
            .user_agent
            .clone()
            .unwrap_or_else(|| format!("lumenfetch/{}", env!("CARGO_PKG_VERSION")));
        let cookie_header = build_cookie_header(&args.cookies)?;
        let basic_auth = args
            .basic_auth
            .as_deref()
            .map(parse_basic_auth)
            .transpose()?
            .map(|(user, pass)| (user.to_string(), pass.to_string()));
        let headers = parse_headers(&args.headers)?;

        let mut client_builder = reqwest::Client::builder()
            .user_agent(user_agent)
            .redirect(Policy::none());
        let proxy_label = if let Some(raw) = args.proxy.as_deref() {
            let proxy = parse_proxy(raw)?;
            let label = raw.trim().to_string();
            client_builder = client_builder.proxy(proxy);
            Some(label)
        } else {
            None
        };
        let client = client_builder
            .build()
            .context("failed to build HTTP client")?;
        let cache_dir = args.cache_dir.clone();
        let cache_enabled = cache_dir.is_some() && !args.no_cache;
        Ok(Self {
            start_url: start_url.clone(),
            mode,
            max_redirects: args.max_redirects,
            timeout: Duration::from_secs(args.timeout.max(1)),
            client,
            headers,
            cookie_header,
            basic_auth,
            retry: RetryConfig {
                retries: args.retries,
                base_delay_ms: args.retry_delay_ms,
            },
            cache_dir,
            cache_enabled,
            cache_ttl: args.cache_ttl,
            obey_robots: args.obey_robots,
            proxy_label,
            robots_cache: Mutex::new(HashMap::new()),
        })
    }

    fn in_scope(&self, url: &Url) -> bool {
        !matches!(
            self.mode,
            Mode::Crawl {
                allow_external: false
            }
        ) || is_same_origin(url, &self.start_url)
    }

    fn accepts_content(&self, content_type: &str) -> bool {
        matches!(self.mode, Mode::Fetch) || is_html_content_type(content_type)
    }

    async fn robots_allow(&self, url: &Url) -> bool {
        let origin = url.origin().ascii_serialization();
        let mut cache = self.robots_cache.lock().await;
        if let Some(txt) = cache.get(&origin) {
            return robots_allows(txt, url.path());
        }
        let txt = self.load_robots(&origin).await.unwrap_or_default();
        let allowed = robots_allows(&txt, url.path());
        cache.insert(origin, txt);
        allowed
    }

    // Manual redirects must not reset reqwest's timeout, which also covers the body.
    fn get_with_budget(&self, url: Url, started: Instant) -> reqwest::RequestBuilder {
        self.client
            .get(url)
            .timeout(self.timeout.saturating_sub(started.elapsed()))
    }

    // Robots requests never inherit page headers, credentials, cache validators
    // or recursive robots checks. They still observe the crawl scope and limit.
    async fn load_robots(&self, origin: &str) -> Result<String> {
        let mut url = Url::parse(&format!("{origin}/robots.txt"))?;
        let started = Instant::now();
        for _ in 0..=self.max_redirects {
            if !self.in_scope(&url) {
                break;
            }
            let response = self.get_with_budget(url, started).send().await?;
            if response.status().is_success() {
                return Ok(response.text().await?);
            }
            let Some(next) = redirect_target(&response)? else {
                break;
            };
            url = next;
        }
        Ok(String::new())
    }

    async fn fetch_page(&self, url: &Url) -> Result<FetchOutcome> {
        let cache_key = cache::key("GET", url.as_str());
        let cache_dir = self.cache_dir.as_deref().filter(|_| self.cache_enabled);
        let cached = cache_dir.and_then(|dir| cache::load(dir, &cache_key).ok().flatten());
        let mut current = url.clone();
        let mut attempt = RequestAttempt::default();
        let mut redirects = 0;
        let mut forward_headers = is_same_origin(url, &self.start_url);
        loop {
            let reason = if !self.in_scope(&current) {
                Some("external")
            } else if self.obey_robots {
                // Robots retrieval has its own deadline, also on cross-origin redirects.
                let before = Instant::now();
                let allowed = self.robots_allow(&current).await;
                if let Some(started) = &mut attempt.started {
                    *started += before.elapsed();
                }
                (!allowed).then_some("robots.txt")
            } else {
                None
            };
            if let Some(reason) = reason {
                return Ok(FetchOutcome::Skipped {
                    url: current.to_string(),
                    reason,
                });
            }

            // Replay redirects before using a cached destination: a cached final
            // URL alone cannot prove that every intermediate hop is allowed.
            let entry = cached
                .as_ref()
                .filter(|entry| entry.final_url == current.as_str());
            let mut headers = if forward_headers {
                self.headers.clone()
            } else {
                HeaderMap::new()
            };
            if let Some(entry) = entry {
                if cache::is_fresh(entry, self.cache_ttl, unix_timestamp()) {
                    return Ok(FetchOutcome::Page(FetchedPage::from_cache(entry.clone())));
                }
                if !headers.contains_key(IF_NONE_MATCH) && !headers.contains_key(IF_MODIFIED_SINCE)
                {
                    add_validator_header(&mut headers, IF_NONE_MATCH, entry.etag.as_deref());
                    add_validator_header(
                        &mut headers,
                        IF_MODIFIED_SINCE,
                        entry.last_modified.as_deref(),
                    );
                }
            }

            let page = match self
                .request_with_retries(&current, &headers, forward_headers, &mut attempt)
                .await?
            {
                Hop::Redirect(next) => {
                    if redirects >= self.max_redirects {
                        bail!("redirect limit exceeded for {url}");
                    }
                    redirects += 1;
                    forward_headers &= is_same_origin(&current, &next);
                    current = next;
                    continue;
                }
                Hop::Page(page) => page,
            };
            let had_cached_body = cached.is_some();
            let page = if page.status == 304 {
                let Some(mut entry) = cached.filter(|entry| {
                    entry.final_url == current.as_str()
                        && validates_cached_version(&headers, entry, &page)
                }) else {
                    bail!("HTTP 304 Not Modified for {current} without a matching cached version");
                };
                entry.etag = page.etag.or(entry.etag);
                entry.last_modified = page.last_modified.or(entry.last_modified);
                if !page.content_type.is_empty() {
                    entry.content_type = page.content_type;
                }
                FetchedPage::from_cache(entry)
            } else {
                page
            };
            if let Some(dir) = cache_dir.filter(|_| (200..300).contains(&page.status)) {
                if self.accepts_content(&page.content_type) {
                    let _ = cache::store(dir, &cache_key, &page.to_cache_entry(unix_timestamp()));
                } else if had_cached_body {
                    // The skipped representation supersedes the old body even though
                    // crawl deliberately did not download a replacement.
                    let _ = std::fs::remove_file(cache::entry_path(dir, &cache_key));
                }
            }
            return Ok(FetchOutcome::Page(page));
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct CrawlPage {
    url: String,
    final_url: String,
    status: u16,
    title: Option<String>,
    description: Option<String>,
    depth: u8,
    links_count: usize,
    word_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct CrawlError {
    url: String,
    error: String,
}

#[derive(Debug, Serialize)]
struct CrawlReport {
    start_url: String,
    pages: Vec<CrawlPage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<CrawlError>,
}

struct CrawlResult {
    page: CrawlPage,
    links: Vec<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Fetch(args) => {
            let output_path = args.output.clone();
            let output = fetch(args).await?;
            if let Some(path) = output_path {
                write_output_file(&path, &output)?;
            } else {
                print!("{output}");
                if !output.ends_with('\n') {
                    println!();
                }
            }
        }
        Command::Crawl(args) => crawl(args).await?,
    }
    Ok(())
}

fn write_output_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create output directory {}", parent.display())
            })?;
        }
    }
    std::fs::write(path, contents)
        .with_context(|| format!("failed to write output to {}", path.display()))?;
    Ok(())
}

fn parse_http_url(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).with_context(|| format!("invalid URL {raw:?}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("only http and https URLs are supported");
    }
    // Fragments identify a location in the document, not an HTTP resource.
    url.set_fragment(None);
    Ok(url)
}

async fn fetch(args: FetchArgs) -> Result<String> {
    let url = parse_http_url(&args.url)?;
    let config = ClientConfig::from_args(&args.http, &url, Mode::Fetch)?;
    let page = match config.fetch_page(&url).await? {
        FetchOutcome::Page(page) => page,
        FetchOutcome::Skipped { url, reason } => bail!("{reason} disallows fetching {url}"),
    };
    if !(200..300).contains(&page.status) {
        bail!("HTTP {} for {}", page.status, args.url);
    }
    render_output(&args, &page)
}

async fn crawl(args: CrawlArgs) -> Result<()> {
    let format = args.format.to_ascii_lowercase();
    if !matches!(format.as_str(), "json" | "jsonl") {
        bail!("unsupported format {format:?}; expected json or jsonl");
    }
    let start_url = parse_http_url(&args.url)?;
    let config = Arc::new(ClientConfig::from_args(
        &args.http,
        &start_url,
        Mode::Crawl {
            allow_external: args.allow_external,
        },
    )?);
    let report = crawl_site(start_url, &config, &args).await?;
    let output = match format.as_str() {
        "json" => serde_json::to_string_pretty(&report)?,
        "jsonl" => {
            let mut output = String::new();
            for page in &report.pages {
                output.push_str(&serde_json::to_string(page)?);
                output.push('\n');
            }
            output
        }
        _ => unreachable!("format was validated above"),
    };
    if let Some(path) = args.output.as_deref() {
        write_output_file(path, &output)?;
    } else {
        print!("{output}");
        if !output.is_empty() && !output.ends_with('\n') {
            println!();
        }
    }
    Ok(())
}

async fn crawl_site(
    start_url: Url,
    config: &Arc<ClientConfig>,
    args: &CrawlArgs,
) -> Result<CrawlReport> {
    let limit = usize::from(args.limit);
    let max_depth = args.depth;
    let concurrency = usize::from(args.concurrency).max(1);
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut visited: HashSet<String> = HashSet::new();
    let mut frontier: Vec<(Url, u8)> = Vec::new();
    visited.insert(start_url.to_string());
    frontier.push((start_url.clone(), 0));
    let mut pages: Vec<CrawlPage> = Vec::new();
    let mut errors: Vec<CrawlError> = Vec::new();

    while !frontier.is_empty() && pages.len() < limit {
        let remaining = limit - pages.len();
        let batch: Vec<(Url, u8)> = frontier.drain(..).take(remaining).collect();
        let batch_len = batch.len();
        let mut join_set = JoinSet::new();
        for (index, (url, depth)) in batch.into_iter().enumerate() {
            let semaphore = Arc::clone(&semaphore);
            let config = Arc::clone(config);
            join_set.spawn(async move {
                let result = async {
                    let _permit = semaphore
                        .acquire_owned()
                        .await
                        .map_err(|_| anyhow!("crawl semaphore closed"))?;
                    Ok::<_, anyhow::Error>(crawl_page(&config, url, depth).await)
                }
                .await;
                (index, result)
            });
        }
        let mut results: Vec<Option<CrawlResult>> = (0..batch_len).map(|_| None).collect();
        while let Some(joined) = join_set.join_next().await {
            let (index, result) = joined.context("crawl task failed")?;
            results[index] = Some(result?);
        }
        let mut next_frontier: Vec<(Url, u8)> = Vec::new();
        for result in results.into_iter().flatten() {
            let CrawlResult { page, links } = result;
            if let Some(error) = &page.error {
                errors.push(CrawlError {
                    url: page.url.clone(),
                    error: error.clone(),
                });
            }
            let depth = page.depth;
            pages.push(page);
            if depth < max_depth {
                for link in links {
                    let Ok(url) = parse_http_url(&link) else {
                        continue;
                    };
                    if !config.in_scope(&url) {
                        continue;
                    }
                    if is_skipped_file_url(&url) {
                        continue;
                    }
                    if visited.insert(url.to_string()) {
                        next_frontier.push((url, depth + 1));
                    }
                }
            }
        }
        frontier = next_frontier;
    }

    Ok(CrawlReport {
        start_url: start_url.to_string(),
        pages,
        errors,
    })
}

async fn crawl_page(config: &ClientConfig, url: Url, depth: u8) -> CrawlResult {
    let url_string = url.to_string();
    let page = match config.fetch_page(&url).await {
        Ok(FetchOutcome::Page(page)) => page,
        Ok(FetchOutcome::Skipped { url, reason }) => {
            return CrawlResult {
                page: CrawlPage {
                    url: url_string,
                    final_url: url,
                    status: 0,
                    title: None,
                    description: None,
                    depth,
                    links_count: 0,
                    word_count: 0,
                    error: None,
                    skipped: Some(reason.to_string()),
                },
                links: Vec::new(),
            };
        }
        Err(error) => {
            return CrawlResult {
                page: CrawlPage {
                    url: url_string.clone(),
                    final_url: url_string,
                    status: 0,
                    title: None,
                    description: None,
                    depth,
                    links_count: 0,
                    word_count: 0,
                    error: Some(error.to_string()),
                    skipped: None,
                },
                links: Vec::new(),
            };
        }
    };
    let status = page.status;
    if !(200..300).contains(&status) {
        return CrawlResult {
            page: CrawlPage {
                url: url_string.clone(),
                final_url: page.final_url,
                status,
                title: None,
                description: None,
                depth,
                links_count: 0,
                word_count: 0,
                error: Some(format!("HTTP {status} for {url_string}")),
                skipped: None,
            },
            links: Vec::new(),
        };
    }
    if !is_html_content_type(&page.content_type) {
        return CrawlResult {
            page: CrawlPage {
                url: url_string,
                final_url: page.final_url,
                status,
                title: None,
                description: None,
                depth,
                links_count: 0,
                word_count: 0,
                error: None,
                skipped: Some("non-html".to_string()),
            },
            links: Vec::new(),
        };
    }
    let extracted = extract::extract_with_options(&page.body, &page.final_url, false);
    let extract::Extracted {
        title,
        description,
        word_count,
        links,
        ..
    } = extracted;
    let links_count = links.len();
    let links = links.into_iter().map(|link| link.href).collect();
    CrawlResult {
        page: CrawlPage {
            url: url_string,
            final_url: page.final_url,
            status,
            title,
            description,
            depth,
            links_count,
            word_count,
            error: None,
            skipped: None,
        },
        links,
    }
}

fn is_html_content_type(content_type: &str) -> bool {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    matches!(
        media_type.as_str(),
        "text/html" | "application/xhtml+xml" | "text/xhtml"
    )
}

fn is_same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port_or_known_default() == right.port_or_known_default()
}

fn is_skipped_file_url(url: &Url) -> bool {
    let last_segment = url.path().rsplit('/').next().unwrap_or_default();
    let Some((_, extension)) = last_segment.rsplit_once('.') else {
        return false;
    };
    if extension.is_empty() {
        return false;
    }
    let extension = extension.to_ascii_lowercase();
    SKIPPED_FILE_EXTENSIONS.contains(&extension.as_str())
}

fn render_output(args: &FetchArgs, page: &FetchedPage) -> Result<String> {
    let format = args.format.to_ascii_lowercase();
    let output = match format.as_str() {
        "html" => page.body.clone(),
        "text" => {
            let extracted = extract::extract_with_options(&page.body, &page.final_url, args.main);
            truncate_chars(extracted.text, args.max_chars)
        }
        "markdown" | "md" => {
            let extracted = extract::extract_with_options(&page.body, &page.final_url, args.main);
            truncate_chars(extracted.markdown, args.max_chars)
        }
        "json" => {
            let extracted = extract::extract_with_options(&page.body, &page.final_url, args.main);
            serde_json::to_string_pretty(&json!({
                "url": args.url,
                "final_url": page.final_url,
                "status": page.status,
                "content_type": page.content_type,
                "extracted": extracted,
            }))?
        }
        other => bail!("unsupported format {other:?}; expected markdown, text, html or json"),
    };
    Ok(output)
}

fn parse_headers(raw_headers: &[String]) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for raw in raw_headers {
        let (name, value) = raw
            .split_once(':')
            .ok_or_else(|| anyhow!("header must be in 'Name: value' form: {raw:?}"))?;
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .with_context(|| format!("invalid header name {name:?}"))?;
        let value = HeaderValue::from_str(value.trim())
            .with_context(|| format!("invalid header value for {name}"))?;
        headers.append(name, value);
    }
    Ok(headers)
}

fn add_validator_header(headers: &mut HeaderMap, name: HeaderName, value: Option<&str>) {
    if headers.contains_key(&name) {
        return;
    }
    let Some(value) = value else {
        return;
    };
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(name, value);
    }
}

fn single_header(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    std::str::from_utf8(value.as_bytes()).ok()
}

// RFC 9110 §8.8.3: weak comparison ignores only the W/ prefix. A comma
// inside one opaque tag is valid; an embedded quote (e.g. a list) is not.
fn opaque_etag(value: &str) -> Option<&str> {
    let tag = value.strip_prefix("W/").unwrap_or(value);
    let opaque = tag.strip_prefix('"')?.strip_suffix('"')?;
    opaque
        .bytes()
        .all(|byte| matches!(byte, b'!' | b'#'..=b'~' | 0x80..=0xff))
        .then_some(opaque)
}

fn validates_cached_version(
    headers: &HeaderMap,
    entry: &cache::CacheEntry,
    page: &FetchedPage,
) -> bool {
    let stored = entry.etag.as_deref().and_then(opaque_etag);
    if let (Some(received), Some(stored)) = (&page.etag, stored) {
        if opaque_etag(received) != Some(stored) {
            return false;
        }
    }
    // If-None-Match takes precedence; never fall back to a date for an
    // unrelated, wildcard, repeated or multi-tag condition.
    if headers.contains_key(IF_NONE_MATCH) {
        return stored.is_some()
            && single_header(headers, IF_NONE_MATCH).and_then(opaque_etag) == stored;
    }
    entry.last_modified.is_some()
        && single_header(headers, IF_MODIFIED_SINCE) == entry.last_modified.as_deref()
        && (page.last_modified.is_none() || page.last_modified == entry.last_modified)
}

fn header_value(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn retry_backoff_delay(base_ms: u64, retry_index: u32) -> Duration {
    let multiplier = 1u64.checked_shl(retry_index).unwrap_or(u64::MAX);
    let delay_ms = base_ms.saturating_mul(multiplier).min(MAX_RETRY_DELAY_MS);
    Duration::from_millis(delay_ms)
}

fn retry_after_delay(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

fn is_retryable_request_error(err: &reqwest::Error) -> bool {
    !err.is_builder() && !err.is_redirect()
}

impl ClientConfig {
    async fn request_with_retries(
        &self,
        url: &Url,
        headers: &HeaderMap,
        forward_headers: bool,
        attempt: &mut RequestAttempt,
    ) -> Result<Hop> {
        loop {
            let can_retry = attempt.retry_index < u32::from(self.retry.retries);
            let mut delay = retry_backoff_delay(self.retry.base_delay_ms, attempt.retry_index);
            let started = *attempt.started.get_or_insert_with(Instant::now);
            let mut request = self
                .get_with_budget(url.clone(), started)
                .headers(headers.clone());
            if forward_headers {
                if let Some(cookie) = &self.cookie_header {
                    request = request.header(COOKIE, cookie);
                }
                if let Some((user, pass)) = &self.basic_auth {
                    request = request.basic_auth(user, Some(pass));
                }
            }
            match request.send().await {
                Ok(response)
                    if can_retry && response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS =>
                {
                    delay = retry_after_delay(response.headers()).unwrap_or(delay);
                }
                Ok(response) if can_retry && response.status().is_server_error() => {}
                Ok(response) => {
                    if self.max_redirects > 0 {
                        if let Some(next) = redirect_target(&response)? {
                            return Ok(Hop::Redirect(next));
                        }
                    }
                    let mut page = FetchedPage::from_headers(&response)?;
                    if !response.status().is_success() || !self.accepts_content(&page.content_type)
                    {
                        return Ok(Hop::Page(page));
                    }
                    match response.text().await {
                        Ok(body) => {
                            page.body = body;
                            return Ok(Hop::Page(page));
                        }
                        Err(err) if can_retry && is_retryable_request_error(&err) => {}
                        Err(err) => return Err(err).context("failed to read response body"),
                    }
                }
                Err(err) if can_retry && is_retryable_request_error(&err) => {}
                Err(err) => {
                    return Err(err).with_context(|| match &self.proxy_label {
                        Some(proxy) => format!("request to {url} via proxy {proxy} failed"),
                        None => format!("request to {url} failed"),
                    })
                }
            }
            tokio::time::sleep(delay).await;
            attempt.retry_index += 1;
            attempt.started = None;
        }
    }
}

fn redirect_target(response: &reqwest::Response) -> Result<Option<Url>> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return Ok(None);
    }
    let Some(location) = response.headers().get(LOCATION) else {
        return Ok(None);
    };
    let mut next = response
        .url()
        .join(std::str::from_utf8(location.as_bytes()).context("invalid UTF-8 in Location")?)
        .context("invalid redirect URL")?;
    if !matches!(next.scheme(), "http" | "https") {
        bail!("only http and https redirects are supported");
    }
    next.set_fragment(None);
    Ok(Some(next))
}

fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Parse and validate a proxy URL for `reqwest::Proxy::all`.
fn parse_proxy(raw: &str) -> Result<reqwest::Proxy> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("proxy URL must not be empty");
    }
    let url = Url::parse(trimmed).with_context(|| format!("invalid proxy URL {trimmed:?}"))?;
    if url.host_str().is_none() {
        bail!("proxy URL {trimmed:?} has no host");
    }
    match url.scheme() {
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h" => {}
        other => bail!(
            "unsupported proxy scheme {other:?}; expected http, https, socks4, socks4a, socks5 or socks5h"
        ),
    }
    reqwest::Proxy::all(url).with_context(|| format!("invalid proxy URL {trimmed:?}"))
}

fn parse_proxy_arg(raw: &str) -> Result<String, String> {
    parse_proxy(raw)
        .map(|_| raw.trim().to_string())
        .map_err(|err| err.to_string())
}

fn validate_cookie(raw: &str) -> Result<&str> {
    let cookie = raw.trim();
    if cookie.is_empty() {
        bail!("cookie value must not be empty");
    }
    if !cookie.contains('=') {
        bail!("cookie must be in 'name=value' form: {raw:?}");
    }
    if cookie.contains(['\r', '\n']) {
        bail!("cookie must not contain CR or LF characters");
    }
    Ok(cookie)
}

fn parse_cookie_arg(raw: &str) -> Result<String, String> {
    validate_cookie(raw)
        .map(str::to_string)
        .map_err(|err| err.to_string())
}

/// Join one or more `--cookie` values into a single `Cookie` header value.
fn build_cookie_header(values: &[String]) -> Result<Option<HeaderValue>> {
    let mut parts = Vec::with_capacity(values.len());
    for raw in values {
        parts.push(validate_cookie(raw)?);
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let joined = parts.join("; ");
    HeaderValue::from_str(&joined)
        .map(Some)
        .context("invalid cookie header value")
}

fn parse_basic_auth(raw: &str) -> Result<(&str, &str)> {
    let credentials = raw.trim();
    if credentials.is_empty() {
        bail!("basic auth credentials must not be empty");
    }
    let (user, pass) = credentials
        .split_once(':')
        .ok_or_else(|| anyhow!("basic auth must be in 'user:password' form"))?;
    if user.is_empty() {
        bail!("basic auth username must not be empty");
    }
    if credentials.contains(['\r', '\n']) {
        bail!("basic auth credentials must not contain CR or LF characters");
    }
    Ok((user, pass))
}

fn parse_basic_auth_arg(raw: &str) -> Result<String, String> {
    parse_basic_auth(raw)
        .map(|_| raw.trim().to_string())
        .map_err(|err| err.to_string())
}

fn truncate_chars(value: String, max_chars: Option<usize>) -> String {
    match max_chars {
        Some(max) if max > 0 && value.chars().count() > max => {
            let mut out: String = value.chars().take(max).collect();
            out.push('…');
            out
        }
        _ => value,
    }
}

/// Very small robots.txt parser: handles User-agent: * / lumenfetch and Disallow rules.
fn robots_allows(robots_txt: &str, path: &str) -> bool {
    let mut applies = false;
    let mut disallows: Vec<String> = Vec::new();
    for raw_line in robots_txt.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        match key.as_str() {
            "user-agent" => {
                let agent = value.to_ascii_lowercase();
                applies = agent == "*" || agent.contains("lumenfetch");
            }
            "disallow" if applies && !value.is_empty() => {
                disallows.push(value.to_string());
            }
            _ => {}
        }
    }
    !disallows.iter().any(|prefix| path.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_rules() {
        let txt = "User-agent: *\nDisallow: /private\nDisallow: /tmp\n";
        assert!(!robots_allows(txt, "/private/page"));
        assert!(!robots_allows(txt, "/tmp"));
        assert!(robots_allows(txt, "/public"));
        assert!(robots_allows(
            "User-agent: googlebot\nDisallow: /\n",
            "/anything"
        ));
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        assert_eq!(truncate_chars("привет".into(), Some(3)), "при…");
        assert_eq!(truncate_chars("abc".into(), Some(10)), "abc");
        assert_eq!(truncate_chars("abc".into(), None), "abc");
    }

    fn parse_fetch(extra: &[&str]) -> std::result::Result<FetchArgs, clap::Error> {
        let mut argv = vec!["lumenfetch", "fetch", "https://example.com"];
        argv.extend_from_slice(extra);
        let cli = Cli::try_parse_from(argv)?;
        match cli.command {
            Command::Fetch(args) => Ok(args),
            Command::Crawl(_) => unreachable!("fetch subcommand was requested"),
        }
    }

    fn parse_crawl(extra: &[&str]) -> std::result::Result<CrawlArgs, clap::Error> {
        let mut argv = vec!["lumenfetch", "crawl", "https://example.com"];
        argv.extend_from_slice(extra);
        let cli = Cli::try_parse_from(argv)?;
        match cli.command {
            Command::Crawl(args) => Ok(args),
            Command::Fetch(_) => unreachable!("crawl subcommand was requested"),
        }
    }

    #[test]
    fn cli_http_option_defaults() {
        let args = parse_fetch(&[]).expect("default args should parse");
        assert!(!args.main);
        assert!(args.output.is_none());
        assert_eq!(args.http.max_redirects, DEFAULT_MAX_REDIRECTS);
        assert_eq!(args.http.max_redirects, 10);
        assert!(args.http.proxy.is_none());
        assert!(args.http.cookies.is_empty());
        assert!(args.http.basic_auth.is_none());
        assert_eq!(args.http.retries, DEFAULT_RETRIES);
        assert_eq!(args.http.retries, 2);
        assert_eq!(args.http.retry_delay_ms, DEFAULT_RETRY_DELAY_MS);
        assert_eq!(args.http.retry_delay_ms, 200);
        assert!(args.http.cache_dir.is_none());
        assert_eq!(args.http.cache_ttl, DEFAULT_CACHE_TTL_SECS);
        assert_eq!(args.http.cache_ttl, 3600);
        assert!(!args.http.no_cache);
    }

    #[test]
    fn cli_parses_http_client_options() {
        let args = parse_fetch(&[
            "--proxy",
            " socks5://127.0.0.1:1080 ",
            "--cookie",
            "session=abc",
            "--cookie",
            "theme=dark",
            "--max-redirects",
            "0",
            "--basic-auth",
            "alice:secret",
        ])
        .expect("http client options should parse");
        assert_eq!(args.http.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(args.http.cookies, vec!["session=abc", "theme=dark"]);
        assert_eq!(args.http.max_redirects, 0);
        assert_eq!(args.http.basic_auth.as_deref(), Some("alice:secret"));

        let upper = parse_fetch(&["--max-redirects", "20"]).expect("20 should be accepted");
        assert_eq!(upper.http.max_redirects, 20);
    }

    #[test]
    fn cli_parses_fetch_output_option() {
        let args = parse_fetch(&["--output", "reports/nested/page.md"])
            .expect("fetch output option should parse");
        assert_eq!(
            args.output.as_deref(),
            Some(std::path::Path::new("reports/nested/page.md"))
        );

        let args = parse_fetch(&["--format", "json", "--output", "out.json"])
            .expect("fetch output option should parse with format");
        assert_eq!(args.format, "json");
        assert_eq!(
            args.output.as_deref(),
            Some(std::path::Path::new("out.json"))
        );
    }

    #[test]
    fn cli_rejects_invalid_max_redirects() {
        for value in ["21", "100", "-1", "many"] {
            let result = parse_fetch(&["--max-redirects", value]);
            assert!(
                result.is_err(),
                "--max-redirects {value} should be rejected"
            );
        }
    }

    #[test]
    fn cli_parses_retry_and_cache_options() {
        let args = parse_fetch(&[
            "--retries",
            "10",
            "--retry-delay-ms",
            "25",
            "--cache-dir",
            "/tmp/lumen-cache",
            "--cache-ttl",
            "0",
            "--no-cache",
        ])
        .expect("retry and cache options should parse");
        assert_eq!(args.http.retries, 10);
        assert_eq!(args.http.retry_delay_ms, 25);
        assert_eq!(
            args.http.cache_dir.as_deref(),
            Some(std::path::Path::new("/tmp/lumen-cache"))
        );
        assert_eq!(args.http.cache_ttl, 0);
        assert!(args.http.no_cache);
    }

    #[test]
    fn cli_rejects_invalid_retries() {
        for value in ["11", "100", "-1", "many"] {
            let result = parse_fetch(&["--retries", value]);
            assert!(result.is_err(), "--retries {value} should be rejected");
        }
        let args = parse_fetch(&["--retries", "0"]).expect("zero retries should parse");
        assert_eq!(args.http.retries, 0);
    }

    #[test]
    fn retry_backoff_is_exponential_and_capped() {
        assert_eq!(retry_backoff_delay(200, 0), Duration::from_millis(200));
        assert_eq!(retry_backoff_delay(200, 1), Duration::from_millis(400));
        assert_eq!(retry_backoff_delay(200, 2), Duration::from_millis(800));
        assert_eq!(retry_backoff_delay(200, 3), Duration::from_millis(1600));
        assert_eq!(retry_backoff_delay(200, 4), Duration::from_millis(2000));
        assert_eq!(retry_backoff_delay(200, 63), Duration::from_millis(2000));
        assert_eq!(retry_backoff_delay(5000, 0), Duration::from_millis(2000));
        assert_eq!(retry_backoff_delay(1, 1), Duration::from_millis(2));
        assert_eq!(retry_backoff_delay(0, 10), Duration::ZERO);
    }

    #[test]
    fn retry_after_parses_whole_seconds() {
        let mut headers = HeaderMap::new();
        assert!(retry_after_delay(&headers).is_none());

        headers.insert(RETRY_AFTER, HeaderValue::from_static("7"));
        assert_eq!(retry_after_delay(&headers), Some(Duration::from_secs(7)));

        headers.insert(RETRY_AFTER, HeaderValue::from_static(" 0 "));
        assert_eq!(retry_after_delay(&headers), Some(Duration::ZERO));

        for invalid in ["-1", "1.5", "later", ""] {
            headers.insert(
                RETRY_AFTER,
                HeaderValue::from_str(invalid).expect("test header should be valid"),
            );
            assert!(
                retry_after_delay(&headers).is_none(),
                "Retry-After {invalid:?} should not parse as seconds"
            );
        }
    }

    #[test]
    fn cli_rejects_invalid_proxy_cookie_and_basic_auth() {
        for proxy in ["", "   ", "not a url", "http://", "ftp://127.0.0.1:21"] {
            let result = parse_fetch(&["--proxy", proxy]);
            assert!(result.is_err(), "--proxy {proxy:?} should be rejected");
        }
        for cookie in ["", "   ", "missing-equals"] {
            let result = parse_fetch(&["--cookie", cookie]);
            assert!(result.is_err(), "--cookie {cookie:?} should be rejected");
        }
        for auth in ["", "   ", "user-without-password", ":password"] {
            let result = parse_fetch(&["--basic-auth", auth]);
            assert!(result.is_err(), "--basic-auth {auth:?} should be rejected");
        }
    }

    #[test]
    fn parse_proxy_accepts_supported_schemes() {
        for proxy in [
            "http://127.0.0.1:8080",
            "https://proxy.example.com:8443",
            "socks4://127.0.0.1:1080",
            "socks4a://127.0.0.1:1080",
            "socks5://127.0.0.1:1080",
            "socks5h://127.0.0.1:1080",
            "  http://user:pass@127.0.0.1:3128  ",
        ] {
            assert!(parse_proxy(proxy).is_ok(), "proxy {proxy:?} should parse");
        }
    }

    #[test]
    fn parse_proxy_rejects_invalid_values() {
        assert!(parse_proxy("").is_err());
        assert!(parse_proxy("   ").is_err());
        assert!(parse_proxy("127.0.0.1:8080").is_err());
        let Err(err) = parse_proxy("ftp://127.0.0.1:21") else {
            panic!("ftp proxy should be rejected");
        };
        let err = err.to_string();
        assert!(
            err.contains("unsupported proxy scheme"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn cookie_header_joins_repeated_values() {
        assert!(build_cookie_header(&[])
            .expect("empty list is valid")
            .is_none());

        let single = build_cookie_header(&["session=abc".to_string()])
            .expect("single cookie should build")
            .expect("header should be present");
        assert_eq!(single.to_str().unwrap(), "session=abc");

        let many = build_cookie_header(&[
            " session=abc ".to_string(),
            "theme=dark".to_string(),
            "a=1; b=2".to_string(),
        ])
        .expect("multiple cookies should build")
        .expect("header should be present");
        assert_eq!(many.to_str().unwrap(), "session=abc; theme=dark; a=1; b=2");
    }

    #[test]
    fn cookie_header_rejects_invalid_values() {
        for values in [
            vec!["".to_string()],
            vec!["   ".to_string()],
            vec!["no-equals-sign".to_string()],
            vec!["ok=1".to_string(), "".to_string()],
            vec!["bad=line\nbreak".to_string()],
            vec!["bad=carriage\rreturn".to_string()],
        ] {
            assert!(
                build_cookie_header(&values).is_err(),
                "cookies {values:?} should be rejected"
            );
        }
    }

    #[test]
    fn basic_auth_splits_user_and_password() {
        assert_eq!(
            parse_basic_auth("alice:secret").unwrap(),
            ("alice", "secret")
        );
        assert_eq!(
            parse_basic_auth(" alice:secret ").unwrap(),
            ("alice", "secret")
        );
        assert_eq!(parse_basic_auth("alice:").unwrap(), ("alice", ""));
        assert_eq!(parse_basic_auth("alice:pa:ss").unwrap(), ("alice", "pa:ss"));

        for auth in [
            "",
            "   ",
            "alice",
            ":secret",
            "alice\n:secret",
            "alice:sec\nret",
        ] {
            assert!(
                parse_basic_auth(auth).is_err(),
                "auth {auth:?} should be rejected"
            );
        }
    }

    #[test]
    fn cli_crawl_defaults_and_options() {
        let args = parse_crawl(&[]).expect("default crawl args should parse");
        assert_eq!(args.depth, 1);
        assert_eq!(args.limit, 20);
        assert!(!args.allow_external);
        assert_eq!(args.format, "json");
        assert!(args.output.is_none());
        assert_eq!(args.concurrency, 4);
        assert_eq!(args.http.timeout, 30);
        assert!(!args.http.obey_robots);

        let args = parse_crawl(&[
            "--depth",
            "3",
            "--limit",
            "200",
            "--allow-external",
            "--format",
            "jsonl",
            "--output",
            "/tmp/out.jsonl",
            "--concurrency",
            "8",
            "--timeout",
            "5",
            "--user-agent",
            "ua",
            "--header",
            "X-Test: 1",
            "--cookie",
            "a=b",
            "--proxy",
            "http://127.0.0.1:8080",
            "--max-redirects",
            "2",
            "--retries",
            "1",
            "--cache-dir",
            "/tmp/cache",
            "--cache-ttl",
            "10",
            "--no-cache",
            "--obey-robots",
        ])
        .expect("crawl options should parse");
        assert_eq!(args.depth, 3);
        assert_eq!(args.limit, 200);
        assert!(args.allow_external);
        assert_eq!(args.format, "jsonl");
        assert_eq!(
            args.output.as_deref(),
            Some(std::path::Path::new("/tmp/out.jsonl"))
        );
        assert_eq!(args.concurrency, 8);
        assert_eq!(args.http.timeout, 5);
        assert_eq!(args.http.user_agent.as_deref(), Some("ua"));
        assert_eq!(args.http.headers, vec!["X-Test: 1"]);
        assert_eq!(args.http.cookies, vec!["a=b"]);
        assert_eq!(args.http.proxy.as_deref(), Some("http://127.0.0.1:8080"));
        assert_eq!(args.http.max_redirects, 2);
        assert_eq!(args.http.retries, 1);
        assert_eq!(
            args.http.cache_dir.as_deref(),
            Some(std::path::Path::new("/tmp/cache"))
        );
        assert_eq!(args.http.cache_ttl, 10);
        assert!(args.http.no_cache);
        assert!(args.http.obey_robots);
    }

    #[test]
    fn cli_rejects_out_of_range_crawl_options() {
        assert!(parse_crawl(&["--depth", "4"]).is_err());
        assert!(parse_crawl(&["--depth", "-1"]).is_err());
        assert!(parse_crawl(&["--limit", "0"]).is_err());
        assert!(parse_crawl(&["--limit", "201"]).is_err());
        assert!(parse_crawl(&["--concurrency", "0"]).is_err());
        assert!(parse_crawl(&["--concurrency", "65"]).is_err());
    }

    #[test]
    fn crawl_url_helpers_filter_and_normalize() {
        let base = Url::parse("https://example.com/dir/page").unwrap();
        let same = Url::parse("https://example.com/other#frag").unwrap();
        let clipped = parse_http_url(same.as_str()).unwrap();
        assert_eq!(clipped.as_str(), "https://example.com/other");
        assert!(is_same_origin(&base, &same));
        assert!(!is_same_origin(
            &base,
            &Url::parse("http://example.com/other").unwrap()
        ));
        assert!(!is_same_origin(
            &base,
            &Url::parse("https://example.com:8443/other").unwrap()
        ));
        assert!(!is_same_origin(
            &base,
            &Url::parse("https://other.example/other").unwrap()
        ));

        assert!(is_skipped_file_url(
            &Url::parse("https://example.com/files/report.PDF").unwrap()
        ));
        assert!(is_skipped_file_url(
            &Url::parse("https://example.com/image.png?size=large").unwrap()
        ));
        assert!(is_skipped_file_url(
            &Url::parse("https://example.com/archive.zip").unwrap()
        ));
        assert!(!is_skipped_file_url(
            &Url::parse("https://example.com/page.html").unwrap()
        ));
        assert!(!is_skipped_file_url(
            &Url::parse("https://example.com/page").unwrap()
        ));

        assert!(is_html_content_type("text/html"));
        assert!(is_html_content_type("Text/HTML; charset=utf-8"));
        assert!(is_html_content_type("application/xhtml+xml"));
        assert!(!is_html_content_type("application/json"));
        assert!(!is_html_content_type(""));
    }
}
