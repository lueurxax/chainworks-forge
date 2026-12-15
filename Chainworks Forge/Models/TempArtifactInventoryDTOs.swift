import Foundation

func isValidByteCountString(_ s: String) -> Bool {
    !s.isEmpty && s.allSatisfy { $0.isASCII && $0.isNumber } && (s == "0" || s.first != "0")
}

extension KeyedDecodingContainer {
    func decodeByteCountString(forKey key: Key) throws -> String {
        let raw = try decode(String.self, forKey: key)
        guard isValidByteCountString(raw) else {
            throw DecodingError.dataCorruptedError(
                forKey: key, in: self,
                debugDescription: "ByteCountString must match ^(0|[1-9][0-9]*)$, got \(raw.debugDescription)"
            )
        }
        return raw
    }

    func decodeCanonicalEnumString(forKey key: Key) throws -> String {
        try decode(String.self, forKey: key).lowercased()
    }

    func decodeCanonicalEnumStringIfPresent(forKey key: Key) throws -> String? {
        try decodeIfPresent(String.self, forKey: key)?.lowercased()
    }
}

struct TempArtifactInventoryResponse: Decodable, Sendable {
    let schemaVersion, status, enabledState, mode: String
    let disabledReasonCode: String?
    let generatedAt: String
    let limitsApplied: LimitsApplied
    let summary: Summary
    let rows: [Row]
    let errors: [ErrorEntry]
    let dryRun: DryRun?
    let mutationGuard: MutationGuard

    enum CodingKeys: String, CodingKey {
        case status, mode, summary, rows, errors
        case schemaVersion = "schema_version", enabledState = "enabled_state"
        case disabledReasonCode = "disabled_reason_code", generatedAt = "generated_at"
        case limitsApplied = "limits_applied", dryRun = "dry_run", mutationGuard = "mutation_guard"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        schemaVersion = try c.decode(String.self, forKey: .schemaVersion)
        status = try c.decodeCanonicalEnumString(forKey: .status)
        enabledState = try c.decodeCanonicalEnumString(forKey: .enabledState)
        mode = try c.decodeCanonicalEnumString(forKey: .mode)
        disabledReasonCode = try c.decodeIfPresent(String.self, forKey: .disabledReasonCode)
        generatedAt = try c.decode(String.self, forKey: .generatedAt)
        limitsApplied = try c.decode(LimitsApplied.self, forKey: .limitsApplied)
        summary = try c.decode(Summary.self, forKey: .summary)
        rows = try c.decode([Row].self, forKey: .rows)
        errors = try c.decode([ErrorEntry].self, forKey: .errors)
        dryRun = try c.decodeIfPresent(DryRun.self, forKey: .dryRun)
        mutationGuard = try c.decode(MutationGuard.self, forKey: .mutationGuard)
    }

    struct LimitsApplied: Decodable, Sendable {
        let limit, timeoutMs: Int
        let scanDeadlineAt: String?
        let queueWaitMs: Int

        enum CodingKeys: String, CodingKey {
            case limit
            case timeoutMs = "timeout_ms", scanDeadlineAt = "scan_deadline_at", queueWaitMs = "queue_wait_ms"
        }
    }

    struct Summary: Decodable, Sendable {
        let artifactTreeCount: Int
        let estimatedBytes: String
        let activeOrRecentCount, terminalCandidateCount, orphanCandidateCount, legacyUnmanagedCount, scanErrorCount, dryRunCandidateCount: Int
        let truncated: Bool
        let queueWaitMs: Int

        enum CodingKeys: String, CodingKey {
            case truncated
            case artifactTreeCount = "artifact_tree_count", estimatedBytes = "estimated_bytes"
            case activeOrRecentCount = "active_or_recent_count", terminalCandidateCount = "terminal_candidate_count"
            case orphanCandidateCount = "orphan_candidate_count", legacyUnmanagedCount = "legacy_unmanaged_count"
            case scanErrorCount = "scan_error_count", dryRunCandidateCount = "dry_run_candidate_count"
            case queueWaitMs = "queue_wait_ms"
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            artifactTreeCount = try c.decode(Int.self, forKey: .artifactTreeCount)
            estimatedBytes = try c.decodeByteCountString(forKey: .estimatedBytes)
            activeOrRecentCount = try c.decode(Int.self, forKey: .activeOrRecentCount)
            terminalCandidateCount = try c.decode(Int.self, forKey: .terminalCandidateCount)
            orphanCandidateCount = try c.decode(Int.self, forKey: .orphanCandidateCount)
            legacyUnmanagedCount = try c.decode(Int.self, forKey: .legacyUnmanagedCount)
            scanErrorCount = try c.decode(Int.self, forKey: .scanErrorCount)
            dryRunCandidateCount = try c.decode(Int.self, forKey: .dryRunCandidateCount)
            truncated = try c.decode(Bool.self, forKey: .truncated)
            queueWaitMs = try c.decode(Int.self, forKey: .queueWaitMs)
        }
    }

    struct Row: Decodable, Identifiable, Sendable {
        let pathDisplay, pathHash, pathHashShort, correlationKey, rootKind: String
        let artifactKind, manifestState: String?
        let lifecycleClassification: String
        let dryRunRecommendation: String?
        let estimatedSizeBytes: String
        let lastTouchedAt, activeProcessEvidence, owner, ownerInference: String?
        let statusToken, generatedAt: String
        let partialErrors: [String]

