use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_FILENAME_LEN: usize = 128;
const FALLBACK_FILENAME: &str = "entry";

// Unversioned entries may contain lossy UTF-8 instead of charset-decoded text.
// Their validators cannot repair that text on a 304, so treat them as misses.
pub const FORMAT_VERSION: u8 = 2;

/// A cached HTTP response. The body is stored after transport decompression and
/// charset conversion, before any extraction or output formatting.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CacheEntry {
    pub version: u8,
    pub status: u16,
    pub content_type: String,
    pub final_url: String,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub fetched_at: u64,
    pub body: String,
}

/// Deterministic cache key for an HTTP method and URL.
///
/// The method is normalized to uppercase so `get` and `GET` refer to the same
/// entry. URLs are expected to be normalized by the caller (for example via
/// `url::Url`).
pub fn key(method: &str, url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(method.trim().to_ascii_uppercase().as_bytes());
    hasher.update(b"\n");
    hasher.update(url.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Convert an arbitrary key into a safe single path component.
///
/// Only ASCII letters, digits, `-`, `_` and `.` are preserved. Everything else
/// becomes `_`, surrounding dots are removed, and empty results fall back to a
/// fixed name so the result can never be `.`, `..` or contain separators.
pub fn sanitize_filename(input: &str) -> String {
    let mut sanitized = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    let trimmed = sanitized.trim_matches('.');
    if trimmed.is_empty() {
        return FALLBACK_FILENAME.to_string();
    }
    if trimmed.len() <= MAX_FILENAME_LEN {
        return trimmed.to_string();
    }
    let truncated = trimmed[..MAX_FILENAME_LEN].trim_end_matches('.');
    if truncated.is_empty() {
        FALLBACK_FILENAME.to_string()
    } else {
        truncated.to_string()
    }
}

/// Path of the JSON file storing a cache entry for `key`.
pub fn entry_path(cache_dir: &Path, key: &str) -> PathBuf {
    cache_dir.join(format!("{}.json", sanitize_filename(key)))
}

/// Load a cache entry. Missing or unreadable-as-JSON entries are cache misses
/// (`Ok(None)`) so a corrupt cache never breaks a fetch.
pub fn load(cache_dir: &Path, key: &str) -> Result<Option<CacheEntry>> {
    let path = entry_path(cache_dir, key);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to read cache entry {}", path.display()));
        }
    };
    Ok(serde_json::from_slice::<CacheEntry>(&bytes)
        .ok()
        .filter(|entry| entry.version == FORMAT_VERSION))
}

/// Atomically write a cache entry, creating the cache directory if needed.
pub fn store(cache_dir: &Path, key: &str, entry: &CacheEntry) -> Result<()> {
    fs::create_dir_all(cache_dir)
        .with_context(|| format!("failed to create cache directory {}", cache_dir.display()))?;
    let path = entry_path(cache_dir, key);
    let bytes = serde_json::to_vec(entry).context("failed to serialize cache entry")?;
    let temp_path = cache_dir.join(format!(
        ".{}.{}.tmp",
        sanitize_filename(key),
        std::process::id()
    ));
    fs::write(&temp_path, bytes)
        .with_context(|| format!("failed to write cache entry {}", temp_path.display()))?;
    if let Err(err) = fs::rename(&temp_path, &path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err)
            .with_context(|| format!("failed to replace cache entry {}", path.display()));
    }
    Ok(())
}

