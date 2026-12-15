import CryptoKit
import Foundation

nonisolated struct CodexModelVariantPolicy: Equatable, Sendable {
    struct Variant: Equatable, Sendable {
        let modelID, displayName: String
        let allowedEfforts: Set<String>
    }
    let variantsByModelID: [String: Variant]
    let knownEfforts: Set<String>
}

nonisolated enum CodexModelVariantPolicyAvailability: Equatable, Sendable {
    case available(CodexModelVariantPolicy)
    case unavailable(CodexModelVariantPolicyUnavailableReason)
}

nonisolated enum CodexModelVariantPolicyUnavailableReason: String, Equatable, Sendable {
    case missingResource = "missing_resource"
    case unreadableResource = "unreadable_resource"
    case policyBytesMismatch = "policy_bytes_mismatch"
    case policySchemaInvalid = "policy_schema_invalid"
}

nonisolated enum CodexModelVariantPolicyLoader {
    static let resourceName = "codex-model-variant-matrix.v1"
    static let resourceExtension = "json"
    static let expectedByteCount = 2_436
    static let expectedSHA256 = "e708303e1acf80e5efced00d4fdae0f07648fe50848c827a807cc8ffc4e10b56"

    nonisolated static func loadBundled(bundle: Bundle = .main) -> CodexModelVariantPolicyAvailability {
        loadResource(resourceURL: bundle.url(forResource: resourceName, withExtension: resourceExtension)) {
            try Data(contentsOf: $0, options: [.mappedIfSafe])
        }
    }

    nonisolated static func loadResource(resourceURL: URL?, readData: (URL) throws -> Data) -> CodexModelVariantPolicyAvailability {
        guard let resourceURL else { return .unavailable(.missingResource) }
        guard let data = try? readData(resourceURL) else { return .unavailable(.unreadableResource) }
        return load(data: data)
    }

    nonisolated static func load(data: Data?) -> CodexModelVariantPolicyAvailability {
        guard let data else { return .unavailable(.missingResource) }
        guard data.count == expectedByteCount, data.last == 0x0A, sha256(data) == expectedSHA256 else {
            return .unavailable(.policyBytesMismatch)
        }
        guard let decoded = try? JSONDecoder().decode(PolicyDocument.self, from: data),
              decoded.schemaVersion == 1, decoded.policyID == "codex_model_variant_matrix_v1",
              decoded.provider == "codex_acp", decoded.canonicalProvider == "codex"
        else { return .unavailable(.policySchemaInvalid) }

        var variants: [String: CodexModelVariantPolicy.Variant] = [:]
        var knownEfforts = Set<String>()
        for row in decoded.variants {
            guard !row.modelID.isEmpty, row.modelID == row.modelID.trimmingCharacters(in: .whitespacesAndNewlines),
                  !row.displayName.isEmpty, row.displayName == row.displayName.trimmingCharacters(in: .whitespacesAndNewlines),
                  variants[row.modelID] == nil, !row.allowedEfforts.isEmpty,
                  Set(row.allowedEfforts).count == row.allowedEfforts.count
            else { return .unavailable(.policySchemaInvalid) }
            let efforts = Set(row.allowedEfforts)
            knownEfforts.formUnion(efforts)
            variants[row.modelID] = .init(modelID: row.modelID, displayName: row.displayName, allowedEfforts: efforts)
        }
        guard !variants.isEmpty else { return .unavailable(.policySchemaInvalid) }
        return .available(.init(variantsByModelID: variants, knownEfforts: knownEfforts))
    }

    private nonisolated static func sha256(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    private struct PolicyDocument: Decodable {
        let schemaVersion: Int
        let policyID, provider, canonicalProvider: String
        let variants: [VariantDocument]
        enum CodingKeys: String, CodingKey {
            case provider, variants
            case schemaVersion = "schema_version", policyID = "policy_id", canonicalProvider = "canonical_provider"
        }
    }

    private struct VariantDocument: Decodable {
        let modelID, displayName: String
        let allowedEfforts: [String]
        enum CodingKeys: String, CodingKey {
            case modelID = "model_id", displayName = "display_name", allowedEfforts = "allowed_efforts"
        }
    }
}

nonisolated enum CodexPlannedAssignmentPresentation: Equatable, Sendable {
    case planned(variantToken: String, visualSuffix: String, fullAccessibilityValue: String)
    case unavailable
    case nonCodex(existingValue: String)

    nonisolated var variantToken: String? {
        if case let .planned(token, _, _) = self { return token }
        return nil
    }

    nonisolated var visualSuffix: String {
        switch self {
        case let .planned(_, visualSuffix, _): visualSuffix
        case .unavailable: "Planned assignment unavailable"
        case let .nonCodex(existingValue): existingValue
        }
    }

    nonisolated var fullAccessibilityValue: String {
        switch self {
        case let .planned(_, _, fullAccessibilityValue): fullAccessibilityValue
        case .unavailable: "Planned assignment unavailable"
        case let .nonCodex(existingValue): existingValue
        }
    }

    nonisolated var isCodexPlannedLine: Bool {
        if case .nonCodex = self { return false }
        return true
    }
}

nonisolated enum CodexPlannedAssignmentFormatter {
    nonisolated static func presentation(
        provider: String, model: String?, effort: String?,
        policy: CodexModelVariantPolicyAvailability = CodexModelVariantPolicyLoader.loadBundled()
    ) -> CodexPlannedAssignmentPresentation {
        guard provider == "codex" else {
            let existingValue = [provider, model, effort]
                .compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }
                .filter { !$0.isEmpty }
                .joined(separator: " · ")
            return .nonCodex(existingValue: existingValue)
        }
        guard case let .available(policy) = policy, let model, isSafeToken(model), effort.map(isSafeToken) ?? true else {
            return .unavailable
        }

        let token: String
        let prefix: String
        let allowedEfforts: Set<String>
        if let variant = policy.variantsByModelID[model] {
            token = variant.displayName
            prefix = "Codex · \(variant.displayName)"
            allowedEfforts = variant.allowedEfforts
        } else if model == "gpt-5.6" {
            token = "Codex"
            prefix = "Codex"
            allowedEfforts = policy.knownEfforts
        } else {
            return .unavailable
        }

        guard let effort else {
            return .planned(variantToken: token, visualSuffix: "\(model) · Planned effort not recorded", fullAccessibilityValue: "\(prefix) · \(model) · Planned effort not recorded")
        }
        guard allowedEfforts.contains(effort) else { return .unavailable }
        return .planned(variantToken: token, visualSuffix: "\(model) · \(effort) · planned", fullAccessibilityValue: "\(prefix) · \(model) · \(effort) · planned")
    }

    private nonisolated static func isSafeToken(_ value: String) -> Bool {
        guard !value.isEmpty, value.utf8.count <= 256,
              value == value.trimmingCharacters(in: .whitespacesAndNewlines),
              !value.contains("·"),
              !["\\n", "\\r", "\\t", "\\u", "\\x"].contains(where: value.contains)
        else { return false }
        return value.unicodeScalars.allSatisfy {
            ![.control, .format, .lineSeparator, .paragraphSeparator].contains($0.properties.generalCategory)
        }
    }
}

