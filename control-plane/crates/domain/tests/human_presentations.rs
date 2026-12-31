use std::collections::BTreeMap;

use domain::human_presentations::{
    contract_from_snapshot, verify_components, verify_manifest, PresentationContract,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Vectors {
    vectors: Vec<Vector>,
}
#[derive(Deserialize)]
struct Vector {
    name: String,
    manifest_utf8: String,
    bundle_sha256: String,
    components: Vec<Component>,
}
#[derive(Deserialize)]
struct Component {
    id: String,
    utf8: String,
}

fn vectors() -> Vec<Vector> {
    serde_json::from_str::<Vectors>(include_str!(
        "../../../../examples/fixtures/p116/manifest-vectors.json"
    ))
    .unwrap()
    .vectors
}

#[test]
fn exact_saved_manifest_bytes_bind_single_and_composite_material() {
    for vector in vectors() {
        let manifest =
            verify_manifest(vector.manifest_utf8.as_bytes(), &vector.bundle_sha256).unwrap();
        assert_eq!(manifest.version_id, format!("material-{}", vector.name));
        let bodies = vector
            .components
            .into_iter()
            .map(|c| (c.id, c.utf8.into_bytes()))
            .collect();
        verify_components(&manifest, &bodies).unwrap();
    }
}

#[test]
fn reserialized_json_cannot_replace_the_saved_preimage() {
    let vector = vectors().remove(0);
    let parsed: serde_json::Value = serde_json::from_str(&vector.manifest_utf8).unwrap();
    let reformatted = serde_json::to_vec_pretty(&parsed).unwrap();
    assert!(verify_manifest(&reformatted, &vector.bundle_sha256).is_err());
}

#[test]
fn component_hash_cannot_replace_bundle_hash() {
    let vector = vectors().remove(0);
    let manifest = verify_manifest(vector.manifest_utf8.as_bytes(), &vector.bundle_sha256).unwrap();
    assert!(verify_manifest(vector.manifest_utf8.as_bytes(), &manifest.parts[0].sha256).is_err());
}

#[test]
fn missing_corrupt_and_wrong_length_required_parts_fail_closed() {
    let vector = vectors().remove(1);
    let manifest = verify_manifest(vector.manifest_utf8.as_bytes(), &vector.bundle_sha256).unwrap();
    let bodies: BTreeMap<_, _> = vector
        .components
        .into_iter()
        .map(|c| (c.id, c.utf8.into_bytes()))
        .collect();
    let mut missing = bodies.clone();
    missing.remove("evidence");
    assert!(verify_components(&manifest, &missing).is_err());
    let mut corrupt = bodies.clone();
    corrupt.get_mut("presentation").unwrap()[0] ^= 1;
    assert!(verify_components(&manifest, &corrupt).is_err());
    let mut truncated = bodies;
    truncated.get_mut("captions").unwrap().pop();
    assert!(verify_components(&manifest, &truncated).is_err());
}

#[test]
fn frozen_contract_absence_preserves_legacy_but_unknown_values_fail_closed() {
    assert_eq!(
        contract_from_snapshot(None, "gate").unwrap(),
        PresentationContract::Legacy
    );
    assert_eq!(
        contract_from_snapshot(
            Some(r#"{"workflow":{"states":{"gate":{"type":"manual_gate"}}}}"#),
            "gate"
        )
        .unwrap(),
        PresentationContract::Legacy
    );
    assert_eq!(
        contract_from_snapshot(
            Some(r#"{"workflow":{"states":{"gate":{"presentation_contract":"immutable_v1"}}}}"#),
            "gate"
        )
        .unwrap(),
        PresentationContract::ImmutableV1
    );
    assert_eq!(contract_from_snapshot(Some(r#"{"workflow":{"id":"wf"},"states":{"gate":{"presentation_contract":"immutable_v1"}}}"#), "gate").unwrap(), PresentationContract::ImmutableV1);
    assert!(contract_from_snapshot(
        Some(r#"{"workflow":{"states":{"gate":{"presentation_contract":"future"}}}}"#),
        "gate"
    )
    .is_err());
    assert!(contract_from_snapshot(Some("invalid JSON"), "gate").is_err());
}
