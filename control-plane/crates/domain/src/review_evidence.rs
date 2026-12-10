//! Exact, bounded evidence selection shared by acceptance and public reads.
use crate::review_context::EvidenceSelector;
use serde_json::Value;

pub const MAX_FRAGMENT: usize = 64 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum EvidenceReadError {
    #[error("not_found")]
    NotFound,
    #[error("invalid_selector")]
    InvalidSelector,
    #[error("fragment_too_large")]
    FragmentTooLarge,
}
impl EvidenceReadError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::InvalidSelector => "invalid_selector",
            Self::FragmentTooLarge => "fragment_too_large",
        }
    }
}
type Result<T> = std::result::Result<T, EvidenceReadError>;

pub fn select_fragment<'a>(bytes: &'a [u8], selector: &EvidenceSelector) -> Result<&'a [u8]> {
    let (start, end) = selector_span(bytes, selector)?;
    if end - start > MAX_FRAGMENT {
        return Err(EvidenceReadError::FragmentTooLarge);
    }
    Ok(&bytes[start..end])
}

/// Check offsets in the original document, including when identical bytes occur
/// at multiple pointers. Only the fragment being supplied is size-limited.
pub fn contains_fragment(
    bytes: &[u8],
    parent: &EvidenceSelector,
    child: &EvidenceSelector,
    require_complete: bool,
) -> Result<bool> {
    let (start, end) = selector_span(bytes, parent)?;
    let (from, to) = selector_span(bytes, child)?;
    if to - from > MAX_FRAGMENT {
        return Err(EvidenceReadError::FragmentTooLarge);
    }
    if require_complete {
        return Ok(start == from && from < to && to == end);
    }
    Ok(start <= from && from < to && to <= end)
}

fn selector_span(bytes: &[u8], selector: &EvidenceSelector) -> Result<(usize, usize)> {
    Ok(match selector {
        EvidenceSelector::Bytes { start, end } => {
            let start: usize = (*start)
                .try_into()
                .map_err(|_| EvidenceReadError::InvalidSelector)?;
            let end: usize = (*end)
                .try_into()
                .map_err(|_| EvidenceReadError::InvalidSelector)?;
            if start > end || end > bytes.len() {
                return Err(EvidenceReadError::InvalidSelector.into());
            }
            (start, end)
        }
        EvidenceSelector::JsonPointer { pointer } => json_token_span(bytes, pointer)?,
    })
}

// A small validating span parser. serde_json validates scalar grammar and
// decoded keys; this parser preserves each original value's byte boundaries.
// Every object is visited (not only the chosen branch), so duplicates anywhere
// make the JSON ambiguous and invalidate the request.
fn json_token_span(bytes: &[u8], pointer: &str) -> Result<(usize, usize)> {
    if !pointer.is_empty() && !pointer.starts_with('/') {
        return Err(EvidenceReadError::InvalidSelector.into());
    }
    let path: Vec<String> = if pointer.is_empty() {
        vec![]
    } else {
        pointer[1..]
            .split('/')
            .map(decode_pointer)
            .collect::<std::result::Result<_, _>>()?
    };
    let mut parser = SpanParser {
        bytes,
        pos: 0,
        selected: None,
    };
    parser.value(&path, true, 0)?;
    parser.whitespace();
    if parser.pos != bytes.len() {
        return Err(EvidenceReadError::InvalidSelector.into());
    }
    parser
        .selected
        .ok_or_else(|| EvidenceReadError::NotFound.into())
}

fn decode_pointer(token: &str) -> std::result::Result<String, EvidenceReadError> {
    let mut out = String::new();
    let mut chars = token.chars();
    while let Some(c) = chars.next() {
        if c != '~' {
            out.push(c);
            continue;
        }
        out.push(match chars.next() {
            Some('0') => '~',
            Some('1') => '/',
            _ => return Err(EvidenceReadError::InvalidSelector),
        });
    }
    Ok(out)
}