nonisolated struct P031PlannedAssignmentCandidate: Equatable, Sendable {
    let agentID, provider: String
    let model, effort: String?
}

nonisolated enum P031PlannedAssignmentMatcher {
    nonisolated static func presentation(
        agentID: String, provider: String, model: String?,
        candidates: [P031PlannedAssignmentCandidate],
        policy: CodexModelVariantPolicyAvailability = CodexModelVariantPolicyLoader.loadBundled()
    ) -> CodexPlannedAssignmentPresentation {
        guard provider == "codex" else {
            return CodexPlannedAssignmentFormatter.presentation(provider: provider, model: model, effort: nil, policy: policy)
        }
        let matches = candidates.filter { $0.agentID == agentID && $0.provider == provider && $0.model == model }
        guard matches.count == 1, let match = matches.first else { return .unavailable }
        return CodexPlannedAssignmentFormatter.presentation(provider: match.provider, model: match.model, effort: match.effort, policy: policy)
    }
}

nonisolated enum P036PlannedAssignmentAccessibility {
    static func overviewLabel(
        agentTitle: String, status: String, presentation: CodexPlannedAssignmentPresentation,
        stage: String?, task: String?, session: String?, eventCount: Int
    ) -> String {
        joinedNonempty([agentTitle, status, presentation.fullAccessibilityValue, stage, task, session.map { "session \($0)" }, "\(eventCount) events"])
    }

    static func stageOccurrenceLabel(
        agentTitle: String, task: String, status: String,
        presentation: CodexPlannedAssignmentPresentation, executionCount: String?
    ) -> String {
        let details = presentation.isCodexPlannedLine
            ? [presentation.fullAccessibilityValue, executionCount]
            : [executionCount, presentation.fullAccessibilityValue]
        return joinedNonempty([agentTitle, task, status] + details)
    }

    private static func joinedNonempty(_ values: [String?]) -> String {
        values.compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }.joined(separator: ", ")
    }
}
