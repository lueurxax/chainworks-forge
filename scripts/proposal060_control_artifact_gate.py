import json
import sys
from pathlib import Path

artifact_path = Path(sys.argv[1])
expected_schema = sys.argv[2]
expected_revision = sys.argv[3]
gate_name = sys.argv[4]


def fail(message: str) -> None:
    raise SystemExit(f"{gate_name}: {message}")


if not artifact_path.is_file():
    fail(f"missing control artifact {artifact_path}")
try:
    payload = json.loads(artifact_path.read_text(encoding="utf-8"))
except json.JSONDecodeError as exc:
    fail(f"{artifact_path} is not valid JSON: {exc}")
if not isinstance(payload, dict):
    fail(f"{artifact_path} must contain one top-level JSON object")

schema = payload.get("schema") if payload.get("schema") is not None else payload.get("schema_version")
if schema != expected_schema:
    fail(f"{artifact_path} schema mismatch: expected {expected_schema!r}, got {schema!r}")

revision = payload.get("proposal_revision_id")
if revision != expected_revision:
    fail(f"{artifact_path} proposal_revision_id mismatch: expected {expected_revision!r}, got {revision!r}")


def has_present_path(obj, path):
    current = obj
    for key in path:
        if not isinstance(current, dict) or key not in current:
            return False
        current = current[key]
    if isinstance(current, str):
        return bool(current.strip())
    return bool(current) if isinstance(current, (list, dict)) else current is not None


PRODUCER_EVIDENCE_PATHS = (
    ("producer_output_timestamp",), ("produced_at",), ("source_commit",),
    ("source_commit_sha",), ("source", "commit"), ("source", "commit_sha"),
)
if not any(has_present_path(payload, path) for path in PRODUCER_EVIDENCE_PATHS):
    fail(f"{artifact_path} must name its current producer output timestamp or source commit")


def normalized_term(term):
    return term.lower().replace("-", "_").replace(" ", "_").replace("/", "_")


def normalized_payload_text(obj):
    return normalized_term(json.dumps(obj, sort_keys=True, separators=(",", ":")))


def has_any(text, terms):
    return any(normalized_term(t) in text for t in terms)


def has_all(text, terms):
    return all(normalized_term(t) in text for t in terms)


def matches_any_clause(text, clauses):
    return any(has_all(text, clause) for clause in clauses)


def fail_if_missing(heading, missing):
    if missing:
        fail(f"{artifact_path} is missing {heading}: " + ", ".join(missing))


def iter_mapping_records(obj):
    if isinstance(obj, dict):
        yield obj
        for value in obj.values():
            yield from iter_mapping_records(value)
    elif isinstance(obj, list):
        for value in obj:
            yield from iter_mapping_records(value)


def iter_path_values(obj, predicate, path=()):
    if isinstance(obj, dict):
        for key, value in obj.items():
            current = path + (str(key),)
            if predicate("_".join(normalized_term(part) for part in current)):
                yield value
            yield from iter_path_values(value, predicate, current)
    elif isinstance(obj, list):
        for index, value in enumerate(obj):
            yield from iter_path_values(value, predicate, path + (str(index),))


PAYLOAD_TEXT = normalized_payload_text(payload)
RECORDS = [(r, normalized_payload_text(list(r.keys())), normalized_payload_text(r)) for r in iter_mapping_records(payload)]


def require_term_groups(schema_name, groups):
    fail_if_missing(f"minimum {schema_name} coverage", [label for label, terms in groups if not has_any(PAYLOAD_TEXT, terms)])


def require_clauses(heading, clauses):
    fail_if_missing(heading, [label for label, terms in clauses if not has_all(PAYLOAD_TEXT, terms)])


