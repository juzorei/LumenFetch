use std::ffi::OsStr;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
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

#[tokio::test]
async fn fragments_share_a_cache_entry_and_its_validators() {
    let server = MockServer::start().await;
    let (_, responder) = sequenced_responses(vec![cached_response(), ResponseTemplate::new(304)]);
    Mock::given(path("/page"))
        .respond_with(responder)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().to_str().unwrap();
    let url = format!("{}/page?q=1", server.uri());
    for (fragment, ttl) in [("#first", "3600"), ("", "3600"), ("#second", "0")] {
        let requested = format!("{url}{fragment}");
        let output = run_fetch([
            "--cache-dir",
            cache,
            "--cache-ttl",
            ttl,
            "--format",
            "json",
            &requested,
        ]);
        assert!(output.status.success(), "{}", stderr(&output));
        let page: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(page["url"], requested);
        assert_eq!(page["final_url"], url);
        assert_eq!(page["extracted"]["title"], "Cache Page");
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].headers["if-none-match"], ETAG_V1);
    assert_eq!(requests[1].headers["if-modified-since"], LAST_MODIFIED_V1);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn a_304_weakly_compares_single_request_and_response_etags() {
    let server = MockServer::start().await;
    let (_, responder) = sequenced_responses(vec![
        cached_response(),
        ResponseTemplate::new(304).insert_header("ETag", ETAG_V1),
        ResponseTemplate::new(304).insert_header("ETag", "W/\"v1\""),
        ResponseTemplate::new(304).insert_header("ETag", ETAG_V1),
        ResponseTemplate::new(304).insert_header("ETag", "W/\"V1\""),
    ]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let args = [
        "--cache-dir",
        dir.path().to_str().unwrap(),
        "--cache-ttl",
        "0",
        &url,
    ];
    assert!(run_fetch(args).status.success());
    for condition in [
        "If-None-Match: W/\"v1\"",
        "If-None-Match: \"v1\"",
        "If-None-Match: \"v1\"",
    ] {
        let output = run_fetch(args.into_iter().chain(["--header", condition]));
        assert!(
            stdout(&output).contains("Cached heading"),
            "{}",
            stderr(&output)
        );
    }
    let output = run_fetch(args);
    assert!(stderr(&output).contains("304"), "{}", stdout(&output));
    assert!(output.stdout.is_empty());
}

#[tokio::test]
async fn a_304_cannot_hide_a_conflicting_or_ambiguous_response_etag() {
    let server = MockServer::start().await;
    let (_, responder) = sequenced_responses(vec![
        cached_response(),
        ResponseTemplate::new(304).insert_header("ETag", "\"другая\"".as_bytes()),
        ResponseTemplate::new(304)
            .append_header("ETag", ETAG_V1)
            .append_header("ETag", "\"v2\""),
    ]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let args = [
        "--cache-dir",
        dir.path().to_str().unwrap(),
        "--cache-ttl",
        "0",
        &url,
    ];
    assert!(run_fetch(args).status.success());
    for _ in 0..2 {
        let output = run_fetch(args);
        assert!(stderr(&output).contains("304"), "{}", stdout(&output));
        assert!(output.stdout.is_empty());
    }
}

#[tokio::test]
async fn foreign_or_ambiguous_validators_never_refresh_a_cached_body() {
    let server = MockServer::start().await;
    let (_, responder) = sequenced_responses(vec![
        cached_response(),
        ResponseTemplate::new(304).insert_header("ETag", "\"v2\""),
        ResponseTemplate::new(304),
    ]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let args = [
        "--cache-dir",
        dir.path().to_str().unwrap(),
        "--cache-ttl",
        "0",
        &url,
    ];
    assert!(run_fetch(args).status.success());
    let file = std::fs::read_dir(dir.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let original = std::fs::read(&file).unwrap();
    for conditions in [
        vec!["--header", "If-None-Match: \"v2\""],
        vec![
            "--header",
            "If-Modified-Since: Thu, 22 Oct 2015 07:28:00 GMT",
        ],
        vec!["--header", "If-None-Match: *"],
        vec!["--header", "If-None-Match: \"v1\", \"v2\""],
        vec![
            "--header",
            "If-None-Match: \"v1\"",
            "--header",
            "If-None-Match: \"v2\"",
        ],
        vec![
            "--header",
            "If-None-Match: \"v2\"",
            "--header",
            "If-Modified-Since: Wed, 21 Oct 2015 07:28:00 GMT",
        ],
    ] {
        let output = run_fetch(args.into_iter().chain(conditions));
        assert!(
            !output.status.success(),
            "unexpected body: {}",
            stdout(&output)
        );
        assert!(stderr(&output).contains("304"));
        assert!(output.stdout.is_empty());
        assert_eq!(std::fs::read(&file).unwrap(), original);
    }
    for condition in [
        "If-None-Match: \"v1\"",
        "If-Modified-Since: Wed, 21 Oct 2015 07:28:00 GMT",
    ] {
        let output = run_fetch(args.into_iter().chain(["--header", condition]));
        assert!(
            stdout(&output).contains("Cached heading"),
            "{}",
            stderr(&output)
        );
    }
}

#[tokio::test]
async fn a_304_requires_a_sent_validator_and_consistent_response_metadata() {
    let server = MockServer::start().await;
    let (_, responder) = sequenced_responses(vec![
        html_response(HTML_V1),
        ResponseTemplate::new(304),
        html_response(HTML_V2).insert_header("Last-Modified", LAST_MODIFIED_V1),
        ResponseTemplate::new(304),
        ResponseTemplate::new(304).insert_header("Last-Modified", "Thu, 22 Oct 2015 07:28:00 GMT"),
        cached_response(),
        ResponseTemplate::new(304).insert_header("ETag", "\"v2\""),
    ]);
    Mock::given(method("GET"))
        .respond_with(responder)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let url = server.uri();
    let args = [
        "--cache-dir",
        dir.path().to_str().unwrap(),
        "--cache-ttl",
        "0",
        &url,
    ];
    assert!(run_fetch(args).status.success());
    assert!(stderr(&run_fetch(args)).contains("304"));
    assert!(run_fetch(args).status.success());
    assert!(stdout(&run_fetch(args)).contains("Fresh response"));
    assert!(stderr(&run_fetch(args)).contains("304"));
    assert!(run_fetch(args).status.success());
    assert!(stderr(&run_fetch(args)).contains("304"));
}

#[tokio::test]
async fn unversioned_windows_1251_cache_is_refetched_without_legacy_validators() {
    use sha2::{Digest, Sha256};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(|request: &Request| {
            if request.headers.contains_key("if-none-match")
                || request.headers.contains_key("if-modified-since")
            {
                return ResponseTemplate::new(304);
            }
            ResponseTemplate::new(200)
                .insert_header("ETag", ETAG_V1)
                .set_body_raw(
                    b"<p>\xcf\xf0\xe8\xe2\xe5\xf2</p>".to_vec(),
                    "text/html; charset=windows-1251",
                )
        })
        .mount(&server)
        .await;
    let url = format!("{}/", server.uri());
    let key = Sha256::digest(format!("GET\n{url}"));
    let legacy = serde_json::json!({
        "status": 200, "content_type": "text/html; charset=windows-1251", "final_url": url,
        "etag": ETAG_V1, "last_modified": LAST_MODIFIED_V1, "fetched_at": u64::MAX,
        "body": "<p>������</p>"
    });
    for ttl in ["0", "3600"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(format!("{key:x}.json")), legacy.to_string()).unwrap();
        for _ in 0..2 {
            let output = run_fetch([
                "--format",
                "html",
                "--cache-dir",
                dir.path().to_str().unwrap(),
                "--cache-ttl",
                ttl,
                &url,
            ]);
            assert_eq!(
                stdout(&output).trim_end(),
                "<p>Привет</p>",
                "{}",
                stderr(&output)
            );
        }
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].headers["if-none-match"], ETAG_V1);
}

#[tokio::test]
async fn windows_1251_is_decoded_before_caching() {
    let server = MockServer::start().await;
    let bytes = b"<p>\xcf\xf0\xe8\xe2\xe5\xf2</p>";
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(bytes.to_vec(), "text/html; charset=windows-1251"),
        )
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let output = run_fetch([
            "--format",
            "html",
            "--cache-dir",
            dir.path().to_str().unwrap(),
            &server.uri(),
        ]);
        assert_eq!(stdout(&output).trim_end(), "<p>Привет</p>");
    }
}

