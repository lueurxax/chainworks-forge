import Foundation

nonisolated func isValidByteCountString(_ s: String) -> Bool {
    !s.isEmpty && s.allSatisfy { $0.isASCII && $0.isNumber } && (s == "0" || s.first != "0")
}

@propertyWrapper
nonisolated struct P089CanonicalLowercased: Decodable, Sendable {
    var wrappedValue: String
    init(wrappedValue: String) { self.wrappedValue = wrappedValue }
    init(from decoder: Decoder) throws { wrappedValue = try decoder.singleValueContainer().decode(String.self).lowercased() }
}

@propertyWrapper
nonisolated struct P089OptionalCanonicalLowercased: Decodable, Sendable {
    var wrappedValue: String?
    init(wrappedValue: String? = nil) { self.wrappedValue = wrappedValue }
    init(from decoder: Decoder) throws {
        let c = try decoder.singleValueContainer()
        wrappedValue = c.decodeNil() ? nil : try c.decode(String.self).lowercased()
    }
}

@propertyWrapper
nonisolated struct P089ValidatedByteCountString: Decodable, Sendable {
    var wrappedValue: String
    init(wrappedValue: String) { self.wrappedValue = wrappedValue }
    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        guard isValidByteCountString(raw) else {
            throw DecodingError.dataCorrupted(.init(
                codingPath: decoder.codingPath,
                debugDescription: "ByteCountString must match ^(0|[1-9][0-9]*)$, got \(raw.debugDescription)"
            ))
        }
        wrappedValue = raw
    }
}

extension KeyedDecodingContainer {
    nonisolated func decode(_ type: P089OptionalCanonicalLowercased.Type, forKey key: Key) throws -> P089OptionalCanonicalLowercased {
        try decodeIfPresent(type, forKey: key) ?? .init()
    }
}

struct TempArtifactInventoryResponse: Decodable, Sendable {
    let schemaVersion: String
    @P089CanonicalLowercased private(set) var status: String
    @P089CanonicalLowercased private(set) var enabledState: String
    @P089CanonicalLowercased private(set) var mode: String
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
        @P089ValidatedByteCountString private(set) var estimatedBytes: String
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
    }

    struct Row: Decodable, Identifiable, Sendable {
        let pathDisplay, pathHash, pathHashShort, correlationKey: String
        @P089CanonicalLowercased private(set) var rootKind: String
        let artifactKind, manifestState: String?
        @P089CanonicalLowercased private(set) var lifecycleClassification: String
        @P089OptionalCanonicalLowercased private(set) var dryRunRecommendation: String?
        @P089ValidatedByteCountString private(set) var estimatedSizeBytes: String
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
    }

    struct ErrorEntry: Decodable, Sendable {
        @P089CanonicalLowercased private(set) var code: String
        let message: String
        @P089OptionalCanonicalLowercased private(set) var rootKind: String?
        let phase: String?

        init(code: String, message: String, rootKind: String?, phase: String? = nil) {
            self._code = .init(wrappedValue: code); self.message = message
            self._rootKind = .init(wrappedValue: rootKind); self.phase = phase
        }

        enum CodingKeys: String, CodingKey {
            case code, message, phase
            case rootKind = "root_kind"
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
        @P089CanonicalLowercased private(set) var status: String
        let checkedAt: String?
        let noDelete, noPrune, noChmod, noPersist, noRetry: Bool?
        let evidence: String?

        enum CodingKeys: String, CodingKey {
            case status, evidence
            case checkedAt = "checked_at", noDelete = "no_delete", noPrune = "no_prune"
            case noChmod = "no_chmod", noPersist = "no_persist", noRetry = "no_retry"
        }
    }
}

struct TempArtifactRowIdentity: Equatable, Sendable {
    let value: String

    static func from(row: TempArtifactInventoryResponse.Row) -> TempArtifactRowIdentity {
        .init(value: TempArtifactInventoryResponse.Row.stableIdentity(pathHash: row.pathHash, correlationKey: row.correlationKey))
    }
}