def require_ticket_map_acceptance_coverage():
    acceptance_clauses = (
        ("AC1 proposal_review_router SystemTask", ("proposal_review_router", "systemtask")),
        ("AC2 successful/failed routing artifacts", ("agentselectionplanv1", "routingreceipt", "validationfailurejson")),
        ("AC3 compiled dynamic binding snapshot", ("compileddynamicagentbinding", "resolvedagent", "rollout_wave")),
        ("AC4 dynamic_parallel materialization idempotency", ("dynamic_parallel", "idempotent")),
        ("AC5 selected_outputs_from aggregation", ("selected_outputs_from", "stale", "unselected")),
        ("AC6 legacy fixed quartet", ("legacy_fixed", "fixed_quartet")),
        ("AC7 Phase 3 core specialist golden-output validation", ("phase_3_core", "golden_output")),
        ("AC8 disabled later-wave materialization guard", ("disabled_later_wave", "materialized")),
        ("AC9 operator routing UI", ("operator_ui", "routing_progress", "under_specified", "evidence_redaction")),
        ("AC10 evidence projection surfaces", ("graphql", "mcp", "swift_debug", "evidence_projection")),
        ("AC11 Phase 0b control artifacts", ("phase_0b", "control_artifacts", "proposal_060")),
        ("AC12 implementation_ticket_map fields", ("implementation_ticket_map", "reviewer_lens", "cross_phase_slip")),
        ("AC13 shadow cutover gates", ("shadow_cutover", "quality", "budget", "rollback")),
    )
    mapping_field_groups = (
        ("owner", ("owner",)), ("phase", ("phase",)), ("files/modules", ("files", "modules")),
        ("test gate", ("test_gate", "test gate")), ("reviewer lens", ("reviewer_lens", "reviewer lens")),
        ("high-parity-risk flag", ("high_parity_risk", "high-parity-risk")),
        ("joint-review lens", ("joint_review", "swift_rust", "swift/rust")),
        ("cross-phase slip status", ("cross_phase_slip", "cross-phase slip")),
    )
    key_terms = {normalized_term(t) for _, terms in mapping_field_groups for t in terms}
    mapping_records = [rtext for _, ktext, rtext in RECORDS if any(t in ktext for t in key_terms)]

    missing_ac = []
    for label, terms in acceptance_clauses:
        matched = [rt for rt in mapping_records if has_all(rt, terms)]
        if not matched:
            missing_ac.append(label)
        elif (unmapped := [fl for fl, fterms in mapping_field_groups if not any(has_any(rt, fterms) for rt in matched)]):
            missing_ac.append(f"{label} mapping fields ({', '.join(unmapped)})")
    fail_if_missing("required implementation_ticket_map_v1 detail", missing_ac)

    missing = []
    for deliverable in ("routing_contract_fixtures_v1", "frozen_snapshot_helper_inventory_v1"):
        matched = [rt for _, _, rt in RECORDS if normalized_term(deliverable) in rt]
        if not matched:
            missing.append(f"{deliverable} ticket")
        elif not any("high_parity_risk" in rt and "owner" in rt and has_any(rt, ("joint_review", "swift_rust")) for rt in matched):
            missing.append(f"{deliverable} high-parity joint-review ownership")
    fail_if_missing("implementation_ticket_map_v1 parity-risk controls", missing)


def require_baseline_shadow_corpus():
    collections = [
        (val if isinstance(val, list) else list(val.values()))
        for val in iter_path_values(payload, lambda k: "corpus" in k)
        if isinstance(val, (list, dict)) and val
    ]
    if not collections:
        fail(f"{artifact_path} is missing proposal_review_baseline_v1 shadow corpus membership")
    largest = max(collections, key=len)
    if not 5 <= len(largest) <= 8:
        fail(f"{artifact_path} proposal_review_baseline_v1 shadow corpus must contain 5-8 proposals; found {len(largest)}")
    corpus_text = normalized_payload_text(largest)
    coverage_groups = (
        ("UI-only", (("ui_only",), ("ui", "macos"), ("ui", "swiftui"))),
        ("Rust backend", (("rust_backend",), ("rust", "backend"), ("rust", "control_plane"))),
        ("security/API", (("security_api",), ("security", "api"), ("graphql", "security"))),
        ("reliability/retry", (("reliability_retry",), ("reliability", "retry"), ("resume", "retry"))),
        ("rollout", (("rollout",), ("cutover",), ("release",))),
        ("mixed-stack", (("mixed_stack",), ("mixed", "stack"), ("swift", "rust"), ("macos", "rust"))),
    )
    fail_if_missing(
        "proposal_review_baseline_v1 shadow corpus coverage",
        [label for label, clauses in coverage_groups if not matches_any_clause(corpus_text, clauses)],
    )


def require_baseline_dependency_confirmations():
    checks = (
        ("P017 informative-only confirmation", has_all(PAYLOAD_TEXT, ("p017", "informative_only"))),
        ("P047 extension or local compiler fallback", "p047" in PAYLOAD_TEXT and has_any(PAYLOAD_TEXT, ("extension", "fallback"))),
        ("token measurement mode decision", "token_measurement_mode" in PAYLOAD_TEXT),
    )
    fail_if_missing("proposal_review_baseline_v1 dependency confirmations", [label for label, ok in checks if not ok])