struct SpanParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    selected: Option<(usize, usize)>,
}
impl SpanParser<'_> {
    fn whitespace(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|b| matches!(b, b' ' | b'\n' | b'\r' | b'\t'))
        {
            self.pos += 1;
        }
    }
    fn take(&mut self, byte: u8) -> Result<()> {
        if self.bytes.get(self.pos) != Some(&byte) {
            return Err(EvidenceReadError::InvalidSelector.into());
        }
        self.pos += 1;
        Ok(())
    }
    fn string(&mut self) -> Result<String> {
        let start = self.pos;
        self.take(b'"')?;
        loop {
            match self.bytes.get(self.pos) {
                Some(b'"') => {
                    self.pos += 1;
                    break;
                }
                Some(b'\\') => {
                    self.pos += 2;
                }
                Some(_) => self.pos += 1,
                None => return Err(EvidenceReadError::InvalidSelector.into()),
            }
        }
        serde_json::from_slice(&self.bytes[start..self.pos])
            .map_err(|_| EvidenceReadError::InvalidSelector.into())
    }
    fn value(&mut self, path: &[String], matching: bool, depth: usize) -> Result<()> {
        if depth > 128 {
            return Err(EvidenceReadError::InvalidSelector.into());
        }
        self.whitespace();
        let start = self.pos;
        match self.bytes.get(self.pos) {
            Some(b'{') => {
                self.pos += 1;
                self.whitespace();
                let mut keys = std::collections::BTreeSet::new();
                if self.bytes.get(self.pos) != Some(&b'}') {
                    loop {
                        self.whitespace();
                        let key = self.string()?;
                        if !keys.insert(key.clone()) {
                            return Err(EvidenceReadError::InvalidSelector.into());
                        }
                        self.whitespace();
                        self.take(b':')?;
                        let child_matches = matching && path.first() == Some(&key);
                        self.value(
                            if child_matches { &path[1..] } else { &[] },
                            child_matches,
                            depth + 1,
                        )?;
                        self.whitespace();
                        if self.bytes.get(self.pos) != Some(&b',') {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                self.take(b'}')?;
            }
            Some(b'[') => {
                self.pos += 1;
                self.whitespace();
                let mut index = 0usize;
                if self.bytes.get(self.pos) != Some(&b']') {
                    loop {
                        let child_matches =
                            matching && path.first().is_some_and(|p| p == &index.to_string());
                        self.value(
                            if child_matches { &path[1..] } else { &[] },
                            child_matches,
                            depth + 1,
                        )?;
                        index += 1;
                        self.whitespace();
                        if self.bytes.get(self.pos) != Some(&b',') {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                self.take(b']')?;
            }
            Some(b'"') => {
                self.string()?;
            }
            Some(_) => {
                while self.bytes.get(self.pos).is_some_and(|b| {
                    !matches!(b, b',' | b']' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
                }) {
                    self.pos += 1;
                }
                let value: Value = serde_json::from_slice(&self.bytes[start..self.pos])
                    .map_err(|_| EvidenceReadError::InvalidSelector)?;
                if matches!(value, Value::Array(_) | Value::Object(_) | Value::String(_)) {
                    return Err(EvidenceReadError::InvalidSelector.into());
                }
            }
            None => return Err(EvidenceReadError::InvalidSelector.into()),
        }
        if matching && path.is_empty() {
            self.selected = Some((start, self.pos));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p113_original_json_tokens_and_ambiguous_documents() {
        assert!(serde_json::from_str::<EvidenceSelector>(
            r#"{"type":"bytes","start":0,"end":1,"pointer":"/x"}"#
        )
        .is_err());
        let bytes = b" \r\n{ \"s\" : \"\\u0410\\n\", \"o\" : { \"x\" : [ 1, 2 ] } } \t";
        for (pointer, expected) in [
            ("/s", b"\"\\u0410\\n\"".as_slice()),
            ("/o", b"{ \"x\" : [ 1, 2 ] }".as_slice()),
            ("/o/x/1", b"2".as_slice()),
        ] {
            assert_eq!(
                select_fragment(
                    bytes,
                    &EvidenceSelector::JsonPointer {
                        pointer: pointer.into()
                    }
                )
                .unwrap(),
                expected
            );
        }
        for document in [
            b"{\"x\":1,\"x\":2}".as_slice(),
            b"{\"x\":1,\"\\u0078\":2}",
            b"{\"ok\":1,\"nested\":{\"x\":1,\"x\":2}}",
        ] {
            assert_eq!(
                select_fragment(
                    document,
                    &EvidenceSelector::JsonPointer { pointer: "".into() }
                ),
                Err(EvidenceReadError::InvalidSelector)
            );
        }
        assert_eq!(
            select_fragment(
                bytes,
                &EvidenceSelector::JsonPointer {
                    pointer: "/missing".into()
                }
            ),
            Err(EvidenceReadError::NotFound)
        );
        assert_eq!(
            select_fragment(bytes, &EvidenceSelector::Bytes { start: 2, end: 1 }),
            Err(EvidenceReadError::InvalidSelector)
        );
        assert_eq!(
            select_fragment(
                &vec![0; 65537],
                &EvidenceSelector::Bytes {
                    start: 0,
                    end: 65537
                }
            ),
            Err(EvidenceReadError::FragmentTooLarge)
        );
    }
}
