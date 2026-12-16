use sha2::{Digest, Sha256};
use workflow::snapshot_integrity::{
    verify_complete_pair_v1, SnapshotIntegrityInvalidReasonV1, SnapshotIntegrityV1,
};

const WF: &str = r#"{"workflow":"v1"}"#;
const CAT: &str = r#"{"catalog":"v1"}"#;

fn digest(value: &str) -> String {
    format!("{:x}", Sha256::digest(value.as_bytes()))
}

#[test]
fn complete_pair_verifier_accepts_only_exact_authenticated_quartet() {
    let (wh, ch) = (digest(WF), digest(CAT));
    let SnapshotIntegrityV1::Verified(pair) =
        verify_complete_pair_v1(Some(WF), Some(CAT), Some(&wh), Some(&ch))
    else {
        panic!("complete valid quartet must verify");
    };
    assert_eq!((pair.workflow_json, pair.catalog_json), (WF, CAT));
    assert_eq!(
        verify_complete_pair_v1(None, None, None, None),
        SnapshotIntegrityV1::Absent
    );
}

#[test]
fn complete_pair_verifier_rejects_every_partial_or_blank_presence_state() {
    let (wh, ch) = (digest(WF), digest(CAT));
    let vals = [WF, CAT, &wh, &ch];
    let incomplete =
        SnapshotIntegrityV1::Invalid(SnapshotIntegrityInvalidReasonV1::IncompleteQuartet);
    for m in 1u8..15 {
        let res = verify_complete_pair_v1(
            (m & 1 != 0).then_some(vals[0]),
            (m & 2 != 0).then_some(vals[1]),
            (m & 4 != 0).then_some(vals[2]),
            (m & 8 != 0).then_some(vals[3]),
        );
        assert_eq!(res, incomplete, "mask {m:04b}");
    }
    for i in 0..4 {
        let mut f = vals;
        f[i] = " \n";
        assert_eq!(
            verify_complete_pair_v1(Some(f[0]), Some(f[1]), Some(f[2]), Some(f[3])),
            incomplete
        );
    }
}

#[test]
fn complete_pair_verifier_rejects_malformed_hash_and_digest_mismatch() {
    let (wh, ch) = (digest(WF), digest(CAT));
    let bad_hash = SnapshotIntegrityV1::Invalid(SnapshotIntegrityInvalidReasonV1::MalformedHash);
    for m in [
        "a".repeat(63),
        "A".repeat(64),
        "z".repeat(64),
        format!(" {}", "a".repeat(64)),
    ] {
        assert_eq!(
            verify_complete_pair_v1(Some(WF), Some(CAT), Some(&m), Some(&ch)),
            bad_hash
        );
    }
    assert_eq!(
        verify_complete_pair_v1(
            Some(r#"{"workflow":"tampered"}"#),
            Some(CAT),
            Some(&wh),
            Some(&ch)
        ),
        SnapshotIntegrityV1::Invalid(SnapshotIntegrityInvalidReasonV1::DigestMismatch)
    );
}
