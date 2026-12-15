import Foundation
import Testing

@Suite("Proposal060", .serialized)
struct Proposal060Tests {
    @Test("Proposal 060 scratch artifacts include every gate contract")
    func proposal060ScratchArtifactsIncludeEveryGateContract() throws {
        try withScratchArtifacts(prefix: "proposal060-gate") { _, artifactRoot in
            let filenames = try FileManager.default.contentsOfDirectory(atPath: artifactRoot.path)
            #expect(Set(filenames) == Set(Self.expectedArtifactSchemas.keys))
            for (filename, expectedSchema) in Self.expectedArtifactSchemas {
                let metadata = try artifactMetadata(at: artifactRoot.appendingPathComponent(filename))
                #expect(metadata.schema == expectedSchema)
                #expect(metadata.proposalRevisionID == "P060-r16-2026-04-22")
                #expect(metadata.sourceCommit == "scratch-fixture")
            }
        }
    }

    @Test("Proposal 060 scratch artifacts detect missing required contracts")
    func proposal060ScratchArtifactsDetectMissingRequiredContracts() throws {
        try withScratchArtifacts(prefix: "proposal060-empty-gate") { scratchRoot, artifactRoot in
            try FileManager.default.removeItem(at: artifactRoot.appendingPathComponent("proposal-review-baseline.v1.json"))
            let filenames = try FileManager.default.contentsOfDirectory(atPath: artifactRoot.path)
            #expect(Set(Self.expectedArtifactSchemas.keys).subtracting(filenames) == Set(["proposal-review-baseline.v1.json"]))
            let result = try runProposal060Gate("proposal-060", rootOverride: scratchRoot)
            #expect(result.exitCode != 0)
            #expect(result.output.contains("proposal-060-baseline"))
            #expect(result.output.contains("missing control artifact"))
        }
    }

    @Test("Proposal 060 scratch artifacts detect stale control artifact schema")
    func proposal060ScratchArtifactsDetectStaleControlArtifactSchema() throws {
        try withScratchArtifacts(prefix: "proposal060-stale-schema-gate") { scratchRoot, artifactRoot in
            let baselineURL = artifactRoot.appendingPathComponent("proposal-review-baseline.v1.json")
            try Self.proposalReviewBaseline.replacingOccurrences(of: "\"schema\":\"proposal_review_baseline_v1\"", with: "\"schema\":\"proposal_review_baseline_v0\"").write(to: baselineURL, atomically: true, encoding: .utf8)
            let metadata = try artifactMetadata(at: baselineURL)
            #expect(metadata.schema == "proposal_review_baseline_v0")
            #expect(metadata.schema != Self.expectedArtifactSchemas["proposal-review-baseline.v1.json"])
            let result = try runProposal060Gate("proposal-060-baseline", rootOverride: scratchRoot)
            #expect(result.exitCode != 0)
            #expect(result.output.contains("schema mismatch"))
            #expect(result.output.contains("proposal_review_baseline_v1"))
            #expect(result.output.contains("proposal_review_baseline_v0"))
        }
    }

    @Test("Proposal 060 scratch artifacts detect stale proposal revision")
    func proposal060ScratchArtifactsDetectStaleProposalRevision() throws {
        try withScratchArtifacts(prefix: "proposal060-stale-revision-gate") { scratchRoot, artifactRoot in
            let baselineURL = artifactRoot.appendingPathComponent("proposal-review-baseline.v1.json")
            try Self.proposalReviewBaseline.replacingOccurrences(of: "\"proposal_revision_id\":\"P060-r16-2026-04-22\"", with: "\"proposal_revision_id\":\"P060-r15-2026-04-21\"").write(to: baselineURL, atomically: true, encoding: .utf8)
            let metadata = try artifactMetadata(at: baselineURL)
            #expect(metadata.proposalRevisionID == "P060-r15-2026-04-21")
            #expect(metadata.proposalRevisionID != "P060-r16-2026-04-22")
            let result = try runProposal060Gate("proposal-060-baseline", rootOverride: scratchRoot)
            #expect(result.exitCode != 0)
            #expect(result.output.contains("proposal_revision_id mismatch"))
            #expect(result.output.contains("P060-r16-2026-04-22"))
            #expect(result.output.contains("P060-r15-2026-04-21"))
        }
    }

