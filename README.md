# LumenFetch

[![CI](https://github.com/juzorei/LumenFetch/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/LumenFetch/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Lightweight CLI for fetching web pages and extracting clean Markdown, text, HTML or JSON without a full browser or JavaScript engine.

## Why LumenFetch

- Fast and tiny compared with a full browser.
- Clean Markdown/text output for LLMs, RAG and terminal workflows.
- Structured JSON with title, description, canonical URL, language, links, headings, images, author, published time and reading time.
- Single binary, no runtime dependencies.

## Features

- HTTP/HTTPS fetch with configurable redirect limit, timeout, custom User-Agent, headers, cookies, Basic auth and HTTP(S)/SOCKS proxy.
- Automatic response decompression for `gzip`, `brotli`, `deflate` and `zstd`.
- Retry with exponential backoff for network errors, HTTP `429` and `5xx`; numeric `Retry-After` seconds are honored on `429`.
- Optional on-disk response cache with TTL and conditional revalidation using `ETag` / `Last-Modified`.
- Output formats: `markdown`, `text`, `html`, `json`.
- Breadth-first `crawl` subcommand with depth/page limits, same-origin filtering, concurrency and `json`/`jsonl` reports.
- DOM extraction: title, meta description, canonical, lang, headings, links, images, author, published time, reading time, word count, extracted text, Open Graph, Twitter Card and JSON-LD.
- Markdown conversion for headings, paragraphs, nested ordered/unordered lists, links, images, code blocks with language hints, tables, blockquotes and horizontal rules.
- Write `fetch` or `crawl` output directly to a file with `--output`, creating parent directories automatically.
- Relative URL resolution against the final URL.
- Optional `--main` mode that prefers `article`, `main` or `[role=main]` content.
- Basic `robots.txt` support (`User-agent: *` / `lumenfetch`, `Disallow`).

## Installation

Prebuilt archives are attached to [GitHub Releases](https://github.com/juzorei/LumenFetch/releases) for Linux (`x86_64-unknown-linux-gnu`, `.tar.gz`) and Windows (`x86_64-pc-windows-msvc`, `.zip`), together with a `lumenfetch-vX.Y.Z-SHA256SUMS.txt` checksum file. Extract the archive and place `lumenfetch` (or `lumenfetch.exe`) on your `PATH`.

To build from source with a stable Rust toolchain:

```bash
git clone https://github.com/juzorei/LumenFetch.git
cd LumenFetch
cargo build --release --locked
```

## Quick start

```bash
./target/release/lumenfetch fetch https://example.com --format markdown
./target/release/lumenfetch fetch https://example.com --format json
./target/release/lumenfetch fetch https://example.com --format text --max-chars 500
./target/release/lumenfetch fetch https://example.com --format markdown --output pages/example.md

# Retry transient failures with exponential backoff
./target/release/lumenfetch fetch https://example.com --retries 3

# Cache responses on disk and force revalidation on every call
./target/release/lumenfetch fetch https://example.com --cache-dir .lumenfetch-cache
./target/release/lumenfetch fetch https://example.com --cache-dir .lumenfetch-cache --cache-ttl 0
./target/release/lumenfetch fetch https://example.com --cache-dir .lumenfetch-cache --no-cache

# Through an HTTP proxy with cookies and a custom redirect limit
./target/release/lumenfetch fetch https://example.com \
  --proxy http://127.0.0.1:8080 \
  --cookie "session=abc; theme=dark" \
  --max-redirects 5

# Through a SOCKS5 proxy with Basic auth and redirects disabled
./target/release/lumenfetch fetch https://example.com \
  --proxy socks5h://127.0.0.1:1080 \
  --basic-auth "user:pass" \
  --max-redirects 0

# Crawl a site breadth-first and write a JSON report
./target/release/lumenfetch crawl https://example.com --depth 2 --limit 50 --format json

# Stream one page per line to stdout or save to a nested output file
./target/release/lumenfetch crawl https://example.com --format jsonl --output reports/crawl.jsonl
```

## Options

| Option | Description |
| --- | --- |
| `--format <markdown\|text\|html\|json>` | Output format (default `markdown`) |
| `--timeout <SECONDS>` | HTTP timeout (default 30) |
| `--user-agent <UA>` | Custom User-Agent |
| `--header "Name: value"` | Extra request header (repeatable) |
| `--cookie "name=value; name2=value2"` | Cookie header value (repeatable; multiple values are joined with `; `) |
| `--proxy <URL>` | HTTP(S) or SOCKS proxy: `http://`, `https://`, `socks4://`, `socks4a://`, `socks5://`, `socks5h://` |
| `--max-redirects <N>` | Maximum redirects to follow, `0..=20` (default 10; `0` disables redirects) |
| `--basic-auth <USER:PASS>` | Send HTTP Basic authentication credentials |
| `--retries <N>` | Retry network errors, HTTP `429` and `5xx` up to `N` times, `0..=10` (default 2; `0` disables retries) |
| `--retry-delay-ms <MS>` | Base delay for exponential backoff in milliseconds (default 200, capped at 2000) |
| `--cache-dir <PATH>` | Enable the on-disk HTTP response cache in `PATH` (disabled when omitted) |
| `--cache-ttl <SECONDS>` | Cache freshness lifetime in seconds (default 3600; `0` always revalidates) |
| `--no-cache` | Disable the response cache even when `--cache-dir` is set |
| `--max-chars <N>` | Truncate markdown/text output to `N` characters (appends `…` when truncated; `0` disables truncation) |
| `--output <PATH>` | Write output to `PATH` instead of stdout (parent directories are created; supported by `fetch` and `crawl`) |
| `--obey-robots` | Respect basic robots.txt rules |
| `--main` | Prefer article/main content for Markdown and text |

## Compression

The HTTP client advertises `gzip`, `brotli`, `deflate` and `zstd` via `Accept-Encoding` and transparently decompresses matching responses. Compression applies to normal fetches, robots.txt requests, retries and cache revalidations. The cache stores the decoded response body, so extraction and formatting see plain text/HTML.

## Retries and backoff

Retries apply to:

- network/transport errors, including connection failures and timeouts;
- HTTP `429 Too Many Requests`;
- HTTP `5xx` server errors.

Other `4xx` responses, redirect policy failures and invalid request construction are not retried. `--retries N` allows up to `N` retries after the initial attempt, so the total number of attempts is at most `N + 1`. `--retries 0` disables retries.

Exponential backoff uses `--retry-delay-ms` as its base:

```text
delay(retry_index) = min(base_ms * 2^retry_index, 2000 ms)
```

`retry_index` starts at `0` for the first retry, so the default sequence is 200 ms, 400 ms, 800 ms, 1600 ms, then 2000 ms for further retries.

For `429` responses, a numeric `Retry-After` header in seconds overrides the exponential delay. If `Retry-After` is missing or not a non-negative integer, the exponential delay is used. HTTP-date values are not parsed.

Each attempt rebuilds the request with the same headers, cookies, Basic auth, proxy settings and conditional cache headers.

## Disk cache

Pass `--cache-dir <PATH>` to store successful (`2xx`) GET responses on disk. Without `--cache-dir`, no cache files are read or written and requests behave as normal. `--no-cache` disables all cache reads and writes even if `--cache-dir` is provided, leaving existing cache files untouched.

### Cache key and storage

The cache key is the SHA-256 hex digest of the uppercase HTTP method, a newline, and the normalized URL. Since the CLI only issues `GET` requests, the key effectively depends only on the URL. It does **not** vary by request headers, cookies, Basic auth credentials, proxy, or output format.

Each entry is stored as `<key>.json` and contains:

- `status`
- `content_type`
- `final_url`
- `etag`
- `last_modified`
- `fetched_at` (Unix seconds)
- `body`

The cached body and metadata are the raw HTTP response before extraction or output formatting. Because of this, the same cached entry works for `markdown`, `text`, `html` and `json` output. Writes use a temporary file plus rename so readers do not observe partial entries. Cache I/O errors are best-effort and do not fail the fetch, and malformed cache files are treated as cache misses.

### Freshness and revalidation

- If `--cache-ttl` is greater than `0` and the entry age is strictly less than the TTL, the cached response is used without a network request.
- If `--cache-ttl 0` is set, or the cached entry is older than the TTL, the request is sent again with conditional headers when the cached entry has validators: `If-None-Match` from `ETag` and/or `If-Modified-Since` from `Last-Modified`. Validators are skipped if the user supplied `If-None-Match` or `If-Modified-Since` via `--header`.
- On `304 Not Modified`, the cached body, status, final URL and content type are reused; `fetched_at` is refreshed and updated validators from the `304` response are stored.
- On any `2xx` response, the response replaces the cached entry.
- If revalidation returns another non-success status, the command fails with the HTTP error and leaves the existing cache entry in place.

### Cache limitations

- Cache freshness is controlled only by `--cache-ttl`; `Cache-Control`, `Expires` and `Vary` response headers are not interpreted.
- The key does not include auth, cookies or custom headers. Do not share a cache directory between personalized or authenticated requests; use `--no-cache` or a separate `--cache-dir` instead.
- Cached bodies are decoded text; binary response bodies are not supported as output anyway.

## Crawl

`lumenfetch crawl <URL>` fetches the start page and follows links breadth-first, one depth level at a time. Each page is described by title, description, status, link count, word count and depth; HTML links are resolved against the final page URL.

```bash
lumenfetch crawl https://example.com --depth 2 --limit 50 --format json
lumenfetch crawl https://example.com --depth 1 --format jsonl --output crawl.jsonl
```

| Option | Description |
| --- | --- |
| `--depth <N>` | Maximum link depth from the start URL, `0..=3` (default 1; `0` fetches only the start page) |
| `--limit <N>` | Maximum number of pages to fetch, `1..=200` (default 20) |
| `--allow-external` | Follow links to other origins; by default only links on the start URL's scheme, host and port are followed |
| `--format <json\|jsonl>` | Report format (default `json`); `jsonl` writes one page object per line |
| `--output <PATH>` | Write the report to `PATH` instead of stdout (parent directories are created) |
| `--concurrency <N>` | Maximum concurrent requests, `1..=64` (default 4) |

All HTTP options from `fetch` are also accepted, including `--timeout`, `--header`, `--cookie`, `--proxy`, `--basic-auth`, `--retries`, `--cache-dir` and `--obey-robots`.

Behavior details:

- URLs are normalized by removing fragments and deduplicated before fetching.
- Non-HTTP(S) links and common non-page file extensions (images, archives, documents, audio/video) are skipped.
- `robots.txt` is checked per origin when `--obey-robots` is enabled; disallowed URLs are reported with `skipped: "robots.txt"` and are not fetched.
- Non-HTML responses are included in the report with `skipped: "non-html"` and do not contribute links.
- Failed fetches or non-2xx responses are included as page entries with `error` set and are also listed in `errors`.
- The page limit counts all attempted page entries, including skipped and failed ones.

Example `json` report:

```json
{
  "start_url": "https://example.com/",
  "pages": [
    {
      "url": "https://example.com/",
      "final_url": "https://example.com/",
      "status": 200,
      "title": "Example Domain",
      "description": null,
      "depth": 0,
      "links_count": 1,
      "word_count": 28
    }
  ]
}
```

## JSON output

```json
{
  "url": "https://example.com",
  "final_url": "https://example.com/",
  "status": 200,
  "content_type": "text/html; charset=utf-8",
  "extracted": {
    "title": "Example Domain",
    "description": null,
    "canonical": null,
    "lang": "en",
    "markdown": "# Example Domain
...",
    "text": "Example Domain ...",
    "links": [{"text": "More information...", "href": "https://iana.org/domains/example"}],
    "headings": [{"level": 1, "text": "Example Domain"}],
    "word_count": 28,
    "open_graph": {"og:title": "Example Domain"},
    "twitter": {},
    "json_ld": [],
    "images": [],
    "author": null,
    "published_time": null,
    "reading_time_minutes": 1
  }
}
```

## Limitations

- No JavaScript execution or CDP/Playwright compatibility.
- Images are reported from `img[src]` / `img[data-src]` metadata only; `srcset`, inline SVG and CSS background images are not parsed, and images are not downloaded.
- Reading time assumes 200 words per minute and is computed from the extracted visible text.
- Cookies are sent only as explicit `--cookie` request headers; there is no persistent cookie jar or `Set-Cookie` handling.
- One explicit proxy URL per request; PAC files and system proxy auto-detection are not supported.
- Authentication is limited to HTTP Basic auth (`--basic-auth`).
- `Retry-After` is parsed only as numeric seconds, not as an HTTP date.
- The disk cache key is URL-only and does not vary by auth, cookies, headers or proxy; use `--no-cache` for personalized requests. It also ignores `Cache-Control`, `Expires` and `Vary`.
- `crawl` does not execute JavaScript or parse `sitemap.xml`; it only follows links found in fetched HTML pages. Depth is capped at 3 and page count at 200 per run.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