def require_storage_compatibility_matrix_entity_coverage():
    entities = (
        ("SystemExecution", "systemexecution"), ("RoutingReceipt", "routingreceipt"),
        ("AgentSelectionPlanV1", "agentselectionplanv1"), ("DynamicMaterializationRecord", "dynamicmaterializationrecord"),
        ("ReviewCorpusBundleV2", "reviewcorpusbundlev2"),
    )
    behaviors = (
        ("old-run readback", ("old_run_readback", "old run readback")),
        ("rollback readback", ("rollback_readback", "rollback readback")),
        ("GraphQL exposure", ("graphql",)), ("MCP exposure", ("mcp",)),
        ("report precedence", ("report_precedence", "report")),
        ("recovery precedence", ("recovery_precedence", "recovery")),
        ("migration behavior", ("migration_behavior", "migration")),
    )
    row_keys = ("entity", "artifact", "contract", "record", "row", "name")
    missing = []
    for label, term in entities:
        matched = [r for r, kt, rt in RECORDS if term in rt and any(k in kt for k in row_keys)]
        if not matched:
            missing.append(f"{label} matrix row")
        elif (absent := [bl for bl, bterms in behaviors if not has_any(normalized_payload_text(matched), bterms)]):
            missing.append(f"{label} ({', '.join(absent)})")
    fail_if_missing("storage_compatibility_matrix_v1 per-entity coverage", missing)


def require_routing_fixture_reviewer_count_coverage():
    count_records = [
        (r, rt) for r, kt, rt in RECORDS
        if any(t in kt for t in ("reviewer_count", "selected_count", "selected_reviewers", "selected_agents"))
    ]
    if not count_records:
        fail(f"{artifact_path} is missing routing_contract_fixtures_v1 selected reviewer count coverage")
    missing = []
    for count in (2, 3, 4, 5):
        matched = [r for r, rt in count_records if str(count) in rt]
        if not matched:
            missing.append(f"{count} selected reviewers")
        elif not has_all(normalized_payload_text(matched), ("dynamic_parallel", "selected_outputs_from")):
            missing.append(f"{count} reviewer dynamic_parallel/selected_outputs_from coverage")
    fail_if_missing("routing_contract_fixtures_v1 selected reviewer count coverage", missing)


def require_routing_fixture_deterministic_parity():
    parity_records = [r for r, kt, rt in RECORDS if "same_input" in rt or "deterministic_parity" in kt]
    if not parity_records:
        fail(f"{artifact_path} is missing routing_contract_fixtures_v1 deterministic Swift/Rust parity cases: same fixture input")
    parity_text = normalized_payload_text(parity_records)
    required_terms = (
        ("same fixture input", ("same_input", "same fixture input")),
        ("Swift implementation", ("swift",)), ("Rust implementation", ("rust",)),
        ("selected order", ("selected_order", "selected order")),
        ("evidence IDs", ("evidence_ids", "evidence id")), ("plan_hash", ("plan_hash",)),
    )
    fail_if_missing(
        "routing_contract_fixtures_v1 deterministic Swift/Rust parity cases",
        [label for label, terms in required_terms if not has_any(parity_text, terms)],
    )


def require_routing_fixture_metadata_required_fields():
    required_fields = (
        "routing_id", "family", "capabilities", "stacks", "surfaces",
        "risks", "enabled_for_proposal_review", "rollout_wave",
    )
    collections = list(iter_path_values(
        payload, lambda k: "routing_metadata" in k and ("required_fields" in k or k.endswith("fields"))
    ))
    text = normalized_payload_text(collections) if collections else ""
    fail_if_missing(
        "routing_contract_fixtures_v1 routing metadata required fields",
        list(required_fields) if not collections else [f for f in required_fields if normalized_term(f) not in text],
    )