    @Test("Proposal 060 scratch ticket map covers acceptance criteria and parity controls")
    func proposal060ScratchTicketMapCoversAcceptanceCriteriaAndParityControls() throws {
        let payload = try jsonDict(try #require(Self.implementationTicketMap.data(using: .utf8)))
        let acceptanceCriteria = try #require(payload["acceptance_criteria"] as? [[String: Any]])
        let summaries = Set(acceptanceCriteria.compactMap { $0["summary"] as? String })
        for criterion in 1...13 { #expect(summaries.contains(where: { $0.contains("AC\(criterion)") })) }
        #expect(summaries.contains(where: { $0.contains("routing_contract_fixtures_v1 parity deliverable") }))
        #expect(summaries.contains(where: { $0.contains("frozen_snapshot_helper_inventory_v1 parity deliverable") }))

        for row in acceptanceCriteria {
            for key in ["owner", "phase", "test_gate", "reviewer_lens", "joint_review", "cross_phase_slip"] {
                #expect(row[key] as? String != nil)
            }
            #expect(row["files"] as? [String] != nil)
            #expect(row["modules"] as? [String] != nil)
            #expect(row["high_parity_risk"] as? Bool != nil)
        }
        let highParity = Set(acceptanceCriteria.filter { ($0["high_parity_risk"] as? Bool) == true }.compactMap { $0["summary"] as? String })
        #expect(highParity.contains(where: { $0.contains("routing_contract_fixtures_v1") }))
        #expect(highParity.contains(where: { $0.contains("frozen_snapshot_helper_inventory_v1") }))
    }

    @Test("Proposal 060 scratch artifacts satisfy executable wrapper gate")
    func proposal060ScratchArtifactsSatisfyExecutableWrapperGate() throws {
        try withScratchArtifacts(prefix: "proposal060-wrapper-gate") { scratchRoot, _ in
            let result = try runProposal060Gate("proposal-060", rootOverride: scratchRoot)
            #expect(result.exitCode == 0, "proposal-060 gate failed: \(result.output)")
            #expect(result.output.contains("Proposal 060 wrapper gate passed"))
        }
    }

    private func withScratchArtifacts(prefix: String, _ body: (URL, URL) throws -> Void) throws {
        try withTemporaryDirectory(prefix: prefix) { scratchRoot in
            let artifactRoot = scratchRoot.appendingPathComponent("docs/proposals/060-control-artifacts", isDirectory: true)
            try FileManager.default.createDirectory(at: artifactRoot, withIntermediateDirectories: true)
            let artifacts: [String: String] = [
                "proposal-review-baseline.v1.json": Self.proposalReviewBaseline,
                "storage-compatibility-matrix.v1.json": Self.storageCompatibilityMatrix,
                "routing-contract-fixtures.v1.json": Self.routingContractFixtures,
                "frozen-snapshot-helper-inventory.v1.json": Self.frozenSnapshotInventory,
                "fixed-quartet-inventory.v1.json": Self.fixedQuartetInventory,
                "implementation-ticket-map.v1.json": Self.implementationTicketMap,
                "routing-calibration-report.v1.json": Self.routingCalibrationReport,
            ]
            for (filename, content) in artifacts {
                try content.write(to: artifactRoot.appendingPathComponent(filename), atomically: true, encoding: .utf8)
            }
            try body(scratchRoot, artifactRoot)
        }
    }

    private func runProposal060Gate(_ gate: String, rootOverride: URL) throws -> (exitCode: Int32, output: String) {
        let repoRoot = testRepositoryRootURL()
        let process = Process()
        let outputPipe = Pipe()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = [repoRoot.appendingPathComponent("scripts/test-gate.sh").path, gate]
        process.currentDirectoryURL = repoRoot
        process.standardOutput = outputPipe
        process.standardError = outputPipe
        var env = ProcessInfo.processInfo.environment
        env["CHAINWORKS_TEST_GATE_ROOT_DIR"] = rootOverride.path
        process.environment = env
        try process.run()
        process.waitUntilExit()
        return (process.terminationStatus, String(data: outputPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? "")
    }

    private func artifactMetadata(at url: URL) throws -> (schema: String?, proposalRevisionID: String?, sourceCommit: String?) {
        let payload = try jsonDict(try Data(contentsOf: url))
        return (payload["schema"] as? String, payload["proposal_revision_id"] as? String, payload["source_commit"] as? String)
    }

    private static let expectedArtifactSchemas = [
        "proposal-review-baseline.v1.json": "proposal_review_baseline_v1",
        "storage-compatibility-matrix.v1.json": "storage_compatibility_matrix_v1",
        "routing-contract-fixtures.v1.json": "routing_contract_fixtures_v1",
        "frozen-snapshot-helper-inventory.v1.json": "frozen_snapshot_helper_inventory_v1",
        "fixed-quartet-inventory.v1.json": "hardcoded_fixed_quartet_inventory_v1",
        "implementation-ticket-map.v1.json": "implementation_ticket_map_v1",
        "routing-calibration-report.v1.json": "routing_calibration_report_v1",
    ]

    private static func envelope(schema: String, body: String) -> String {
        #"{"schema":"\#(schema)","proposal_revision_id":"P060-r16-2026-04-22","source_commit":"scratch-fixture",\#(body)}"#
    }

    private static let proposalReviewBaseline: String = {
        let rows = [
            ("ui", #"["ui_only","macos","swiftui"]"#), ("rust", #"["rust_backend","control_plane"]"#),
            ("security", #"["security_api","graphql","security"]"#), ("retry", #"["reliability_retry","resume","retry"]"#),
            ("rollout", #"["rollout","cutover","release"]"#), ("mixed", #"["mixed_stack","swift","rust"]"#),
        ].map { #"{"id":"\#($0.0)","tags":\#($0.1),"reviewer_outputs":["proposal_review_v1"],"quality_baseline":"fixed_quartet reviewer_count"}"# }.joined(separator: ",")
        return envelope(schema: "proposal_review_baseline_v1", body: #""fixed_quartet":{"reviewer_count":4},"token_measurement_mode":"proxy","corpus_membership":[\#(rows)],"dependency_confirmations":{"p017":"informative_only","p047":"extension fallback confirmed"}"#)
    }()

    private static let storageCompatibilityMatrix: String = {
        let rows = [
            ("SystemExecution", "hash-only", "newer wins", "routing first"),
            ("RoutingReceipt", "missing means none", "receipt wins", "receipt first"),
            ("AgentSelectionPlanV1", "absent", "selected plan", "plan first"),
            ("DynamicMaterializationRecord", "absent", "materialization", "idempotency"),
            ("ReviewCorpusBundleV2", "bundle v1 fallback", "selected artifacts", "selected outputs"),
        ].map { #"{"entity":"\#($0.0)","old_run_readback":"\#($0.1)","rollback_readback":"preserved","graphql":"exposed","mcp":"exposed","report_precedence":"\#($0.2)","recovery_precedence":"\#($0.3)","migration_behavior":"additive"}"# }.joined(separator: ",")
        return envelope(schema: "storage_compatibility_matrix_v1", body: #""matrix":[\#(rows)]"#)
    }()

    private static let routingContractFixtures = envelope(
        schema: "routing_contract_fixtures_v1",
        body: #""canonicalization":{"evidence_ids":["e1"],"scores":[9],"selected_order":["proposal_reviewer_macos"],"plan_hash":"hash","warnings":["under_specified"],"validation_failures":["override_conflict"],"under_specified":true,"mandatory_overflow":true},"dynamic_phase_contract":{"system.routing":"yaml","system_task":"proposal_review_router","dynamic_parallel":"yaml","candidate_bindings":["compiler-owned"],"selected_outputs_from":{"run_id":"run","attempt":1,"plan_hash":"hash","binding_id":"binding","agent_execution_id":"agent","proposal_review_v1":true},"swift":"codable","rust":"serde","compiled_plan":"snapshot","invalid_case":"parity_matrix"},"selected_agents":[{"reviewer_count":2,"dynamic_parallel":true,"selected_outputs_from":true},{"reviewer_count":3,"dynamic_parallel":true,"selected_outputs_from":true},{"reviewer_count":4,"dynamic_parallel":true,"selected_outputs_from":true},{"reviewer_count":5,"dynamic_parallel":true,"selected_outputs_from":true}],"validation_guard_cases":["force_include","force_exclude","mandatory_conflict","disabled_rollout_wave","unknown_agent","placeholder_resolved_agent"],"deterministic_parity":{"same_input":true,"swift":"implementation","rust":"implementation","selected_order":["a"],"evidence_ids":["e1"],"plan_hash":"hash"},"routing_metadata_required_fields":["routing_id","family","capabilities","stacks","surfaces","risks","enabled_for_proposal_review","rollout_wave","strong_proposal_keywords","strong_repo_files","strong_repo_symbols","score_weights"],"catalog_launch_scope":{"existing":["proposal_reviewer_product_owner","proposal_reviewer_ux","proposal_reviewer_ui","proposal_reviewer_architect"],"phase_3_core":["proposal_reviewer_macos","proposal_reviewer_apple_architect","proposal_reviewer_rust_architect","proposal_reviewer_reliability","proposal_reviewer_security","proposal_reviewer_api_contract","proposal_reviewer_observability_rollout"],"phase_3_core_enabled":{"phase_3_core":true,"enabled_for_proposal_review":true},"later_wave":["proposal_reviewer_ios","proposal_reviewer_web","proposal_reviewer_design","proposal_reviewer_golang","proposal_reviewer_dba","proposal_reviewer_performance"],"later_wave_disabled":{"later_wave":true,"enabled_for_proposal_review":false},"disabled_by_rollout_wave":"cannot_materialize"}"#
    )

    private static let frozenSnapshotInventory = envelope(
        schema: "frozen_snapshot_helper_inventory_v1",
        body: #""repo_search_evidence":"rg workflow catalog readers","readers":[{"reader":"post_start workflow reader","surface":"workflow","status":"snapshot_backed","workflow_snapshot":true},{"reader":"post_start catalog reader","surface":"catalog","status":"legacy_fallback","catalog_snapshot":true}]"#
    )

    private static let fixedQuartetInventory: String = {
        let rows = ["Swift", "Rust", "fixtures", "reports", "feedback_fidelity", "rereview_scope", "ui_views"]
            .map { #"{"surface":"\#($0)","assumption":"fixed_quartet product_owner ux ui architect","migration":"legacy_behavior"}"# }
            .joined(separator: ",")
        return envelope(schema: "hardcoded_fixed_quartet_inventory_v1", body: #""reviewers":["product_owner","ux","ui","architect"],"rows":[\#(rows)]"#)
    }()

    private static let implementationTicketMap: String = {
        let specs: [(String, String, String, String, [String], String, String, Bool)] = [
            ("AC1 proposal_review_router SystemTask", "runtime", "phase_1", "router", ["engine"], "proposal-060", "apple_arch", false),
            ("AC2 AgentSelectionPlanV1 RoutingReceipt validationFailureJSON", "runtime", "phase_1", "router", ["engine"], "proposal-060", "chainworks_execution_truth", false),
            ("AC3 CompiledDynamicAgentBinding ResolvedAgent rollout_wave", "runtime", "phase_1", "compiler", ["engine"], "proposal-060", "api_contract", true),
            ("AC4 dynamic_parallel idempotent materialization", "runtime", "phase_2", "materializer", ["engine"], "proposal-060", "reliability", true),
            ("AC5 selected_outputs_from stale unselected aggregation", "runtime", "phase_2", "aggregation", ["engine"], "proposal-060", "api_contract", true),
            ("AC6 legacy_fixed fixed_quartet", "runtime", "phase_2", "legacy", ["engine"], "proposal-060", "observability", false),
            ("AC7 phase_3_core golden_output", "catalog", "phase_2_5", "agents", ["catalog"], "proposal-060", "product", false),
            ("AC8 disabled_later_wave materialized guard", "catalog", "phase_3", "agents", ["catalog"], "proposal-060", "api_contract", false),
            ("AC9 operator_ui routing_progress under_specified evidence_redaction", "ui", "phase_3", "views", ["swiftui"], "proposal-060", "macos_ui", false),
            ("AC10 graphql mcp swift_debug evidence_projection", "runtime", "phase_3", "projection", ["api"], "proposal-060", "security", true),
            ("AC11 phase_0b control_artifacts proposal_060", "docs", "phase_0b", "docs", ["control"], "proposal-060", "observability", true),
            ("AC12 implementation_ticket_map reviewer_lens cross_phase_slip", "docs", "phase_0b", "docs", ["control"], "proposal-060", "observability", true),
            ("AC13 shadow_cutover quality budget rollback", "release", "phase_3", "rollout", ["ops"], "proposal-060", "observability", false),
            ("routing_contract_fixtures_v1 parity deliverable", "runtime", "phase_0b", "fixtures", ["swift", "rust"], "proposal-060-router-fixtures", "api_contract", true),
            ("frozen_snapshot_helper_inventory_v1 parity deliverable", "runtime", "phase_0b", "inventory", ["swift", "rust"], "proposal-060-snapshot-inventory", "chainworks_execution_truth", true),
        ]
        let rows = specs.map { s in
            let mods = s.4.map { "\"\($0)\"" }.joined(separator: ",")
            return #"{"summary":"\#(s.0)","owner":"\#(s.1)","phase":"\#(s.2)","files":["\#(s.3)"],"modules":[\#(mods)],"test_gate":"\#(s.5)","reviewer_lens":"\#(s.6)","high_parity_risk":\#(s.7),"joint_review":"swift_rust","cross_phase_slip":"none"}"#
        }.joined(separator: ",")
        return envelope(schema: "implementation_ticket_map_v1", body: #""review_routing_ingress_path":"RunStartOptionsV2 review_routing Swift launch clone StartRunCmd GraphQL startRun MCP runs.start command_journal redaction persisted snapshot RoutingReceipt operator_actions AgentSelectionPlanV1 input_snapshot_hashes","acceptance_criteria":[\#(rows)]"#)
    }()

    private static let routingCalibrationReport = envelope(
        schema: "routing_calibration_report_v1",
        body: #""cases":[{"scenario":"UI macos","expected_selection":["proposal_reviewer_ui","proposal_reviewer_macos"]},{"scenario":"rust retry resume","expected_selection":["proposal_reviewer_rust_architect","proposal_reviewer_reliability"]},{"scenario":"security api","expected_selection":["proposal_reviewer_security","proposal_reviewer_api_contract"]},{"scenario":"reliability","expected_selection":["proposal_reviewer_reliability"]},{"scenario":"rollout","expected_selection":["proposal_reviewer_observability_rollout"]},{"scenario":"under_specified","expected_selection":["proposal_reviewer_product_owner","proposal_reviewer_architect"],"warning":"caution"},{"scenario":"override force_include force_exclude","expected_selection":["proposal_reviewer_security"]},{"scenario":"mandatory_overflow","expected_outcome":"fail_closed routing_conflict no_agentselectionplanv1"}]"#
    )
}
