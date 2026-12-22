# LumenFetch

[![CI](https://github.com/juzorei/LumenFetch/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/juzorei/LumenFetch/actions/workflows/ci.yml)
[![License: AGPL-3.0-only](https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)

Lightweight CLI for fetching web pages and extracting clean Markdown, text, HTML or JSON without a full browser or JavaScript engine.

## Why LumenFetch

- Fast and tiny compared with a full browser.
- Clean Markdown/text output for LLMs, RAG and terminal workflows.
- Structured JSON with title, description, canonical URL, language, links and headings.
- Single binary, no runtime dependencies.

## Features

- HTTP/HTTPS fetch with configurable redirect limit, timeout, custom User-Agent, headers, cookies, Basic auth and HTTP(S)/SOCKS proxy.
- Output formats: `markdown`, `text`, `html`, `json`.
- DOM extraction: title, meta description, canonical, lang, headings, links, main text, Open Graph, Twitter Card and JSON-LD.
- Markdown conversion for headings, paragraphs, lists, links, images, code, blockquotes.
- Relative URL resolution against the final URL.
- Optional `--main` mode that prefers `article`, `main` or `[role=main]` content.
- Basic `robots.txt` support (`User-agent: *` / `lumenfetch`, `Disallow`).

## Quick start

```bash
git clone https://github.com/juzorei/LumenFetch.git
cd LumenFetch
cargo build --release

./target/release/lumenfetch fetch https://example.com --format markdown
./target/release/lumenfetch fetch https://example.com --format json
./target/release/lumenfetch fetch https://example.com --format text --max-chars 500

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
```

## Options

| Option | Description |
| --- | --- |
| `--format <markdown|text|html|json>` | Output format (default `markdown`) |
| `--timeout <SECONDS>` | HTTP timeout (default 30) |
| `--user-agent <UA>` | Custom User-Agent |
| `--header "Name: value"` | Extra request header (repeatable) |
| `--cookie "name=value; name2=value2"` | Cookie header value (repeatable; multiple values are joined with `; `) |
| `--proxy <URL>` | HTTP(S) or SOCKS proxy: `http://`, `https://`, `socks4://`, `socks4a://`, `socks5://`, `socks5h://` |
| `--max-redirects <N>` | Maximum redirects to follow, `0..=20` (default 10; `0` disables redirects) |
| `--basic-auth <USER:PASS>` | Send HTTP Basic authentication credentials |
| `--max-chars <N>` | Truncate markdown/text output |
| `--obey-robots` | Respect basic robots.txt rules |
| `--main` | Prefer article/main content for Markdown and text |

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
    "json_ld": []
  }
}
```

## Limitations

- No JavaScript execution or CDP/Playwright compatibility.
- Cookies are sent only as explicit `--cookie` request headers; there is no persistent cookie jar or `Set-Cookie` handling.
- One explicit proxy URL per request; PAC files and system proxy auto-detection are not supported.
- Authentication is limited to HTTP Basic auth (`--basic-auth`).
- No response cache.

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

## License

AGPL-3.0-only. See [`LICENSE`](LICENSE).
