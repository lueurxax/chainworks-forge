//! One-time verification for captures created before page commitments. The raw
//! snapshot digest authenticates the bytes; its original source references are
//! re-derived from those bytes without materializing the complete JSON tree.
use crate::repos::review_source_access::AccessError;
use anyhow::Result;
use domain::{ids::RunId, review_context::SourceReference};
use futures_util::TryStreamExt;
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::SqliteConnection;
use std::{
    collections::BTreeMap,
    fmt,
    io::{BufReader, BufWriter, Seek, Write},
};

pub(super) async fn verify(
    conn: &mut SqliteConnection,
    run: RunId,
    digest: &str,
    size: i64,
    expected: &[SourceReference],
) -> Result<()> {
    let mut spool = BufWriter::new(tempfile::spooled_tempfile(super::INLINE_BYTES));
    let mut hasher = Sha256::new();
    let mut total = 0i64;
    let mut count = 0i64;
    let mut rows=sqlx::query_as::<_,(i64,String,Option<Vec<u8>>)>("SELECT p.page,p.page_sha256,o.body FROM review_context_snapshot_pages p LEFT JOIN review_context_page_objects o ON p.run_id=o.run_id AND p.page_sha256=o.sha256 WHERE p.run_id=? AND p.snapshot_sha256=? ORDER BY p.page")
        .bind(run.to_string()).bind(digest).fetch(&mut *conn);
    while let Some((page, hash, body)) = rows.try_next().await? {
        let body = body.ok_or(AccessError::IntegrityMismatch)?;
        if page != count
            || total >= size
            || body.len() as i64 != (size - total).min(super::PAGE_BYTES as i64)
            || super::sha256_hex(&body) != hash
        {
            return Err(AccessError::IntegrityMismatch.into());
        }
        total += body.len() as i64;
        count += 1;
        hasher.update(&body);
        spool.write_all(&body)?;
    }
    drop(rows);
    if total != size || format!("{:x}", hasher.finalize()) != digest {
        return Err(AccessError::IntegrityMismatch.into());
    }
    spool.rewind()?;
    let mut found = BTreeMap::new();
    let mut decoder = serde_json::Deserializer::from_reader(BufReader::new(spool.get_mut()));
    Scan {
        run,
        found: &mut found,
        bound: expected.len(),
        scalar: false,
    }
    .deserialize(&mut decoder)?;
    decoder.end()?;
    if found.into_values().ne(expected.iter().cloned()) {
        return Err(AccessError::IntegrityMismatch.into());
    }
    Ok(())
}

struct Scan<'a> {
    run: RunId,
    found: &'a mut BTreeMap<(String, i64), SourceReference>,
    bound: usize,
    scalar: bool,
}
impl Scan<'_> {
    fn child(&mut self, scalar: bool) -> Scan<'_> {
        Scan {
            run: self.run,
            found: self.found,
            bound: self.bound,
            scalar,
        }
    }
}
impl<'de> DeserializeSeed<'de> for Scan<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        d: D,
    ) -> std::result::Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Scan<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("canonical review JSON")
    }
    fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> std::result::Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            let keep = matches!(
                key.as_str(),
                "run_id" | "name" | "producing_generation" | "source_sha256"
            );
            let value = map.next_value_seed(self.child(keep))?;
            if keep {
                fields.insert(key, value);
            }
        }
        if fields.len() == 4 {
            super::collect_sources(self.run, &Value::Object(fields), self.found, self.bound)
                .map_err(serde::de::Error::custom)?;
        }
        Ok(Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> std::result::Result<Value, A::Error> {
        while seq.next_element_seed(self.child(false))?.is_some() {}
        Ok(Value::Null)
    }
    fn visit_str<E>(self, s: &str) -> std::result::Result<Value, E> {
        Ok(if self.scalar {
            Value::String(s.to_owned())
        } else {
            Value::Null
        })
    }
    fn visit_i64<E>(self, v: i64) -> std::result::Result<Value, E> {
        Ok(if self.scalar {
            Value::from(v)
        } else {
            Value::Null
        })
    }
    fn visit_u64<E>(self, v: u64) -> std::result::Result<Value, E> {
        Ok(if self.scalar {
            Value::from(v)
        } else {
            Value::Null
        })
    }
    fn visit_unit<E>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, _v: bool) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_f64<E>(self, _v: f64) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
}