def require_routing_fixture_catalog_launch_scope():
    reviewer_groups = (
        ("existing reviewer", ("proposal_reviewer_product_owner", "proposal_reviewer_ux", "proposal_reviewer_ui", "proposal_reviewer_architect")),
        ("phase_3_core reviewer", (
            "proposal_reviewer_macos", "proposal_reviewer_apple_architect", "proposal_reviewer_rust_architect",
            "proposal_reviewer_reliability", "proposal_reviewer_security", "proposal_reviewer_api_contract",
            "proposal_reviewer_observability_rollout",
        )),
        ("later-wave reviewer", (
            "proposal_reviewer_ios", "proposal_reviewer_web", "proposal_reviewer_design",
            "proposal_reviewer_golang", "proposal_reviewer_dba", "proposal_reviewer_performance",
        )),
    )
    missing = [f"{prefix} {r}" for prefix, reviewers in reviewer_groups for r in reviewers if normalized_term(r) not in PAYLOAD_TEXT]
    missing.extend(
        label for label, terms in (
            ("enabled phase_3_core executable scope", ("phase_3_core", "enabled_for_proposal_review", "true")),
            ("disabled later-wave executable guard", ("later_wave", "enabled_for_proposal_review", "false")),
            ("disabled rollout-wave materialization rejection", ("disabled_by_rollout_wave", "cannot_materialize")),
        )
        if not has_all(PAYLOAD_TEXT, terms)
    )
    fail_if_missing("routing_contract_fixtures_v1 catalog launch scope", missing)


def require_frozen_snapshot_inventory_reader_mappings():
    records = [rt for _, kt, rt in RECORDS if "reader" in kt]
    if not records:
        fail(f"{artifact_path} is missing frozen_snapshot_helper_inventory_v1 reader mappings")
    if not has_any(PAYLOAD_TEXT, ("repo_search", "search_pattern", "rg", "grep", "file_match")):
        fail(f"{artifact_path} is missing frozen_snapshot_helper_inventory_v1 repo search evidence")
    unmapped = []
    for index, rt in enumerate(records, start=1):
        for msg, ok in (
            ("post-start scope", has_any(rt, ("post_start", "post-start"))),
            ("workflow/catalog surface", has_any(rt, ("workflow", "catalog"))),
            ("snapshot-backed, legacy fallback, or removal ticket mapping", has_any(rt, ("snapshot_backed", "legacy_fallback", "removal_ticket"))),
        ):
            if not ok:
                unmapped.append(f"reader row {index} missing {msg}")
    fail_if_missing("frozen_snapshot_helper_inventory_v1 row detail", unmapped)


def require_fixed_quartet_inventory_surface_coverage():
    required_surfaces = (
        ("Swift", ("swift",)), ("Rust", ("rust",)), ("fixtures", ("fixtures", "fixture")),
        ("reports", ("reports", "report")), ("feedback fidelity", ("feedback_fidelity", "feedback")),
        ("rereview scope", ("rereview_scope", "rereview")), ("UI views", ("ui_views", "ui_view", "ui")),
    )
    records = [
        rt for _, kt, rt in RECORDS
        if has_any(rt, ("product_owner", "ux", "architect", "fixed_quartet"))
        and any(t in kt for t in ("surface", "module", "path", "assumption", "scope"))
    ]
    missing = []
    for label, terms in required_surfaces:
        matched = [rt for rt in records if has_any(rt, terms)]
        if not matched:
            missing.append(f"{label} surface")
        elif not any(has_any(rt, ("migration", "legacy_behavior", "intentional_legacy")) for rt in matched):
            missing.append(f"{label} migration or legacy behavior")
    fail_if_missing("hardcoded_fixed_quartet_inventory_v1 surface coverage", missing)


def require_routing_calibration_expected_selection_rows():
    sel_keys = ("expected_selection", "selected_reviewers", "selected_agents", "expected_outcome")
    records = [(kt, rt) for r, kt, rt in RECORDS if any(normalized_term(str(k)) in ("scenario", "case") for k in r.keys())]
    missing = [f"scenario row {i} expected selection" for i, (kt, _) in enumerate(records, start=1) if not any(t in kt for t in sel_keys)]
    required_scenarios = (
        ("UI/macOS", (("ui", "macos"), ("ui_only",))), ("Rust retry/resume", (("rust", "retry", "resume"),)),
        ("security/API", (("security", "api"),)), ("reliability", (("reliability",),)), ("rollout", (("rollout",),)),
        ("under-specified", (("under_specified",), ("under-specified",))),
        ("override", (("override", "force_include", "force_exclude"),)),
        ("mandatory-overflow", (("mandatory_overflow",), ("mandatory-overflow",))),
    )
    for label, clauses in required_scenarios:
        matched = [(kt, rt) for kt, rt in records if matches_any_clause(rt, clauses)]
        if not matched:
            missing.append(f"{label} scenario")
        elif not any(any(t in kt for t in sel_keys) for kt, _ in matched):
            missing.append(f"{label} expected selection")

    for clauses, req_all, req_any, msg in (
        ((("under_specified",), ("under-specified",)), ("product_owner", "architect"), ("warning", "caution"), "under-specified fallback product_owner plus architect caution"),
        ((("mandatory_overflow",), ("mandatory-overflow",)), ("select_top_5", "mandatory_overflow_pruned", "rejected_alternatives"), (), "mandatory-overflow prune-with-warning outcome"),
    ):
        matched = [rt for _, rt in records if matches_any_clause(rt, clauses)]
        if matched and not any(has_all(rt, req_all) and (not req_any or has_any(rt, req_any)) for rt in matched):
            missing.append(msg)
    fail_if_missing("routing_calibration_report_v1 expected selection rows", missing)


