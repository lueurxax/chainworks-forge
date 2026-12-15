//! Log redaction (Proposal 042 §9.2): scrubs bearer tokens, `principal_token=`,
//! P051 Xcode broker lease/assignment tokens, packaged DB paths, and `$HOME` roots.

use std::fmt;

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

/// Canonical placeholder for `Bearer …` tokens (P042 §9.4).
pub const BEARER_PLACEHOLDER: &str = "Bearer [REDACTED]";
/// Placeholder prefix for `$HOME`-absolute path substrings.
pub const HOME_PLACEHOLDER: &str = "~";
/// Replacement for `principal_token=<token>` key=value pairs.
pub const PRINCIPAL_TOKEN_PLACEHOLDER: &str = "principal_token=[REDACTED]";
/// Replacement for raw P051 broker lease tokens.
pub const XCODE_LEASE_TOKEN_PLACEHOLDER: &str = "xcode-lease-[REDACTED]";
/// Replacement value for token-like `key=value` log fragments.
pub const TOKEN_VALUE_PLACEHOLDER: &str = "[REDACTED]";
/// Stable replacement for the packaged control-plane SQLite path.
pub const DB_PATH_PLACEHOLDER: &str = "<CHAINWORKS_DB>";

const TOKEN_ASSIGNMENT_KEYS: [&str; 4] =
    ["token=", "access_token=", "bearer_token=", "authorization="];

/// Redact bearer tokens, `principal_token=`, broker/token assignments, packaged DB
/// paths, and `home`-rooted paths from a single string.
pub fn redact_message(raw: &str, home: &str) -> String {
    let mut out = redact_bearer(raw);
    out = redact_prefix_until(
        &out,
        b"principal_token=",
        PRINCIPAL_TOKEN_PLACEHOLDER,
        |b| b.is_ascii_whitespace() || b == b'&' || b == b',',
    );
    out = redact_prefix_until(
        &out,
        b"xcode-lease-",
        XCODE_LEASE_TOKEN_PLACEHOLDER,
        is_secret_boundary,
    );
    for key in TOKEN_ASSIGNMENT_KEYS {
        out = redact_key_value_secret(&out, key);
    }
    out = redact_db_path(&out, home);
    if !home.is_empty() {
        out = out.replace(home, HOME_PLACEHOLDER);
    }
    out
}

fn redact_bearer(input: &str) -> String {
    redact_prefix_until(input, b"bearer ", BEARER_PLACEHOLDER, |b| {
        b.is_ascii_whitespace()
    })
}

fn scan_replace(
    input: &str,
    mut match_at: impl FnMut(&str, usize, &mut String) -> Option<usize>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if let Some(next) = match_at(input, i, &mut out) {
            i = next;
        } else {
            let c = input[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

fn redact_prefix_until(
    input: &str,
    needle: &[u8],
    replacement: &str,
    stop: impl Fn(u8) -> bool,
) -> String {
    let bytes = input.as_bytes();
    scan_replace(input, |_, i, out| {
        if !ascii_case_insensitive_prefix(&bytes[i..], needle) {
            return None;
        }
        out.push_str(replacement);
        let mut j = i + needle.len();
        while j < bytes.len() && !stop(bytes[j]) {
            j += 1;
        }
        Some(j)
    })
}

fn ascii_case_insensitive_prefix(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && needle
            .iter()
            .zip(haystack.iter())
            .all(|(n, actual)| actual.to_ascii_lowercase() == *n)
}

fn redact_key_value_secret(input: &str, key: &str) -> String {
    let (bytes, key_bytes) = (input.as_bytes(), key.as_bytes());
    let replacement = format!("{key}{TOKEN_VALUE_PLACEHOLDER}");
    scan_replace(input, |s, i, out| {
        if !is_key_boundary(bytes, i) || !ascii_case_insensitive_prefix(&bytes[i..], key_bytes) {
            return None;
        }
        out.push_str(&replacement);
        let mut j = i + key_bytes.len();
        if let Some(p) = [BEARER_PLACEHOLDER, XCODE_LEASE_TOKEN_PLACEHOLDER]
            .iter()
            .find(|p| s[j..].starts_with(**p))
        {
            j += p.len();
        } else {
            while j < bytes.len() && !is_secret_boundary(bytes[j]) {
                j += 1;
            }
        }
        Some(j)
    })
}

fn is_secret_boundary(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b'&' | b',' | b'"' | b'\'' | b']' | b'}')
}

fn is_key_boundary(bytes: &[u8], index: usize) -> bool {
    index == 0 || (!bytes[index - 1].is_ascii_alphanumeric() && bytes[index - 1] != b'_')
}

fn redact_db_path(input: &str, home: &str) -> String {
    let mut out = input.to_string();
    let db_suffix = "/Library/Application Support/Chainworks Forge/control-plane.db";
    if !home.is_empty() {
        out = out.replace(&format!("{home}{db_suffix}"), DB_PATH_PLACEHOLDER);
    }
    out = out.replace(&format!("~{db_suffix}"), DB_PATH_PLACEHOLDER);
    redact_db_basename(&out)
}

fn redact_db_basename(input: &str) -> String {
    const NEEDLE: &str = "control-plane.db";
    let bytes = input.as_bytes();
    scan_replace(input, |s, i, out| {
        (s[i..].starts_with(NEEDLE) && (i == 0 || matches!(bytes[i - 1], b'/' | b':'))).then(|| {
            out.push_str(DB_PATH_PLACEHOLDER);
            i + NEEDLE.len()
        })
    })
}

/// Tracing `Layer` that verifies in debug builds that no unredacted secret reaches the stack.
pub struct RedactingLayer {
    home: String,
}

impl RedactingLayer {
    pub fn new(home: impl Into<String>) -> Self {
        Self { home: home.into() }
    }
}

/// `MakeWriter` factory wrapping an inner writer with [`RedactingWriter`] (P042 §9.2 AC-14).
#[derive(Clone)]
pub struct RedactingMakeWriter<M> {
    inner: M,
    home: String,
}

impl<M> RedactingMakeWriter<M> {
    pub fn new(inner: M, home: impl Into<String>) -> Self {
        Self {
            inner,
            home: home.into(),
        }
    }
}

impl<'a, M> tracing_subscriber::fmt::MakeWriter<'a> for RedactingMakeWriter<M>
where
    M: tracing_subscriber::fmt::MakeWriter<'a>,
{
    type Writer = RedactingWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            inner: self.inner.make_writer(),
            home: self.home.clone(),
        }
    }
}

