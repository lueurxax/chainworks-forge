use std::fs;
use std::path::PathBuf;

use domain::codex_model_variant_policy::{
    load_pinned_policy_v1, parse_policy_json_v1, AUTHORED_CODEX_PROVIDER, CANONICAL_CODEX_PROVIDER,
    CODEX_MODEL_VARIANT_POLICY_BYTES_V1, CODEX_MODEL_VARIANT_POLICY_SHA256_V1,
};

fn valid_fixture() -> Vec<u8> {
    let root = std::env::current_dir()
        .unwrap()
        .ancestors()
        .find(|c| {
            c.join("examples/agents/codex-model-variant-matrix.v1.json")
                .is_file()
                && c.join("control-plane/Cargo.toml").is_file()
        })
        .map(PathBuf::from)
        .expect("repo root");
    fs::read(root.join("examples/agents/codex-model-variant-matrix.v1.json")).unwrap()
}

fn err_code(bytes: &[u8]) -> &'static str {
    parse_policy_json_v1(bytes).unwrap_err().code()
}

#[test]
fn pinned_policy_bytes_and_matrix_are_exact() {
    let bytes = valid_fixture();
    assert_eq!(
        (bytes.len(), CODEX_MODEL_VARIANT_POLICY_BYTES_V1),
        (2_436, 2_436)
    );
    assert_eq!(
        CODEX_MODEL_VARIANT_POLICY_SHA256_V1,
        "e708303e1acf80e5efced00d4fdae0f07648fe50848c827a807cc8ffc4e10b56"
    );
    let p = load_pinned_policy_v1(&bytes).unwrap();
    assert_eq!(
        (p.provider.as_str(), p.canonical_provider.as_str()),
        (AUTHORED_CODEX_PROVIDER, CANONICAL_CODEX_PROVIDER)
    );
    assert_eq!((p.variants.len(), p.production_profiles.len()), (7, 10));
    assert_eq!(
        p.production_profile("codex_orchestrator_high")
            .unwrap()
            .model_id,
        "gpt-6.1-sol"
    );
    assert_eq!(
        p.production_profile("codex_audit_high").unwrap().effort,
        "high"
    );
    for model in ["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna", "gpt-6-sol"] {
        assert!(
            p.variant(model).is_some()
                && !p.production_profiles.iter().any(|r| r.model_id == model)
        );
    }
    for model in ["gpt-5.6-luna", "gpt-6-luna"] {
        assert!(!p
            .variant(model)
            .unwrap()
            .allowed_efforts
            .iter()
            .any(|e| e == "ultra"));
    }
}

#[test]
fn sol_6_1_refresh_preserves_historical_variants_and_effort_lanes() {
    let p = load_pinned_policy_v1(&valid_fixture()).unwrap();
    let (new, old) = (
        p.variant("gpt-6.1-sol").unwrap(),
        p.variant("gpt-6-sol").unwrap(),
    );
    assert_eq!(
        (new.display_name.as_str(), old.display_name.as_str()),
        ("Sol 6.1", "Sol 6")
    );
    assert_eq!(new.allowed_efforts, old.allowed_efforts);
    assert_eq!(
        p.production_profiles
            .iter()
            .filter(|r| r.model_id == "gpt-6.1-sol")
            .count(),
        6
    );
    assert!(!p
        .production_profiles
        .iter()
        .any(|r| r.model_id == "gpt-6-sol"));
    assert!(p.production_profiles.iter().all(|r| r.effort == "high"));
}

#[test]
fn parser_rejects_ultra_for_both_luna_generations() {
    for model in ["gpt-5.6-luna", "gpt-6-luna"] {
        let mut p: serde_json::Value = serde_json::from_slice(&valid_fixture()).unwrap();
        let vars = p["variants"].as_array_mut().unwrap();
        vars.retain(|r| r["model_id"] != "gpt-5.6-luna" && r["model_id"] != "gpt-6-luna");
        vars.push(serde_json::json!({"model_id": model, "display_name": "Luna under test", "allowed_efforts": ["high", "ultra"]}));
        for row in p["production_profiles"].as_array_mut().unwrap() {
            if row["backend_profile_id"] == "codex_ops_low" {
                row["model_id"] = model.into();
            }
        }
        assert_eq!(
            err_code(&serde_json::to_vec(&p).unwrap()),
            "policy_schema_invalid"
        );
    }
}

#[test]
fn parser_rejects_duplicate_keys_and_unknown_fields() {
    for raw in [
        r#"{"schema_version":1,"schema_version":1,"policy_id":"codex_model_variant_matrix_v1","provider":"codex_acp","canonical_provider":"codex","variants":[],"production_profiles":[]}"#,
        r#"{"schema_version":1,"policy_id":"codex_model_variant_matrix_v1","provider":"codex_acp","canonical_provider":"codex","variants":[],"production_profiles":[],"unexpected":true}"#,
    ] {
        assert_eq!(err_code(raw.as_bytes()), "policy_schema_invalid");
    }
}

#[test]
fn parser_rejects_duplicate_ids_and_invalid_production_rows() {
    let text = String::from_utf8(valid_fixture()).unwrap();
    for (from, to) in [
        (
            "\"model_id\": \"gpt-5.6-terra\"",
            "\"model_id\": \"gpt-5.6-sol\"",
        ),
        (
            "\"model_id\": \"gpt-6.1-sol\",\n      \"effort\": \"high\"",
            "\"model_id\": \"gpt-5.6\",\n      \"effort\": \"high\"",
        ),
        (
            "\"model_id\": \"gpt-6-luna\",\n      \"effort\": \"high\"",
            "\"model_id\": \"gpt-6-luna\",\n      \"effort\": \"ultra\"",
        ),
        (
            "\"model_id\": \"gpt-6-astra\",\n      \"effort\": \"high\"",
            "\"model_id\": \"gpt-6-astra\",\n      \"effort\": \"ultra\"",
        ),
    ] {
        assert_eq!(
            err_code(text.replacen(from, to, 1).as_bytes()),
            "policy_schema_invalid"
        );
    }
}

#[test]
fn pinned_loader_distinguishes_byte_integrity_from_schema_errors() {
    let bytes = valid_fixture();
    let (mut bad_head, mut trailing) = (bytes.clone(), bytes.clone());
    bad_head[0] = b'[';
    trailing.push(b'\n');
    for m in [bytes[..bytes.len() - 1].to_vec(), bad_head, trailing] {
        assert_eq!(
            load_pinned_policy_v1(&m).unwrap_err().code(),
            "policy_bytes_mismatch"
        );
    }
    assert_eq!(err_code(&[0xff, b'\n']), "policy_schema_invalid");
}
