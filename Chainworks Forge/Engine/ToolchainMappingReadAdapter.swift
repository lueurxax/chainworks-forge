import Foundation

enum ToolchainMappingState: String, Codable, Sendable {
    case active
    case disabledByPolicy = "disabled_by_policy"
    case policyAbsent = "policy_absent"
    case unsupportedFamily = "unsupported_family"
    case setupFailed = "setup_failed"
    case queueTimeout = "queue_timeout"
    case legacyRowUnavailable = "legacy_row_unavailable"
}

enum ToolchainMappingInactiveReason: String, Codable, Sendable {
    case policyDisabled = "policy_disabled"
    case policyAbsent = "policy_absent"
    case unsupportedFamily = "unsupported_family"
    case legacyRow = "legacy_row"
}

enum ToolchainMappingPolicySource: String, Codable, Sendable {
    case runplanSnapshot = "runplan_snapshot"
    case synthesizedLegacy = "synthesized_legacy"
}

struct ToolchainMappingDiagnostics: Codable, Sendable {
    let version: Int
    let mappingState: ToolchainMappingState
    let mappingEnabled: Bool
    let inactiveReason: ToolchainMappingInactiveReason?
    let policySource: ToolchainMappingPolicySource
    let policyVersion: Int?
    let providerFamily: String

    enum CodingKeys: String, CodingKey {
        case version
        case mappingState = "mapping_state", mappingEnabled = "mapping_enabled"
        case inactiveReason = "inactive_reason", policySource = "policy_source"
        case policyVersion = "policy_version", providerFamily = "provider_family"
    }
}

enum ToolchainMappingReadAdapter {
    private static let policyJSONKeys: Set<String> = ["version", "enabled", "xcode_scope", "go_scope"]
    nonisolated static let p066FormatVersion = 1

    static func validateCatalogSnapshotFormatVersion(version: Int?, hasToolchainCachePolicy: Bool) throws -> Bool {
        switch (version, hasToolchainCachePolicy) {
        case (nil, false): return false
        case (nil, true): throw ToolchainSnapshotCompatibilityError.missingVersionWithPolicy
        case (1, _): return true
        case (let v?, _): throw ToolchainSnapshotCompatibilityError.unsupportedVersion(v)
        }
    }

    static func decodePolicyFromCatalogJSON(_ json: String?) throws -> ToolchainCachePolicy? {
        guard let json, !json.isEmpty else { return nil }
        guard let data = json.data(using: .utf8) else { throw ToolchainMappingDecodeError.invalidUTF8 }
        if let object = try JSONSerialization.jsonObject(with: data) as? [String: Any] {
            let unknown = object.keys.filter { !policyJSONKeys.contains($0) }.sorted()
            if !unknown.isEmpty { throw ToolchainMappingDecodeError.unknownKeys(unknown) }
        }
        return try JSONDecoder().decode(ToolchainCachePolicy.self, from: data)
    }

    static func legacyRowSentinel() -> ToolchainMappingDiagnostics {
        .init(version: 1, mappingState: .legacyRowUnavailable, mappingEnabled: false, inactiveReason: .legacyRow, policySource: .synthesizedLegacy, policyVersion: nil, providerFamily: "unknown")
    }

    static func policyAbsentSentinel(providerFamily: String) -> ToolchainMappingDiagnostics {
        .init(version: 1, mappingState: .policyAbsent, mappingEnabled: false, inactiveReason: .policyAbsent, policySource: .runplanSnapshot, policyVersion: nil, providerFamily: providerFamily)
    }

    static func disabledByPolicySentinel(providerFamily: String, policyVersion: Int) -> ToolchainMappingDiagnostics {
        .init(version: 1, mappingState: .disabledByPolicy, mappingEnabled: false, inactiveReason: .policyDisabled, policySource: .runplanSnapshot, policyVersion: policyVersion, providerFamily: providerFamily)
    }

    static func decodeDiagnosticsOrSynthesize(_ json: String?) -> ToolchainMappingDiagnostics {
        guard let json, !json.isEmpty, let data = json.data(using: .utf8),
              let decoded = try? JSONDecoder().decode(ToolchainMappingDiagnostics.self, from: data)
        else { return legacyRowSentinel() }
        return decoded
    }
}

enum ToolchainSnapshotCompatibilityError: Error, LocalizedError {
    case missingVersionWithPolicy
    case unsupportedVersion(Int)

    var errorDescription: String? {
        switch self {
        case .missingVersionWithPolicy:
            "frozen_snapshot_contract_incompatible: catalog snapshot contains toolchain_cache_policy but omits catalog_snapshot_format_version"
        case .unsupportedVersion(let v):
            "frozen_snapshot_contract_incompatible: catalog snapshot requires format version \(v) but this reader only supports version \(ToolchainMappingReadAdapter.p066FormatVersion)"
        }
    }
}

enum ToolchainMappingDecodeError: Error { case invalidUTF8, unknownKeys([String]) }