#[tokio::test]
async fn redirects_share_one_timeout_and_retry_starts_a_new_budget() {
    let server = MockServer::start().await;
    let delay = Duration::from_millis(800);
    Mock::given(path("/"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "/slow")
                .set_delay(delay),
        )
        .mount(&server)
        .await;
    Mock::given(path("/slow"))
        .respond_with(html_response(HTML_V1).set_delay(delay))
        .mount(&server)
        .await;

    let url = server.uri();
    let output = run_fetch(["--timeout", "1", "--retries", "0", &url]);
    assert!(
        !output.status.success(),
        "unexpected response: {}",
        stdout(&output)
    );
    assert!(stderr(&output).contains("timed out"), "{}", stderr(&output));
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    let output = run_fetch([
        "--timeout",
        "1",
        "--retries",
        "1",
        "--retry-delay-ms",
        "0",
        &url,
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("Cached heading"));
    assert_eq!(server.received_requests().await.unwrap().len(), 5);
}

#[tokio::test]
async fn robots_redirects_share_a_separate_timeout() {
    let server = MockServer::start().await;
    let delay = Duration::from_millis(800);
    Mock::given(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", "/rules")
                .set_delay(delay),
        )
        .mount(&server)
        .await;
    Mock::given(path("/rules"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("User-agent: *\nDisallow: /\n")
                .set_delay(delay),
        )
        .mount(&server)
        .await;
    Mock::given(path("/"))
        .respond_with(html_response(HTML_V1))
        .mount(&server)
        .await;

    // Unreadable rules are treated as empty, leaving the page its full timeout.
    let output = run_fetch([
        "--obey-robots",
        "--timeout",
        "1",
        "--retries",
        "0",
        &server.uri(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("Cached heading"));
}

#[tokio::test]
async fn cross_origin_robots_wait_is_not_charged_to_page_redirects() {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", target.uri()))
        .mount(&server)
        .await;
    Mock::given(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("User-agent: *\nDisallow: /private\n")
                .set_delay(Duration::from_millis(650)),
        )
        .mount(&target)
        .await;
    Mock::given(path("/"))
        .respond_with(html_response(HTML_V1).set_delay(Duration::from_millis(650)))
        .mount(&target)
        .await;
    let output = run_fetch([
        "--timeout",
        "1",
        "--retries",
        "0",
        "--obey-robots",
        &server.uri(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("Cached heading"));
}

#[tokio::test]
async fn utf8_redirect_locations_are_followed_for_pages_and_robots() {
    let server = MockServer::start().await;
    Mock::given(path("/robots.txt"))
        .respond_with(ResponseTemplate::new(301).insert_header("Location", "/правила".as_bytes()))
        .mount(&server)
        .await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/новости".as_bytes()))
        .mount(&server)
        .await;
    let rules = url::Url::parse(&format!("{}/правила", server.uri())).unwrap();
    let news = url::Url::parse(&format!("{}/новости", server.uri())).unwrap();
    Mock::given(path(rules.path()))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /blocked\n"),
        )
        .mount(&server)
        .await;
    Mock::given(path(news.path()))
        .respond_with(html_response(HTML_V1))
        .mount(&server)
        .await;

    let output = run_fetch(["--obey-robots", &server.uri()]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("Cached heading"));
    let requests = server.received_requests().await.unwrap();
    let paths: Vec<_> = requests.iter().map(|req| req.url.path()).collect();
    assert_eq!(paths, ["/robots.txt", rules.path(), "/", news.path()]);
}

#[tokio::test]
async fn fetch_checks_robots_before_following_a_redirect_to_another_origin() {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    Mock::given(path("/"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/blocked", target.uri())),
        )
        .mount(&server)
        .await;
    Mock::given(path("/robots.txt"))
        .respond_with(ResponseTemplate::new(301).insert_header("Location", "/rules"))
        .mount(&target)
        .await;
    Mock::given(path("/rules"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /blocked\n"),
        )
        .mount(&target)
        .await;
    Mock::given(path("/blocked"))
        .respond_with(html_response(HTML_V1))
        .mount(&target)
        .await;
    let output = run_fetch(["--obey-robots", &server.uri()]);
    assert!(
        stderr(&output).contains("robots.txt"),
        "{}",
        stdout(&output)
    );
    let requests = target.received_requests().await.unwrap();
    let paths: Vec<_> = requests.iter().map(|req| req.url.path()).collect();
    assert_eq!(paths, ["/robots.txt", "/rules"]);
}

#[tokio::test]
async fn redirects_enforce_the_limit_and_do_not_forward_user_headers_cross_origin() {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(307).insert_header("Location", "step"))
        .mount(&server)
        .await;
    Mock::given(path("/step"))
        .respond_with(ResponseTemplate::new(308).insert_header("Location", target.uri()))
        .mount(&server)
        .await;
    let (_, responder) =
        sequenced_responses(vec![ResponseTemplate::new(503), html_response(HTML_V1)]);
    Mock::given(path("/"))
        .respond_with(responder)
        .mount(&target)
        .await;
    for limit in ["0", "1"] {
        let output = run_fetch(["--max-redirects", limit, &server.uri()]);
        assert!(!output.status.success());
        assert!(target.received_requests().await.unwrap().is_empty());
    }
    let output = run_fetch([
        "--max-redirects",
        "2",
        "--obey-robots",
        "--retries",
        "1",
        "--retry-delay-ms",
        "0",
        "--header",
        "X-Test: local",
        "--header",
        "If-None-Match: \"local\"",
        "--cookie",
        "fixture=1",
        "--basic-auth",
        "test:test",
        &server.uri(),
    ]);
    assert!(output.status.success(), "{}", stderr(&output));
    let requests = server.received_requests().await.unwrap();
    let step = requests
        .iter()
        .rev()
        .find(|req| req.url.path() == "/step")
        .unwrap();
    let remote = target.received_requests().await.unwrap();
    assert_eq!(remote.iter().filter(|req| req.url.path() == "/").count(), 2);
    for name in ["x-test", "cookie", "authorization", "if-none-match"] {
        assert!(step.headers.contains_key(name));
        for req in remote.iter().chain(
            requests
                .iter()
                .filter(|req| req.url.path() == "/robots.txt"),
        ) {
            assert!(
                !req.headers.contains_key(name),
                "forwarded {name} to {}",
                req.url
            );
        }
    }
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
