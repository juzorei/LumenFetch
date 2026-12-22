mod extract;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use reqwest::header::{HeaderName, HeaderValue, COOKIE};
use reqwest::redirect::Policy;
use serde_json::json;
use std::time::Duration;
use url::Url;

const DEFAULT_MAX_REDIRECTS: u32 = 10;
const MAX_REDIRECTS_LIMIT: i64 = 20;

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
}

#[derive(Debug, Args)]
struct FetchArgs {
    url: String,
    /// Output format: markdown, text, html or json.
    #[arg(long, default_value = "markdown")]
    format: String,
    /// HTTP timeout in seconds.
    #[arg(long, default_value_t = 30)]
    timeout: u64,
    /// Custom User-Agent.
    #[arg(long)]
    user_agent: Option<String>,
    /// Extra request header, e.g. --header "Accept-Language: en".
    #[arg(long = "header")]
    headers: Vec<String>,
    /// Truncate markdown/text output to this many characters.
    #[arg(long)]
    max_chars: Option<usize>,
    /// Respect robots.txt Disallow rules (basic parser).
    #[arg(long)]
    obey_robots: bool,
    /// Prefer article/main content for markdown and text.
    #[arg(long)]
    main: bool,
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
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Fetch(args) => {
            let output = fetch(args).await?;
            print!("{output}");
            if !output.ends_with('\n') {
                println!();
            }
        }
    }
    Ok(())
}

async fn fetch(args: FetchArgs) -> Result<String> {
    let url = Url::parse(&args.url).with_context(|| format!("invalid URL {:?}", args.url))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("only http and https URLs are supported");
    }
    let user_agent = args
        .user_agent
        .clone()
        .unwrap_or_else(|| format!("lumenfetch/{}", env!("CARGO_PKG_VERSION")));
    let cookie_header = build_cookie_header(&args.cookies)?;
    let basic_auth = args
        .basic_auth
        .as_deref()
        .map(parse_basic_auth)
        .transpose()?;

    let mut client_builder = reqwest::Client::builder()
        .user_agent(user_agent)
        .timeout(Duration::from_secs(args.timeout.max(1)))
        .redirect(redirect_policy(args.max_redirects));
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

    if args.obey_robots {
        let origin = format!(
            "{}://{}",
            url.scheme(),
            url.host_str().ok_or_else(|| anyhow!("URL has no host"))?
        );
        let robots_url = format!("{origin}/robots.txt");
        if let Ok(response) = client.get(&robots_url).send().await {
            if response.status().is_success() {
                let txt = response.text().await.unwrap_or_default();
                if !robots_allows(&txt, url.path()) {
                    bail!("robots.txt disallows fetching {}", url.path());
                }
            }
        }
    }

    let mut request = client.get(url.clone());
    for raw in &args.headers {
        let (name, value) = raw
            .split_once(':')
            .ok_or_else(|| anyhow!("header must be in 'Name: value' form: {raw:?}"))?;
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .with_context(|| format!("invalid header name {name:?}"))?;
        let value = HeaderValue::from_str(value.trim())
            .with_context(|| format!("invalid header value for {name}"))?;
        request = request.header(name, value);
    }
    if let Some(cookie) = cookie_header {
        request = request.header(COOKIE, cookie);
    }
    if let Some((user, pass)) = basic_auth {
        request = request.basic_auth(user, Some(pass));
    }

    let response = request.send().await.with_context(|| match &proxy_label {
        Some(proxy) => format!("request to {} via proxy {proxy} failed", args.url),
        None => format!("request to {} failed", args.url),
    })?;
    let status = response.status();
    if !status.is_success() {
        bail!("HTTP {status} for {}", args.url);
    }
    let final_url = response.url().to_string();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = response
        .text()
        .await
        .with_context(|| "failed to read response body")?;

    let format = args.format.to_ascii_lowercase();
    let output = match format.as_str() {
        "html" => body,
        "text" => {
            let extracted = extract::extract_with_options(&body, &final_url, args.main);
            truncate_chars(extracted.text, args.max_chars)
        }
        "markdown" | "md" => {
            let extracted = extract::extract_with_options(&body, &final_url, args.main);
            truncate_chars(extracted.markdown, args.max_chars)
        }
        "json" => {
            let extracted = extract::extract_with_options(&body, &final_url, args.main);
            serde_json::to_string_pretty(&json!({
                "url": args.url,
                "final_url": final_url,
                "status": status.as_u16(),
                "content_type": content_type,
                "extracted": extracted,
            }))?
        }
        other => bail!("unsupported format {other:?}; expected markdown, text, html or json"),
    };
    Ok(output)
}

fn redirect_policy(max_redirects: u32) -> Policy {
    if max_redirects == 0 {
        Policy::none()
    } else {
        Policy::limited(max_redirects as usize)
    }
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
        }
    }

    #[test]
    fn cli_http_option_defaults() {
        let args = parse_fetch(&[]).expect("default args should parse");
        assert_eq!(args.max_redirects, DEFAULT_MAX_REDIRECTS);
        assert_eq!(args.max_redirects, 10);
        assert!(args.proxy.is_none());
        assert!(args.cookies.is_empty());
        assert!(args.basic_auth.is_none());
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
        assert_eq!(args.proxy.as_deref(), Some("socks5://127.0.0.1:1080"));
        assert_eq!(args.cookies, vec!["session=abc", "theme=dark"]);
        assert_eq!(args.max_redirects, 0);
        assert_eq!(args.basic_auth.as_deref(), Some("alice:secret"));

        let upper = parse_fetch(&["--max-redirects", "20"]).expect("20 should be accepted");
        assert_eq!(upper.max_redirects, 20);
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
}
