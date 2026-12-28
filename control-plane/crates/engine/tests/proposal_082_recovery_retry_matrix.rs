//! P082 cross-artifact integration proof. Domain owns pure wire/schema contracts;
//! native engine state transitions remain in the engine integration scenarios.
// boundary-no-op: consolidate pure test contracts without changing runtime/auth behavior.

#[test]
fn p082_full_surface_fixture_all_readbacks_pass_schema_validation() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = std::process::Command::new("python3")
        .arg(root.join("scripts/materialize-p082-fixture.py"))
        .status()
        .expect("run the P082 fixture generator");
    assert!(
        status.success(),
        "P082 fixture generator exited with {status}"
    );
    let fixture_path = root
        .join("control-plane/contracts/rollout/operator-readback/p082-full-surface.fixture.json");
    let fixture_text = std::fs::read_to_string(&fixture_path).unwrap_or_else(|err| {
        panic!(
            "P082 fixture must be readable at {}: {err}",
            fixture_path.display()
        )
    });
    let fixture: serde_json::Value = serde_json::from_str(&fixture_text)
        .expect("p082-full-surface.fixture.json must be valid JSON");

    fn walk_and_validate(value: &serde_json::Value, path: &str, failures: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("schema_version").and_then(|v| v.as_str())
                    == Some("p082_recovery_matrix_readback_v1")
                {
                    if !domain::recovery_matrix::validate_readback_v1_shape(value) {
                        let scenario = map
                            .get("scenario_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("unknown");
                        failures.push(format!("{path} (scenario_id={scenario})"));
                    }
                }
                for (key, child) in map {
                    walk_and_validate(child, &format!("{path}.{key}"), failures);
                }
            }
            serde_json::Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    walk_and_validate(child, &format!("{path}[{i}]"), failures);
                }
            }
            _ => {}
        }
    }

    let mut failures = Vec::new();
    walk_and_validate(&fixture, "$", &mut failures);
    assert!(
        failures.is_empty(),
        "P082 fixture: the following readback objects failed validate_readback_v1_shape:\n{}",
        failures.join("\n")
    );
}