contract_term_groups = {
    "proposal_review_baseline_v1": (
        ("fixed quartet reviewer count", ("fixed_quartet", "reviewer_count")),
        ("token measurement mode", ("token_measurement_mode", "actual_provider_tokens", "proxy")),
        ("corpus membership", ("corpus", "corpus_membership")),
        ("reviewer outputs", ("reviewer_outputs", "reviewer output")),
        ("quality baseline", ("quality_baseline", "baseline_quality")),
    ),
    "storage_compatibility_matrix_v1": (
        ("old-run readback", ("old_run_readback", "old run readback")),
        ("rollback readback", ("rollback_readback", "rollback readback")),
        ("GraphQL exposure", ("graphql",)), ("MCP exposure", ("mcp",)),
        ("report precedence", ("report_precedence", "report")),
        ("recovery precedence", ("recovery_precedence", "recovery")),
        ("migration behavior", ("migration", "migration_behavior")),
        ("SystemExecution", ("systemexecution", "system_execution")),
        ("RoutingReceipt", ("routingreceipt", "routing_receipt")),
        ("AgentSelectionPlanV1", ("agentselectionplanv1", "agent_selection_plan_v1")),
        ("DynamicMaterializationRecord", ("dynamicmaterializationrecord", "dynamic_materialization_record")),
        ("ReviewCorpusBundleV2", ("reviewcorpusbundlev2", "review_corpus_bundle_v2")),
    ),
    "routing_contract_fixtures_v1": (
        ("Swift parity", ("swift",)), ("Rust parity", ("rust",)),
        ("canonicalization", ("canonicalization", "canonical")),
        ("evidence IDs", ("evidence_ids", "evidence id")), ("scores", ("scores", "score")),
        ("selected order", ("selected_order", "selected order")), ("plan_hash", ("plan_hash",)),
        ("warnings", ("warnings", "warning")),
        ("validation failures", ("validation_failures", "validation failures", "validation_failure")),
        ("override conflicts", ("override_conflict", "force_include", "force_exclude")),
        ("under_specified fallback", ("under_specified",)),
        ("mandatory overflow pruning", ("mandatory_overflow_pruned", "mandatory overflow")),
        ("system.routing DSL", ("system.routing",)), ("dynamic_parallel DSL", ("dynamic_parallel",)),
        ("selected_outputs_from selector", ("selected_outputs_from",)),
        ("compiled-plan snapshots", ("compiled_plan", "compiled plan")),
        ("invalid-case parity matrix", ("invalid_case", "invalid case")),
    ),
    "frozen_snapshot_helper_inventory_v1": (
        ("post-start readers", ("post_start", "post-start")),
        ("workflow snapshot", ("workflow_snapshot", "workflow snapshot")),
        ("catalog snapshot", ("catalog_snapshot", "catalog snapshot")),
        ("snapshot-backed helper", ("snapshot_backed", "snapshot-backed")),
        ("legacy fallback", ("legacy_fallback", "legacy fallback")),
    ),
    "hardcoded_fixed_quartet_inventory_v1": (
        ("product_owner", ("product_owner",)), ("ux", ("ux",)), ("ui", ("ui",)), ("architect", ("architect",)),
        ("migration or legacy behavior", ("migration", "legacy_behavior", "intentional_legacy")),
    ),
    "implementation_ticket_map_v1": (
        ("acceptance criteria", ("acceptance_criteria", "acceptance criterion")),
        ("owner", ("owner",)), ("phase", ("phase",)), ("files/modules", ("files", "modules")),
        ("test gate", ("test_gate", "test gate")), ("reviewer lens", ("reviewer_lens", "reviewer lens")),
        ("high-parity-risk", ("high_parity_risk", "high-parity-risk")),
        ("joint Swift/Rust review", ("joint_review", "swift_rust", "swift/rust")),
        ("cross-phase slip status", ("cross_phase_slip", "cross-phase slip")),
    ),
    "routing_calibration_report_v1": (
        ("UI example", ("ui", "macos")), ("Rust retry/resume example", ("rust", "retry", "resume")),
        ("security/API example", ("security", "api")), ("reliability example", ("reliability",)),
        ("rollout example", ("rollout",)), ("under-specified example", ("under_specified", "under-specified")),
        ("override example", ("override", "force_include", "force_exclude")),
        ("mandatory-overflow example", ("mandatory_overflow", "mandatory-overflow")),
    ),
}

