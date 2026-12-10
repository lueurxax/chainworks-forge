//! Validate the complete accepted attempt while retaining only the selected
//! byte range. JSON pointers use the shared validating raw-token span parser.
use super::EvidenceError;
use anyhow::Result;
use domain::{
    review_context::EvidenceSelector,
    review_evidence::{select_fragment, MAX_FRAGMENT},
};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read};

pub(super) fn read(
    mut file: File,
    accepted_size: Option<i64>,
    digest: &str,
    selector: &EvidenceSelector,
) -> Result<Vec<u8>> {
    let size = file.metadata().map_err(|_| EvidenceError::NotFound)?.len();
    // Current settlement pins the accepted byte count; pre-size receipts can
    // also recover it from their immutable, same-run workflow mirror. For
    // older file-only rows use the output bound enforced by admission.
    if let Some(recorded) = accepted_size {
        if u64::try_from(recorded).ok() != Some(size) {
            return Err(EvidenceError::IntegrityMismatch.into());
        }
    } else if size > engine::contracts::DEFAULT_EXPECTED_OUTPUT_MAX_BYTES {
        return Err(EvidenceError::IntegrityMismatch.into());
    }
    let keep = match *selector {
        EvidenceSelector::Bytes { start, end } if start > end || end > size => {
            Err(EvidenceError::InvalidSelector)
        }
        EvidenceSelector::Bytes { start, end } if end - start > MAX_FRAGMENT as u64 => {
            Err(EvidenceError::FragmentTooLarge)
        }
        EvidenceSelector::Bytes { start, end } => Ok(start..end),
        EvidenceSelector::JsonPointer { .. } => Ok(0..size),
    };
    let mut hash = Sha256::new();
    let mut retained = Vec::new();
    let mut buffer = [0; 64 * 1024];
    let mut offset = 0u64;
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|_| EvidenceError::NotFound)?;
        if n == 0 {
            break;
        }
        if n as u64 > size - offset {
            return Err(EvidenceError::IntegrityMismatch.into());
        }
        hash.update(&buffer[..n]);
        if let Ok(range) = &keep {
            let start = range.start.saturating_sub(offset).min(n as u64) as usize;
            let end = range.end.saturating_sub(offset).min(n as u64) as usize;
            retained.extend_from_slice(&buffer[start..end]);
        }
        offset += n as u64;
    }
    if offset != size || format!("{:x}", hash.finalize()) != digest {
        return Err(EvidenceError::IntegrityMismatch.into());
    }
    keep?;
    match selector {
        EvidenceSelector::Bytes { .. } => Ok(retained),
        EvidenceSelector::JsonPointer { .. } => Ok(select_fragment(&retained, selector)?.to_vec()),
    }
}
