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
