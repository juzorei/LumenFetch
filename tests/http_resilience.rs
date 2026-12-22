use std::ffi::OsStr;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const HTML_V1: &str = r#"<!doctype html>
<html lang="en">
<head><title>Cache Page</title></head>
<body>
<nav>Navigation</nav>
<main>
<h1>Cached heading</h1>
<p>Hello <strong>cache</strong> and <a href="/next">next</a>.</p>
</main>
</body>
</html>"#;
const HTML_V2: &str = "<html><body><h1>Fresh response</h1><p>New body.</p></body></html>";
const ETAG_V1: &str = "\"v1\"";
const LAST_MODIFIED_V1: &str = "Wed, 21 Oct 2015 07:28:00 GMT";

fn html_response(body: &'static str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/html; charset=utf-8")
}

fn cached_response() -> ResponseTemplate {
    html_response(HTML_V1)
        .insert_header("ETag", ETAG_V1)
        .insert_header("Last-Modified", LAST_MODIFIED_V1)
}

fn sequenced_responses(
    responses: Vec<ResponseTemplate>,
) -> (
    Arc<AtomicUsize>,
    impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
) {
    assert!(
        !responses.is_empty(),
        "a response sequence must not be empty"
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let responder = move |_request: &Request| {
        let index = counter.fetch_add(1, Ordering::SeqCst);
        responses
            .get(index)
            .cloned()
            .unwrap_or_else(|| responses.last().cloned().expect("sequence is non-empty"))
    };
    (calls, responder)
}

fn run_fetch<I, S>(args: I) -> Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    Command::new(env!("CARGO_BIN_EXE_lumenfetch"))
        .arg("fetch")
        .args(args)
        .output()
        .expect("lumenfetch binary should run")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout should be UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr should be UTF-8")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_on_503_then_succeeds() {
    let server = MockServer::start().await;
    let (calls, responder) =
        sequenced_responses(vec![ResponseTemplate::new(503), html_response(HTML_V1)]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let url = format!("{}/retry", server.uri());
    let output = run_fetch([
        "--retries",
        "2",
        "--retry-delay-ms",
        "1",
        "--format",
        "markdown",
        url.as_str(),
    ]);

    assert!(output.status.success(), "fetch failed: {}", stderr(&output));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(stdout(&output).contains("# Cached heading"));
    let received = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    assert_eq!(received.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stops_retrying_after_limit() {
    let server = MockServer::start().await;
    let (calls, responder) = sequenced_responses(vec![ResponseTemplate::new(503)]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let url = format!("{}/unavailable", server.uri());
    let output = run_fetch(["--retries", "2", "--retry-delay-ms", "1", url.as_str()]);

    assert!(!output.status.success());
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(stderr(&output).contains("HTTP 503"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn does_not_retry_404() {
    let server = MockServer::start().await;
    let (calls, responder) = sequenced_responses(vec![ResponseTemplate::new(404)]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let url = format!("{}/missing", server.uri());
    let output = run_fetch(["--retries", "2", "--retry-delay-ms", "1", url.as_str()]);

    assert!(!output.status.success());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(stderr(&output).contains("HTTP 404"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retries_429_and_honors_retry_after() {
    let server = MockServer::start().await;
    let (calls, responder) = sequenced_responses(vec![
        ResponseTemplate::new(429).insert_header("Retry-After", "1"),
        html_response(HTML_V1),
    ]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let url = format!("{}/limited", server.uri());
    let started = Instant::now();
    let output = run_fetch([
        "--retries",
        "2",
        "--retry-delay-ms",
        "1",
        "--format",
        "markdown",
        url.as_str(),
    ]);
    let elapsed = started.elapsed();

    assert!(output.status.success(), "fetch failed: {}", stderr(&output));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(
        elapsed >= Duration::from_millis(900),
        "expected Retry-After delay of about one second, got {elapsed:?}"
    );
    assert!(stdout(&output).contains("# Cached heading"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_revalidates_with_etag_and_last_modified_for_all_formats() {
    let server = MockServer::start().await;
    let (calls, responder) =
        sequenced_responses(vec![cached_response(), ResponseTemplate::new(304)]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let cache = tempfile::tempdir().expect("tempdir should be created");
    let cache_dir = cache.path().to_str().expect("temp path should be UTF-8");
    let url = format!("{}/page", server.uri());

    let output = run_fetch([
        "--cache-dir",
        cache_dir,
        "--cache-ttl",
        "0",
        "--format",
        "json",
        url.as_str(),
    ]);
    assert!(
        output.status.success(),
        "json fetch failed: {}",
        stderr(&output)
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout(&output)).expect("json output should parse");
    assert_eq!(parsed["status"].as_u64(), Some(200));
    assert_eq!(parsed["url"].as_str(), Some(url.as_str()));
    assert_eq!(parsed["final_url"].as_str(), Some(url.as_str()));
    assert_eq!(
        parsed["content_type"].as_str(),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(parsed["extracted"]["title"].as_str(), Some("Cache Page"));
    assert!(parsed["extracted"]["markdown"]
        .as_str()
        .expect("markdown should be a string")
        .contains("# Cached heading"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let output = run_fetch([
        "--cache-dir",
        cache_dir,
        "--cache-ttl",
        "0",
        "--format",
        "markdown",
        url.as_str(),
    ]);
    assert!(
        output.status.success(),
        "markdown fetch failed: {}",
        stderr(&output)
    );
    let markdown = stdout(&output);
    assert!(markdown.contains("# Cached heading"));
    assert!(markdown.contains("**cache**"));
    assert!(markdown.contains(&format!("[next]({}/next)", server.uri())));
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let output = run_fetch([
        "--cache-dir",
        cache_dir,
        "--cache-ttl",
        "0",
        "--format",
        "text",
        url.as_str(),
    ]);
    assert!(
        output.status.success(),
        "text fetch failed: {}",
        stderr(&output)
    );
    assert!(stdout(&output).contains("Hello cache and next."));
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let output = run_fetch([
        "--cache-dir",
        cache_dir,
        "--cache-ttl",
        "0",
        "--format",
        "html",
        url.as_str(),
    ]);
    assert!(
        output.status.success(),
        "html fetch failed: {}",
        stderr(&output)
    );
    assert_eq!(stdout(&output).trim_end(), HTML_V1);
    assert_eq!(calls.load(Ordering::SeqCst), 4);

    let received = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    assert_eq!(received.len(), 4);
    assert!(received[0].headers.get("if-none-match").is_none());
    assert!(received[0].headers.get("if-modified-since").is_none());
    for request in &received[1..] {
        assert_eq!(
            request
                .headers
                .get("if-none-match")
                .and_then(|value| value.to_str().ok()),
            Some(ETAG_V1)
        );
        assert_eq!(
            request
                .headers
                .get("if-modified-since")
                .and_then(|value| value.to_str().ok()),
            Some(LAST_MODIFIED_V1)
        );
    }

    let cache_files = std::fs::read_dir(cache.path())
        .expect("cache dir should be readable")
        .count();
    assert_eq!(cache_files, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_serves_fresh_entry_without_network() {
    let server = MockServer::start().await;
    let (calls, responder) = sequenced_responses(vec![cached_response()]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let cache = tempfile::tempdir().expect("tempdir should be created");
    let cache_dir = cache.path().to_str().expect("temp path should be UTF-8");
    let url = format!("{}/cached", server.uri());

    let first = run_fetch([
        "--cache-dir",
        cache_dir,
        "--format",
        "markdown",
        url.as_str(),
    ]);
    assert!(
        first.status.success(),
        "first fetch failed: {}",
        stderr(&first)
    );
    assert!(stdout(&first).contains("# Cached heading"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let second = run_fetch(["--cache-dir", cache_dir, "--format", "html", url.as_str()]);
    assert!(
        second.status.success(),
        "second fetch failed: {}",
        stderr(&second)
    );
    assert_eq!(stdout(&second).trim_end(), HTML_V1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let received = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    assert_eq!(received.len(), 1);
    assert!(received[0].headers.get("if-none-match").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_cache_bypasses_cache_without_reading_or_updating_it() {
    let server = MockServer::start().await;
    let (calls, responder) = sequenced_responses(vec![cached_response(), html_response(HTML_V2)]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let cache = tempfile::tempdir().expect("tempdir should be created");
    let cache_dir = cache.path().to_str().expect("temp path should be UTF-8");
    let url = format!("{}/bypass", server.uri());

    let first = run_fetch(["--cache-dir", cache_dir, "--format", "html", url.as_str()]);
    assert!(
        first.status.success(),
        "first fetch failed: {}",
        stderr(&first)
    );
    assert_eq!(stdout(&first).trim_end(), HTML_V1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let bypass = run_fetch([
        "--cache-dir",
        cache_dir,
        "--no-cache",
        "--format",
        "html",
        url.as_str(),
    ]);
    assert!(
        bypass.status.success(),
        "no-cache fetch failed: {}",
        stderr(&bypass)
    );
    assert_eq!(stdout(&bypass).trim_end(), HTML_V2);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let third = run_fetch(["--cache-dir", cache_dir, "--format", "html", url.as_str()]);
    assert!(
        third.status.success(),
        "third fetch failed: {}",
        stderr(&third)
    );
    assert_eq!(stdout(&third).trim_end(), HTML_V1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    let received = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    assert_eq!(received.len(), 2);
    assert!(received[0].headers.get("if-none-match").is_none());
    assert!(received[1].headers.get("if-none-match").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_without_cache_dir_does_not_send_conditional_headers() {
    let server = MockServer::start().await;
    let (calls, responder) = sequenced_responses(vec![cached_response()]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;

    let url = format!("{}/plain", server.uri());
    for _ in 0..2 {
        let output = run_fetch(["--format", "html", url.as_str()]);
        assert!(output.status.success(), "fetch failed: {}", stderr(&output));
        assert_eq!(stdout(&output).trim_end(), HTML_V1);
    }

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let received = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    assert_eq!(received.len(), 2);
    for request in &received {
        assert!(request.headers.get("if-none-match").is_none());
        assert!(request.headers.get("if-modified-since").is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_output_writes_markdown_to_nested_path_without_stdout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(html_response(HTML_V1))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("tempdir should be created");
    let output_path = dir.path().join("nested").join("reports").join("page.md");
    let url = format!("{}/page", server.uri());
    let output = run_fetch([
        "--format",
        "markdown",
        "--output",
        output_path.to_str().expect("temp path should be UTF-8"),
        url.as_str(),
    ]);

    assert!(output.status.success(), "fetch failed: {}", stderr(&output));
    assert!(
        stdout(&output).is_empty(),
        "stdout should be empty when --output is used"
    );
    let written = std::fs::read_to_string(&output_path).expect("output file should be created");
    assert!(written.contains("# Cached heading"));
    assert!(written.contains("**cache**"));
    assert!(written.contains(&format!("[next]({}/next)", server.uri())));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetch_output_writes_json_without_stdout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(html_response(HTML_V1))
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().expect("tempdir should be created");
    let output_path = dir.path().join("page.json");
    let url = format!("{}/page.json", server.uri());
    let output = run_fetch([
        "--format",
        "json",
        "--output",
        output_path.to_str().expect("temp path should be UTF-8"),
        url.as_str(),
    ]);

    assert!(output.status.success(), "fetch failed: {}", stderr(&output));
    assert!(stdout(&output).is_empty());
    let written = std::fs::read(&output_path).expect("output file should be created");
    let parsed: serde_json::Value =
        serde_json::from_slice(&written).expect("written output should be valid JSON");
    assert_eq!(parsed["status"].as_u64(), Some(200));
    assert_eq!(parsed["extracted"]["title"].as_str(), Some("Cache Page"));
    assert!(parsed["extracted"]["markdown"]
        .as_str()
        .expect("markdown should be a string")
        .contains("# Cached heading"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn advertises_compression_encodings() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("plain body"))
        .mount(&server)
        .await;

    let output = run_fetch([server.uri().as_str()]);
    assert!(output.status.success(), "fetch failed: {}", stderr(&output));
    assert!(stdout(&output).contains("plain body"));

    let received = server
        .received_requests()
        .await
        .expect("request recording should be enabled");
    assert_eq!(received.len(), 1);
    let accept_encoding = received[0]
        .headers
        .get("accept-encoding")
        .and_then(|value| value.to_str().ok())
        .expect("request should contain Accept-Encoding");
    let tokens: Vec<String> = accept_encoding
        .split(',')
        .map(|part| {
            part.trim()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
        })
        .collect();
    for expected in ["gzip", "br", "deflate", "zstd"] {
        assert!(
            tokens.iter().any(|token| token == expected),
            "Accept-Encoding {accept_encoding:?} is missing {expected:?}"
        );
    }
}