/// Whether an entry can be served without revalidation.
///
/// A TTL of zero always revalidates. Entries are fresh while their age is
/// strictly less than `ttl_secs`; clock skew that makes `fetched_at` appear in
/// the future is treated as fresh for any positive TTL.
pub fn is_fresh(entry: &CacheEntry, ttl_secs: u64, now: u64) -> bool {
    ttl_secs > 0 && now.saturating_sub(entry.fetched_at) < ttl_secs
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn sample_entry() -> CacheEntry {
        CacheEntry {
            version: FORMAT_VERSION,
            status: 200,
            content_type: "text/html; charset=utf-8".to_string(),
            final_url: "https://example.com/final".to_string(),
            etag: Some("\"v1\"".to_string()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
            fetched_at: 1_700_000_000,
            body: "<html><body><h1>Hello</h1></body></html>".to_string(),
        }
    }

    #[test]
    fn cache_key_is_deterministic_and_request_specific() {
        let expected = "096cc21197d10927085986b2ddb9f788f2571b7e3a6666886336c19f0305ea33";
        let first = key("GET", "https://example.com/page");
        assert_eq!(first, expected);
        assert_eq!(first, key("GET", "https://example.com/page"));
        assert_eq!(first, key(" get ", "https://example.com/page"));
        assert_ne!(first, key("POST", "https://example.com/page"));
        assert_ne!(first, key("GET", "https://example.com/other"));
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn sanitize_filename_removes_path_and_special_characters() {
        assert_eq!(sanitize_filename("abc_DEF-123.json"), "abc_DEF-123.json");
        assert_eq!(sanitize_filename("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(
            sanitize_filename("a/b\\c:d*e?f\"g<h>i|j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_filename("..."), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename(""), FALLBACK_FILENAME);
        assert_eq!(sanitize_filename(" . "), "_._");

        for raw in ["../secret", "..\\secret", "a/b", "con:name", "trailing."] {
            let safe = sanitize_filename(raw);
            assert!(!safe.is_empty());
            assert_ne!(safe, ".");
            assert_ne!(safe, "..");
            assert!(!safe.contains(['/', '\\', ':']));
        }
    }

    #[test]
    fn sanitize_filename_truncates_long_names() {
        let long = "a".repeat(300);
        let safe = sanitize_filename(&long);
        assert_eq!(safe.len(), MAX_FILENAME_LEN);
        assert!(safe.chars().all(|ch| ch == 'a'));
    }

    #[test]
    fn store_and_load_roundtrip() {
        let temp = tempdir().expect("tempdir should be created");
        let cache_dir = temp.path().join("nested").join("cache");
        let cache_key = key("GET", "https://example.com/page");

        assert!(load(&cache_dir, &cache_key)
            .expect("missing cache should not error")
            .is_none());

        let entry = sample_entry();
        store(&cache_dir, &cache_key, &entry).expect("store should succeed");
        let loaded = load(&cache_dir, &cache_key)
            .expect("load should succeed")
            .expect("entry should exist");
        assert_eq!(loaded, entry);

        let mut updated = entry.clone();
        updated.body = "updated body".to_string();
        updated.fetched_at += 60;
        updated.etag = None;
        store(&cache_dir, &cache_key, &updated).expect("overwrite should succeed");
        let loaded = load(&cache_dir, &cache_key)
            .expect("load should succeed")
            .expect("entry should exist");
        assert_eq!(loaded, updated);
    }

    #[test]
    fn load_treats_corrupt_entry_as_miss() {
        let temp = tempdir().expect("tempdir should be created");
        let cache_key = key("GET", "https://example.com/page");
        let path = entry_path(temp.path(), &cache_key);
        fs::write(&path, b"not valid json").expect("fixture should be written");
        assert!(load(temp.path(), &cache_key)
            .expect("corrupt cache should be ignored")
            .is_none());
    }

    #[test]
    fn freshness_respects_ttl_boundaries() {
        let entry = sample_entry();
        assert!(!is_fresh(&entry, 0, entry.fetched_at));
        assert!(!is_fresh(&entry, 0, entry.fetched_at + 10));
        assert!(is_fresh(&entry, 10, entry.fetched_at));
        assert!(is_fresh(&entry, 10, entry.fetched_at + 9));
        assert!(!is_fresh(&entry, 10, entry.fetched_at + 10));
        assert!(!is_fresh(&entry, 10, entry.fetched_at + 100));
        assert!(is_fresh(&entry, 10, entry.fetched_at - 5));
    }
}