        var id: String { Self.stableIdentity(pathHash: pathHash, correlationKey: correlationKey) }

        static func stableIdentity(pathHash: String, correlationKey: String) -> String {
            pathHash.count == 64 && pathHash.allSatisfy(\.isHexDigit) ? pathHash : correlationKey
        }

        enum CodingKeys: String, CodingKey {
            case owner
            case pathDisplay = "path_display", pathHash = "path_hash", pathHashShort = "path_hash_short"
            case correlationKey = "correlation_key", rootKind = "root_kind", artifactKind = "artifact_kind"
            case manifestState = "manifest_state", lifecycleClassification = "lifecycle_classification"
            case dryRunRecommendation = "dry_run_recommendation", estimatedSizeBytes = "estimated_size_bytes"
            case lastTouchedAt = "last_touched_at", activeProcessEvidence = "active_process_evidence"
            case ownerInference = "owner_inference", statusToken = "status_token"
            case generatedAt = "generated_at", partialErrors = "partial_errors"
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            pathDisplay = try c.decode(String.self, forKey: .pathDisplay)
            pathHash = try c.decode(String.self, forKey: .pathHash)
            pathHashShort = try c.decode(String.self, forKey: .pathHashShort)
            correlationKey = try c.decode(String.self, forKey: .correlationKey)
            rootKind = try c.decodeCanonicalEnumString(forKey: .rootKind)
            artifactKind = try c.decodeIfPresent(String.self, forKey: .artifactKind)
            manifestState = try c.decodeIfPresent(String.self, forKey: .manifestState)
            lifecycleClassification = try c.decodeCanonicalEnumString(forKey: .lifecycleClassification)
            dryRunRecommendation = try c.decodeCanonicalEnumStringIfPresent(forKey: .dryRunRecommendation)
            estimatedSizeBytes = try c.decodeByteCountString(forKey: .estimatedSizeBytes)
            lastTouchedAt = try c.decodeIfPresent(String.self, forKey: .lastTouchedAt)
            activeProcessEvidence = try c.decodeIfPresent(String.self, forKey: .activeProcessEvidence)
            owner = try c.decodeIfPresent(String.self, forKey: .owner)
            ownerInference = try c.decodeIfPresent(String.self, forKey: .ownerInference)
            statusToken = try c.decode(String.self, forKey: .statusToken)
            generatedAt = try c.decode(String.self, forKey: .generatedAt)
            partialErrors = try c.decode([String].self, forKey: .partialErrors)
        }
    }

    struct ErrorEntry: Decodable, Sendable {
        let code, message: String
        let rootKind, phase: String?

        init(code: String, message: String, rootKind: String?, phase: String? = nil) {
            self.code = code; self.message = message; self.rootKind = rootKind; self.phase = phase
        }

        enum CodingKeys: String, CodingKey {
            case code, message, phase
            case rootKind = "root_kind"
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            code = try c.decodeCanonicalEnumString(forKey: .code)
            message = try c.decode(String.self, forKey: .message)
            rootKind = try c.decodeCanonicalEnumStringIfPresent(forKey: .rootKind)
            phase = try c.decodeIfPresent(String.self, forKey: .phase)
        }
    }

    struct DryRun: Decodable, Sendable {
        let generatedAt: String?
        let mutationGuard: MutationGuard
        let recommendationCounts: [String: Int]?

        enum CodingKeys: String, CodingKey {
            case generatedAt = "generated_at", mutationGuard = "mutation_guard", recommendationCounts = "recommendation_counts"
        }
    }

    struct MutationGuard: Decodable, Sendable {
        let status: String
        let checkedAt: String?
        let noDelete, noPrune, noChmod, noPersist, noRetry: Bool?
        let evidence: String?

        enum CodingKeys: String, CodingKey {
            case status, evidence
            case checkedAt = "checked_at", noDelete = "no_delete", noPrune = "no_prune"
            case noChmod = "no_chmod", noPersist = "no_persist", noRetry = "no_retry"
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            status = try c.decodeCanonicalEnumString(forKey: .status)
            checkedAt = try c.decodeIfPresent(String.self, forKey: .checkedAt)
            noDelete = try c.decodeIfPresent(Bool.self, forKey: .noDelete)
            noPrune = try c.decodeIfPresent(Bool.self, forKey: .noPrune)
            noChmod = try c.decodeIfPresent(Bool.self, forKey: .noChmod)
            noPersist = try c.decodeIfPresent(Bool.self, forKey: .noPersist)
            noRetry = try c.decodeIfPresent(Bool.self, forKey: .noRetry)
            evidence = try c.decodeIfPresent(String.self, forKey: .evidence)
        }
    }
}

struct TempArtifactRowIdentity: Equatable, Sendable {
    let value: String

    static func from(row: TempArtifactInventoryResponse.Row) -> TempArtifactRowIdentity {
        .init(value: TempArtifactInventoryResponse.Row.stableIdentity(pathHash: row.pathHash, correlationKey: row.correlationKey))
    }
}
