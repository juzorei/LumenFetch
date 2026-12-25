# Changelog

All notable changes to LumenFetch are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [Unreleased]

### Fixed
- Share one timeout across redirects and body reads per attempt. Follow UTF-8 `Location` headers for pages and `robots.txt`.
- Ignore URL fragments when looking up cached pages and revalidating them.
- Reuse a cached body on HTTP 304 only when the request validated that version at the same final URL. Compare single ETags weakly and reject unrelated or ambiguous validators without changing the cache.
- Decode HTTP charsets, including Windows-1251, before extraction and caching. Refetch unversioned entries to replace incorrectly decoded text.
- Enforce `--obey-robots` and crawl origin restrictions at each redirect. Keep page credentials and extra headers off foreign origins and robots requests.
- Invalidate stale entries when `crawl` receives a successful non-HTML response without reading or caching its body. `fetch` still accepts non-HTML responses.

## [1.0.0] - 2026-12-23

### Added
- Breadth-first `crawl` subcommand with depth and page limits, same-origin filtering, concurrency, `json`/`jsonl` output and `--output` file writing.
- `fetch --output PATH` with automatic parent directory creation.
- Extraction of page images (`src` and `alt`), author, published time and reading time in JSON output.
- Improved Markdown rendering: tables, fenced code blocks with language hints, inline markup, `<del>`, `<hr>`, ordered list `start` and nested lists.
- Retry/backoff support, response compression (`gzip`, `brotli`, `deflate`, `zstd`) and an on-disk HTTP cache with ETag/Last-Modified revalidation.
- Proxy (HTTP/SOCKS), cookies, custom headers, Basic auth, redirect limits, `robots.txt` support and `--main` content selection.
- Integration tests for crawl behavior, fetch output files, retries, compression and cache revalidation.
- GitHub Actions release workflow that builds locked release binaries for Linux and Windows and publishes archives with SHA-256 checksums.

### Changed
- Version bumped to 1.0.0.
- Whitespace-only text nodes between block elements no longer create empty Markdown lines.
- Missing parent directories for `--output` files are created automatically instead of requiring them to exist.

## [0.1.0] - 2026-12-21

### Added
- Initial `fetch` command with Markdown, text, HTML and JSON output, DOM extraction, Markdown conversion, timeouts, custom User-Agent and extra request headers.
