// boundary-no-op: shared test setup for GraphQL and MCP readback.
use std::fs;
use std::path::{Path, PathBuf};

const P041_FIXTURES: &[&str] = &[
    "proposal-loop-basic",
    "implementation-refine-review",
    "approval-pause-resume",
    "retry-recovery-flow",
    "cancelled-or-blocked-run",
    "terminal-report-evidence",
    "projection-readback-surface",
];

pub(crate) fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("boundary crate should be under control-plane/crates")
        .to_path_buf()
}

fn control_plane_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("boundary crate should be under control-plane/crates")
        .to_path_buf()
}

pub(crate) fn p041_selected_fixtures() -> Vec<&'static str> {
    match std::env::var("P041_ONLY_FIXTURE") {
        Ok(raw) if !raw.trim().is_empty() => {
            let requested = raw.trim().to_string();
            let fixture = P041_FIXTURES
                .iter()
                .copied()
                .find(|candidate| *candidate == requested.as_str())
                .unwrap_or_else(|| {
                    panic!("P041_ONLY_FIXTURE {requested:?} is not in P041_FIXTURES")
                });
            vec![fixture]
        }
        _ => P041_FIXTURES.to_vec(),
    }
}

pub(crate) fn p041_report_path(fixture_id: &str) -> PathBuf {
    control_plane_root()
        .join("target/parity/reports")
        .join(p041_generation_id())
        .join(fixture_id)
        .join("behavioral-diff-report.json")
}

pub(crate) fn p041_replay_path(fixture_id: &str) -> PathBuf {
    control_plane_root()
        .join("target/parity/work")
        .join(p041_generation_id())
        .join(fixture_id)
        .join("server-replay.json")
}

fn p041_generation_id() -> String {
    let generation_id = std::env::var("P041_PUBLICATION_GENERATION_ID")
        .unwrap_or_else(|_| "unscoped-fixture-replay".to_string());
    assert_safe_p041_generation_id(&generation_id);
    generation_id
}

fn assert_safe_p041_generation_id(raw: &str) {
    if raw == "unscoped-fixture-replay" {
        return;
    }
    let valid_prefix = raw.starts_with("p041-");
    let valid_chars = raw
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | ':' | 'T' | 'Z'));
    assert!(
        valid_prefix
            && valid_chars
            && !raw.contains("..")
            && !raw.contains('/')
            && !raw.contains('\\'),
        "P041_PUBLICATION_GENERATION_ID must be a safe path segment"
    );
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(path).expect("read JSON")).expect("parse JSON")
}

pub(crate) fn p041_report(fixture_id: &str) -> serde_json::Value {
    read_json(&p041_report_path(fixture_id))
}

pub(crate) fn p041_replay(fixture_id: &str) -> serde_json::Value {
    read_json(&p041_replay_path(fixture_id))
}

pub(crate) fn write_p041_report(fixture_id: &str, report: &serde_json::Value) {
    fs::write(
        p041_report_path(fixture_id),
        serde_json::to_string_pretty(report).expect("serialize P041 report"),
    )
    .expect("write P041 report");
}

pub(crate) fn update_p041_surface(
    report: &mut serde_json::Value,
    surface: &str,
    actual: serde_json::Value,
    collector_owner: &str,
    investigation_hint: &str,
) {
    let comparisons = report["surface_comparisons"]
        .as_array_mut()
        .expect("surface_comparisons");
    let comparison = comparisons
        .iter_mut()
        .find(|item| item["surface"] == serde_json::json!(surface))
        .expect("surface comparison");
    let expected = comparison["expected"].clone();
    let matched = expected == actual;
    comparison["actual"] = actual.clone();
    comparison["collector_owner"] = serde_json::json!(collector_owner);
    comparison["status"] = serde_json::json!(if matched { "matched" } else { "diverged" });

    let divergences = report["divergences"].as_array_mut().expect("divergences");
    divergences.retain(|item| item["owner_surface"] != serde_json::json!(surface));
    if !matched {
        divergences.push(serde_json::json!({
            "path": format!("$.{surface}"),
            "expected": expected,
            "actual": actual,
            "severity": "blocking",
            "owner_surface": surface,
            "investigation_hint": investigation_hint
        }));
    }
    let blocking_count = divergences
        .iter()
        .filter(|item| item["severity"] == "blocking")
        .count();
    report["summary"]["blocking_count"] = serde_json::json!(blocking_count);
    report["verdict"] = serde_json::json!(if blocking_count == 0 { "ready" } else { "red" });
}