SCHEMA_CLAUSES = {
    "routing_contract_fixtures_v1": (
        ("routing_contract_fixtures_v1 dynamic phase contract", (
            ("system.routing YAML fixture", ("system.routing", "yaml")),
            ("system_task proposal_review_router fixture", ("system_task", "proposal_review_router")),
            ("dynamic_parallel YAML fixture", ("dynamic_parallel", "yaml")),
            ("compiler-owned candidate bindings", ("candidate_bindings",)),
            ("selected_outputs_from selector fixture", ("selected_outputs_from",)),
            ("Swift Codable representation", ("swift", "codable")),
            ("Rust serde representation", ("rust", "serde")),
            ("compiled-plan snapshot", ("compiled_plan", "snapshot")),
            ("invalid-case parity matrix", ("invalid_case", "parity_matrix")),
            ("attempt-scoped selected_outputs_from run identity", ("selected_outputs_from", "run_id", "attempt")),
            ("attempt-scoped selected_outputs_from plan binding", ("selected_outputs_from", "plan_hash", "binding_id")),
            ("attempt-scoped selected_outputs_from execution identity", ("selected_outputs_from", "agent_execution_id", "proposal_review_v1")),
        )),
        ("routing_contract_fixtures_v1 validation guard cases", (
            ("force_include validation", ("force_include",)), ("force_exclude validation", ("force_exclude",)),
            ("mandatory conflict validation", ("mandatory_conflict",)), ("disabled rollout wave validation", ("disabled_rollout_wave",)),
            ("unknown agent validation", ("unknown_agent",)), ("placeholder resolved agent validation", ("placeholder_resolved_agent",)),
        )),
    ),
    "implementation_ticket_map_v1": (
        ("implementation_ticket_map_v1 review_routing ingress path", (
            ("RunStartOptionsV2.review_routing block", ("runstartoptionsv2", "review_routing")),
            ("Swift launch/clone ingress", ("swift", "launch", "clone")),
            ("Rust StartRunCmd ingress", ("startruncmd",)), ("GraphQL startRun ingress", ("graphql", "startrun")),
            ("MCP runs.start ingress", ("mcp", "runs.start")), ("command journal redaction", ("command_journal", "redaction")),
            ("persisted run snapshot truth", ("persisted", "snapshot")),
            ("RoutingReceipt operator actions", ("routingreceipt", "operator_actions")),
            ("AgentSelectionPlanV1 input snapshot hashes", ("agentselectionplanv1", "input_snapshot_hashes")),
        )),
    ),
}

SCHEMA_VALIDATORS = {
    "proposal_review_baseline_v1": (require_baseline_shadow_corpus, require_baseline_dependency_confirmations),
    "storage_compatibility_matrix_v1": (require_storage_compatibility_matrix_entity_coverage,),
    "routing_contract_fixtures_v1": (
        require_routing_fixture_reviewer_count_coverage, require_routing_fixture_deterministic_parity,
        require_routing_fixture_metadata_required_fields, require_routing_fixture_catalog_launch_scope,
    ),
    "frozen_snapshot_helper_inventory_v1": (require_frozen_snapshot_inventory_reader_mappings,),
    "hardcoded_fixed_quartet_inventory_v1": (require_fixed_quartet_inventory_surface_coverage,),
    "implementation_ticket_map_v1": (require_ticket_map_acceptance_coverage,),
    "routing_calibration_report_v1": (require_routing_calibration_expected_selection_rows,),
}

if expected_schema not in contract_term_groups:
    fail(f"no minimum coverage validator registered for schema {expected_schema!r}")
require_term_groups(expected_schema, contract_term_groups[expected_schema])
for heading, clauses in SCHEMA_CLAUSES.get(expected_schema, ()):
    require_clauses(heading, clauses)
for validator in SCHEMA_VALIDATORS.get(expected_schema, ()):
    validator()