/// `io::Write` wrapper applying [`redact_message`] to UTF-8 writes before delegating.
pub struct RedactingWriter<W: std::io::Write> {
    inner: W,
    home: String,
}

impl<W: std::io::Write> std::io::Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let original_len = buf.len();
        match std::str::from_utf8(buf) {
            Ok(text) => self
                .inner
                .write_all(redact_message(text, &self.home).as_bytes())?,
            Err(_) => self.inner.write_all(buf)?,
        }
        Ok(original_len)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl<S> Layer<S> for RedactingLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        #[cfg(debug_assertions)]
        {
            let mut v = DebugVisitor {
                home: &self.home,
                violation: None,
            };
            event.record(&mut v);
            if let Some(violation) = v.violation {
                debug_assert!(false, "tracing event leaked unredacted secret: {violation}");
            }
        }
    }

    fn on_new_span(&self, _attrs: &Attributes<'_>, _id: &Id, _ctx: Context<'_, S>) {}
    fn on_record(&self, _span: &Id, _values: &Record<'_>, _ctx: Context<'_, S>) {}
}

#[cfg(debug_assertions)]
struct DebugVisitor<'a> {
    home: &'a str,
    violation: Option<String>,
}

#[cfg(debug_assertions)]
impl<'a> DebugVisitor<'a> {
    fn check(&mut self, field: &Field, text: &str) {
        if self.violation.is_none() && contains_secret(text, self.home) {
            self.violation = Some(format!("{}: {}", field.name(), text));
        }
    }
}

#[cfg(debug_assertions)]
impl<'a> Visit for DebugVisitor<'a> {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if self.violation.is_none() {
            self.check(field, &format!("{value:?}"));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.check(field, value);
    }
}

#[cfg(debug_assertions)]
fn contains_secret(s: &str, home: &str) -> bool {
    let bytes = s.as_bytes();
    ascii_contains_bearer(s)
        || (0..bytes.len()).any(|i| ascii_case_insensitive_prefix(&bytes[i..], b"xcode-lease-"))
        || TOKEN_ASSIGNMENT_KEYS.iter().any(|key| {
            let key = key.as_bytes();
            (0..bytes.len()).any(|i| {
                is_key_boundary(bytes, i) && ascii_case_insensitive_prefix(&bytes[i..], key)
            })
        })
        || (!home.is_empty() && s.contains(home))
}

