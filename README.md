# LumenFetch

Lightweight CLI for fetching web pages and extracting clean Markdown, text, HTML or JSON without a full browser or JavaScript engine.

## Build

```bash
cargo build --release
```

## Usage

```bash
lumenfetch fetch https://example.com --format markdown
lumenfetch fetch https://example.com --format json
lumenfetch fetch https://example.com --format text --max-chars 500
lumenfetch fetch https://example.com --header "Accept-Language: en" --obey-robots
```

Formats: `markdown`, `text`, `html`, `json`.

JSON output contains `url`, `final_url`, `status`, `content_type` and `extracted` (`title`, `description`, `canonical`, `lang`, `markdown`, `text`, `links`, `headings`, `word_count`).

## Notes

- Handles redirects, timeouts, custom User-Agent and request headers.
- Resolves relative links against the final URL.
- Basic `robots.txt` support: `User-agent: *` / `lumenfetch` and `Disallow` rules.

## Limitations

- No JavaScript execution, CDP/Playwright compatibility, cookies, proxy or cache.

## License

AGPL-3.0-only. See `LICENSE`.
