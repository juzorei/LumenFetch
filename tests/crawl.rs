use std::collections::HashSet;
use std::process::Command;

use serde_json::Value;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_lumenfetch");

fn html(title: &str, body: &str) -> String {
    format!(
        "<!doctype html><html><head><title>{title}</title><meta name=\"description\" content=\"desc {title}\"></head><body>{body}</body></html>"
    )
}

async fn start_site() -> MockServer {
    let server = MockServer::start().await;
    let root = html(
        "Root",
        r#"<p>Root page</p>
           <a href="/a">A</a>
           <a href="/b">B</a>
           <a href="https://external.invalid/x">External</a>
           <a href="mailto:test@example.com">Mail</a>"#,
    );
    let a = html(
        "Page A",
        r#"<p>Page A body</p><a href="/c">C</a><a href="/raw">Raw</a><a href="/img.png">Image</a>"#,
    );
    let b = html("Page B", r#"<p>Page B body</p><a href="/a">A again</a>"#);
    let c = html("Page C", r#"<p>Page C body</p>"#);

    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(html_response(&root))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/a"))
        .respond_with(html_response(&a))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/b"))
        .respond_with(html_response(&b))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/c"))
        .respond_with(html_response(&c))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/raw"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(b"PNG".to_vec(), "image/png"))
        .mount(&server)
        .await;
    server
}

fn html_response(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "text/html; charset=utf-8")
}

fn crawl(server: &MockServer, extra: &[&str]) -> std::process::Output {
    Command::new(BIN)
        .arg("crawl")
        .arg(format!("{}/", server.uri()))
        .args(extra)
        .output()
        .expect("run lumenfetch crawl")
}

fn page_urls(report: &Value) -> Vec<String> {
    report["pages"]
        .as_array()
        .expect("pages array")
        .iter()
        .map(|page| page["url"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn crawl_respects_depth_limit_and_same_origin() {
    let server = start_site().await;

    let output = crawl(
        &server,
        &[
            "--depth",
            "1",
            "--limit",
            "10",
            "--format",
            "json",
            "--retries",
            "0",
        ],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("json report");
    assert_eq!(report["start_url"], format!("{}/", server.uri()));
    let urls: HashSet<String> = page_urls(&report).into_iter().collect();
    assert_eq!(urls.len(), 3, "report: {report}");
    assert!(urls.contains(&format!("{}/", server.uri())));
    assert!(urls.contains(&format!("{}/a", server.uri())));
    assert!(urls.contains(&format!("{}/b", server.uri())));
    assert!(!urls.iter().any(|url| url.contains("external.invalid")));

    let output = crawl(
        &server,
        &[
            "--depth",
            "2",
            "--limit",
            "10",
            "--format",
            "json",
            "--retries",
            "0",
        ],
    );
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    let pages = report["pages"].as_array().unwrap();
    let urls: HashSet<String> = page_urls(&report).into_iter().collect();
    assert!(urls.contains(&format!("{}/c", server.uri())));
    assert!(urls.contains(&format!("{}/raw", server.uri())));
    assert!(!urls.contains(&format!("{}/img.png", server.uri())));
    let raw = pages
        .iter()
        .find(|page| page["url"] == format!("{}/raw", server.uri()))
        .expect("non-html page entry");
    assert_eq!(raw["skipped"], "non-html");

    let output = crawl(
        &server,
        &[
            "--depth",
            "2",
            "--limit",
            "3",
            "--format",
            "json",
            "--retries",
            "0",
        ],
    );
    assert!(output.status.success());
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn crawl_checks_each_redirect_before_fetching_the_target() {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    Mock::given(path("/robots.txt"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string("User-agent: *\nDisallow: /blocked"),
        )
        .mount(&server)
        .await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/blocked"))
        .mount(&server)
        .await;
    Mock::given(path("/blocked"))
        .respond_with(ResponseTemplate::new(303).insert_header("Location", target.uri()))
        .mount(&server)
        .await;
    Mock::given(path("/"))
        .respond_with(html_response(&html("Remote", "<a href='/next'>Next</a>")))
        .mount(&target)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().to_str().unwrap();
    let output = crawl(&server, &["--obey-robots", "--allow-external"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["skipped"], "robots.txt");
    assert!(!server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|req| req.url.path() == "/blocked"));
    let output = crawl(&server, &["--cache-dir", cache]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["skipped"], "external");
    assert!(target.received_requests().await.unwrap().is_empty());
    let output = crawl(
        &server,
        &[
            "--cache-dir",
            cache,
            "--allow-external",
            "--header",
            "X-Test: local",
            "--cookie",
            "fixture=1",
        ],
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["title"], "Remote");
    let remote = target.received_requests().await.unwrap();
    assert_eq!(remote.len(), 2);
    for req in remote {
        assert!(!req.headers.contains_key("x-test"));
        assert!(!req.headers.contains_key("cookie"));
    }
    let output = crawl(&server, &["--cache-dir", cache]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["skipped"], "external");
}

#[tokio::test]
async fn crawl_stops_at_external_redirect_even_before_requesting_robots() {
    let server = MockServer::start().await;
    let target = MockServer::start().await;
    for route in ["/robots.txt", "/"] {
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(301).insert_header("Location", target.uri()))
            .mount(&server)
            .await;
    }
    let output = crawl(&server, &["--obey-robots"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(target.received_requests().await.unwrap().is_empty());
    assert_eq!(report["pages"][0]["skipped"], "external");
}

#[test]
fn crawl_does_not_read_a_truncated_non_html_body() {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).unwrap() > 0);
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\nPNG").unwrap();
    });
    let output = Command::new(BIN)
        .args(["crawl", &url, "--retries", "0"])
        .output()
        .unwrap();
    worker.join().unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["skipped"], "non-html", "{report}");
    assert_eq!(report["pages"][0]["status"], 200);
}

#[tokio::test]
async fn non_html_revalidation_evicts_cached_html_without_storing_the_new_body() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().to_str().unwrap();
    Mock::given(path("/"))
        .respond_with(html_response(&html("Old", "cached")).insert_header("ETag", "\"old\""))
        .mount(&server)
        .await;
    let output = crawl(&server, &["--cache-dir", cache]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["title"], "Old");
    server.reset().await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string("plain text"))
        .mount(&server)
        .await;
    for ttl in ["0", "3600"] {
        let output = crawl(&server, &["--cache-dir", cache, "--cache-ttl", ttl]);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["pages"][0]["skipped"], "non-html", "{report}");
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].headers["if-none-match"], "\"old\"");
    assert!(!requests[1].headers.contains_key("if-none-match"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn non_html_metadata_on_304_invalidates_the_html_entry() {
    let server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().to_str().unwrap();
    Mock::given(path("/"))
        .respond_with(html_response(&html("Previous", "cached")).insert_header("ETag", "\"v1\""))
        .mount(&server)
        .await;
    assert!(crawl(&server, &["--cache-dir", cache]).status.success());
    server.reset().await;
    Mock::given(path("/"))
        .respond_with(
            ResponseTemplate::new(304)
                .insert_header("ETag", "\"v1\"")
                .insert_header("Content-Type", "text/plain"),
        )
        .mount(&server)
        .await;
    let output = crawl(&server, &["--cache-dir", cache, "--cache-ttl", "0"]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["skipped"], "non-html", "{report}");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn only_fetch_caches_non_html_responses() {
    let server = MockServer::start().await;
    Mock::given(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string("plain text"))
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().to_str().unwrap();
    let output = crawl(&server, &["--cache-dir", cache]);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["pages"][0]["skipped"], "non-html");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let output = Command::new(BIN)
        .args([
            "fetch",
            &server.uri(),
            "--cache-dir",
            cache,
            "--format",
            "html",
        ])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        "plain text"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn crawl_writes_jsonl_and_output_file() {
    let server = start_site().await;

    let output = crawl(
        &server,
        &[
            "--depth",
            "0",
            "--limit",
            "5",
            "--format",
            "jsonl",
            "--retries",
            "0",
        ],
    );
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(lines.len(), 1);
    let page: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(page["title"], "Root");
    assert_eq!(page["depth"], 0);

    let dir = tempfile::tempdir().unwrap();
    let output_path = dir.path().join("nested").join("crawl.json");
    let output = crawl(
        &server,
        &[
            "--depth",
            "1",
            "--format",
            "json",
            "--output",
            output_path.to_str().unwrap(),
            "--retries",
            "0",
        ],
    );
    assert!(output.status.success());
    let written: Value = serde_json::from_slice(&std::fs::read(&output_path).unwrap()).unwrap();
    assert_eq!(written["pages"].as_array().unwrap().len(), 3);
}