#[cfg(debug_assertions)]
fn ascii_contains_bearer(s: &str) -> bool {
    let bytes = s.as_bytes();
    (0..bytes.len()).any(|start| {
        ascii_case_insensitive_prefix(&bytes[start..], b"bearer ")
            && bytes
                .get(start + "Bearer ".len())
                .is_some_and(|b| !b.is_ascii_whitespace())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct SharedBuf {
        inner: Arc<Mutex<Vec<u8>>>,
    }

    impl SharedBuf {
        fn new() -> Self {
            Self {
                inner: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn contents(&self) -> String {
            String::from_utf8_lossy(&self.inner.lock().unwrap()).to_string()
        }
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.inner.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for SharedBuf {
        type Writer = SharedBuf;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn writer_for(home: &str) -> (SharedBuf, RedactingWriter<SharedBuf>) {
        let sink = SharedBuf::new();
        let writer = RedactingWriter {
            inner: sink.clone(),
            home: home.to_string(),
        };
        (sink, writer)
    }

    fn assert_msg(input: &str, home: &str, expected: &str) {
        assert_eq!(redact_message(input, home), expected);
    }

    #[test]
    fn redact_bearer_replaces_canonical_header() {
        assert_eq!(
            redact_bearer("Authorization: Bearer sk-abc123 trailing"),
            format!("Authorization: {BEARER_PLACEHOLDER} trailing"),
            "bearer header + trailing word"
        );
    }

    #[test]
    fn redact_bearer_is_case_insensitive_on_bearer_literal() {
        assert_eq!(redact_bearer("bearer abc"), BEARER_PLACEHOLDER);
        assert_eq!(
            redact_bearer("BEARER xyz rest"),
            format!("{BEARER_PLACEHOLDER} rest")
        );
    }

    #[test]
    fn redact_bearer_keeps_non_matching_text() {
        assert_eq!(redact_bearer("hello world"), "hello world");
        assert_eq!(redact_bearer("Bearers of bad news"), "Bearers of bad news");
    }

    #[test]
    fn redact_message_replaces_home_with_tilde() {
        assert_msg(
            "/Users/op/Library/Logs/x.log",
            "/Users/op",
            "~/Library/Logs/x.log",
        );
    }

    #[test]
    fn redact_message_handles_bearer_and_home_together() {
        assert_msg(
            "token=Bearer sk-xyz path=/Users/op/Library/Logs/x.log",
            "/Users/op",
            &format!("token={TOKEN_VALUE_PLACEHOLDER} path=~/Library/Logs/x.log"),
        );
    }

    #[test]
    fn redact_message_empty_home_leaves_paths_unchanged() {
        assert_msg("/Users/op/x", "", "/Users/op/x");
    }

    #[test]
    fn redact_message_no_secrets_is_identity() {
        assert_msg("hello world", "/Users/op", "hello world");
    }

    #[test]
    fn redact_principal_token_query_pair() {
        assert_msg(
            "callback?principal_token=sk-abc123&user=op",
            "",
            &format!("callback?{PRINCIPAL_TOKEN_PLACEHOLDER}&user=op"),
        );
    }

    #[test]
    fn redact_principal_token_case_insensitive() {
        assert_msg(
            "Principal_Token=abc end",
            "",
            &format!("{PRINCIPAL_TOKEN_PLACEHOLDER} end"),
        );
        assert_msg(
            "PRINCIPAL_TOKEN=abc,next=y",
            "",
            &format!("{PRINCIPAL_TOKEN_PLACEHOLDER},next=y"),
        );
    }

    #[test]
    fn redact_principal_token_without_value_still_tagged() {
        assert_msg(
            "principal_token= stop",
            "",
            &format!("{PRINCIPAL_TOKEN_PLACEHOLDER} stop"),
        );
    }

    #[test]
    fn redact_principal_token_leaves_prose_like_names_alone() {
        assert_msg(
            "my_principal_token_field was used",
            "",
            "my_principal_token_field was used",
        );
    }

    #[test]
    fn redact_message_strips_xcode_lease_tokens() {
        let out = redact_message(
            "lease xcode-lease-abc123 next token=xcode-lease-def456&mode=stream",
            "",
        );
        assert!(!out.contains("abc123") && !out.contains("def456"));
        assert_eq!(
            out,
            format!("lease {XCODE_LEASE_TOKEN_PLACEHOLDER} next token={TOKEN_VALUE_PLACEHOLDER}&mode=stream")
        );
    }

    #[test]
    fn redact_message_strips_common_token_assignments() {
        let out = redact_message(
            "access_token=raw-a bearer_token=raw-b authorization=raw-c token=raw-d,next=yes",
            "",
        );
        for raw in ["raw-a", "raw-b", "raw-c", "raw-d"] {
            assert!(!out.contains(raw));
        }
        let p = TOKEN_VALUE_PLACEHOLDER;
        assert_eq!(
            out,
            format!("access_token={p} bearer_token={p} authorization={p} token={p},next=yes")
        );
    }

    #[test]
    fn redact_packaged_db_absolute_path() {
        assert_msg(
            "opened /Users/op/Library/Application Support/Chainworks Forge/control-plane.db",
            "/Users/op",
            &format!("opened {DB_PATH_PLACEHOLDER}"),
        );
    }

    #[test]
    fn redact_packaged_db_tilde_path() {
        assert_msg(
            "sqlite://~/Library/Application Support/Chainworks Forge/control-plane.db",
            "/Users/op",
            &format!("sqlite://{DB_PATH_PLACEHOLDER}"),
        );
    }

    #[test]
    fn redact_packaged_db_basename_after_scheme() {
        assert_msg(
            "migrating /control-plane.db up",
            "",
            &format!("migrating /{DB_PATH_PLACEHOLDER} up"),
        );
        assert_msg(
            "connect sqlite://./control-plane.db now",
            "",
            &format!("connect sqlite://./{DB_PATH_PLACEHOLDER} now"),
        );
    }

    #[test]
    fn redact_packaged_db_basename_leaves_identifier_like_prose_alone() {
        assert_msg("alt-control-plane.db", "", "alt-control-plane.db");
    }

    #[test]
    fn redact_message_handles_bearer_principal_and_db_together() {
        assert_msg(
            "Bearer sk-x principal_token=sk-y path=/Users/op/Library/Application Support/Chainworks Forge/control-plane.db",
            "/Users/op",
            &format!("{BEARER_PLACEHOLDER} {PRINCIPAL_TOKEN_PLACEHOLDER} path={DB_PATH_PLACEHOLDER}"),
        );
    }

    #[test]
    fn redact_message_unicode_stays_valid() {
        assert_msg(
            "привет Bearer тайна конец",
            "",
            &format!("привет {BEARER_PLACEHOLDER} конец"),
        );
    }

    #[test]
    fn redacting_layer_constructs() {
        let _layer = RedactingLayer::new("/Users/op");
    }

    #[cfg(debug_assertions)]
    #[test]
    fn debug_visitor_flags_bearer_token() {
        assert!(ascii_contains_bearer("x Bearer abc y"));
        assert!(ascii_contains_bearer("Bearer sk-123"));
        assert!(!ascii_contains_bearer("Bearer "));
        assert!(!ascii_contains_bearer("no secrets in this line"));
        assert!(ascii_contains_bearer("bearer token"));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn debug_visitor_flags_xcode_broker_tokens() {
        assert!(contains_secret("xcode-lease-raw-value", ""));
        assert!(contains_secret("callback?access_token=raw", ""));
        assert!(contains_secret("authorization=raw", ""));
    }

    #[cfg(debug_assertions)]
    #[test]
    fn debug_visitor_flags_home_path() {
        assert!(contains_secret("open /Users/op/Library/Logs", "/Users/op"));
        assert!(!contains_secret("open /usr/share/X", "/Users/op"));
    }

    #[test]
    fn redacting_writer_strips_bearer_token_before_writing() {
        let (sink, mut writer) = writer_for("");
        let raw = "saw header Authorization: Bearer sk-abc123 trail";
        assert_eq!(writer.write(raw.as_bytes()).unwrap(), raw.len());
        let out = sink.contents();
        assert!(
            !out.contains("sk-abc123"),
            "bearer token must not reach the inner writer: {out}"
        );
        assert!(out.contains(BEARER_PLACEHOLDER));
    }

    #[test]
    fn redacting_writer_replaces_home_prefix_before_writing() {
        let (sink, mut writer) = writer_for("/Users/op");
        writer
            .write(b"opened /Users/op/Library/Logs/Chainworks Forge/daemon.log")
            .unwrap();
        let out = sink.contents();
        assert!(
            !out.contains("/Users/op/"),
            "home path must not reach the inner writer: {out}"
        );
        assert!(out.contains("~/Library/Logs/"));
    }

    #[test]
    fn redacting_make_writer_factory_threads_home_to_each_writer() {
        let sink = SharedBuf::new();
        let factory = RedactingMakeWriter::new(sink.clone(), "/Users/op".to_string());
        let (mut w1, mut w2) = (factory.make_writer(), factory.make_writer());
        w1.write_all(b"Bearer tk-1 at /Users/op/one").unwrap();
        w2.write_all(b"Bearer tk-2 at /Users/op/two").unwrap();
        let out = sink.contents();
        for forbidden in ["tk-1", "tk-2", "/Users/op/one", "/Users/op/two"] {
            assert!(!out.contains(forbidden));
        }
        assert!(out.contains("~/one") && out.contains("~/two"));
    }

    #[test]
    fn redacting_writer_passes_through_binary_bytes_unchanged() {
        let (sink, mut writer) = writer_for("/Users/op");
        let raw: [u8; 3] = [0xFF, 0xFE, 0xFD];
        writer.write(&raw).unwrap();
        assert_eq!(sink.inner.lock().unwrap().as_slice(), &raw);
    }
}
