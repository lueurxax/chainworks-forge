import Foundation

struct ConfiguredProvider: Identifiable, Codable, Equatable, Sendable {
    let id: UUID
    var family: ProviderFamily
    var displayName: String
    var transport: ProviderTransport
    var endpoint: String?
    var authMode: ProviderAuthMode
    var defaultModel: String?
    var capabilities: ProviderCapabilities
    var adapterVersion: String
    var isEnabled: Bool

    init(
        id: UUID = UUID(), family: ProviderFamily, displayName: String, transport: ProviderTransport,
        endpoint: String? = nil, authMode: ProviderAuthMode, defaultModel: String? = nil,
        capabilities: ProviderCapabilities? = nil, adapterVersion: String = "v1", isEnabled: Bool = true
    ) {
        self.id = id; self.family = family; self.displayName = displayName; self.transport = transport
        self.endpoint = endpoint; self.authMode = authMode; self.defaultModel = defaultModel
        self.capabilities = capabilities ?? .default(for: family)
        self.adapterVersion = adapterVersion; self.isEnabled = isEnabled
    }
}

enum ProviderDefaults {
    static func defaultModel(for family: ProviderFamily) -> String { family.spec.defaultModel }

    static func canonicalModel(_ model: String?, for family: ProviderFamily, transport: ProviderTransport? = nil) -> String? {
        guard let trimmed = model?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
        if family == .claudeACP {
            let lower = trimmed.lowercased()
            for alias in ["opus", "sonnet"] where ["claude-\(alias)", "anthropic/claude-\(alias)", "anthropic.claude-\(alias)"].contains(where: lower.hasPrefix) {
                return alias
            }
        }
        return trimmed
    }

    static func generatedDisplayName(for family: ProviderFamily, transport: ProviderTransport) -> String {
        "\(family.displayName) \(transport.displayName)"
    }

    static func model(_ model: String, isCompatibleWith family: ProviderFamily) -> Bool {
        let lower = model.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        return lower.isEmpty || family.spec.compatibleModelPrefixes.contains(where: lower.hasPrefix)
    }
}

enum ProviderFamily: String, Codable, CaseIterable, Sendable {
    case codexACP, claudeACP, antigravityACP, auggie, junie

    fileprivate var spec: (runtimeID: String, displayName: String, defaultModel: String, compatibleModelPrefixes: [String], capabilities: ProviderCapabilities) {
        switch self {
        case .codexACP: ("codex_acp", "Codex ACP", "gpt-5", ["gpt", "codex", "o1", "o3", "o4"], .standard(sessionResume: true))
        case .claudeACP: ("claude_acp", "Claude ACP", "sonnet", ["claude", "anthropic", "sonnet", "opus", "default"], .standard(structuredOutput: true, effortControl: true, sessionResume: true, sandboxHints: true, mcpReconciliation: true))
        case .antigravityACP: ("antigravity_acp", "Antigravity", "gemini-4-hydrogen", ["gemini-", "claude-"], .standard(effortControl: true))
        case .auggie: ("auggie", "Auggie", "auggie-default", ["auggie"], .standard())
        case .junie: ("junie", "Junie", "junie-default", ["junie"], .standard())
        }
    }

    var runtimeProviderIdentifier: String { spec.runtimeID }
    var displayName: String { spec.displayName }

    static func from(runtimeIdentifier: String) -> ProviderFamily? {
        switch runtimeIdentifier {
        case "codexACP", "codex_acp", "codex-acp", "codex": .codexACP
        case "claudeACP", "claude_acp", "claude-acp", "claude", "claude_code", "claude-code": .claudeACP
        case "antigravityACP", "antigravity", "antigravity_acp", "antigravity_cli_acp": .antigravityACP
        case "auggie": .auggie
        case "junie": .junie
        default: nil
        }
    }
}

enum ProviderTransport: String, Codable, CaseIterable, Sendable {
    case cli, localBridge, httpAPI

    var displayName: String {
        switch self {
        case .cli: "CLI"
        case .localBridge: "Local Bridge"
        case .httpAPI: "HTTP API"
        }
    }
}

enum ProviderAuthMode: String, Codable, CaseIterable, Sendable {
    case none, apiKey, sessionToken

    var displayName: String {
        switch self {
        case .none: "None"
        case .apiKey: "API Key"
        case .sessionToken: "Session Token"
        }
    }
}

struct ProviderCapabilities: Codable, Equatable, Sendable {
    var supportsStreaming, supportsTools, supportsStructuredOutput, supportsEffortControl: Bool
    var supportsSessionResume, supportsFileEditing, supportsSandboxHints, supportsMCPReconciliation: Bool

    fileprivate static func standard(
        structuredOutput: Bool = false, effortControl: Bool = false, sessionResume: Bool = false,
        sandboxHints: Bool = false, mcpReconciliation: Bool = false
    ) -> ProviderCapabilities {
        .init(
            supportsStreaming: true, supportsTools: true, supportsStructuredOutput: structuredOutput,
            supportsEffortControl: effortControl, supportsSessionResume: sessionResume, supportsFileEditing: true,
            supportsSandboxHints: sandboxHints, supportsMCPReconciliation: mcpReconciliation
        )
    }

    static func `default`(for family: ProviderFamily) -> ProviderCapabilities { family.spec.capabilities }

    func satisfies(_ token: String) -> Bool {
        switch token {
        case "streaming": supportsStreaming
        case "tools", "permission_callbacks": supportsTools
        case "structured_output": supportsStructuredOutput
        case "effort_control": supportsEffortControl
        case "session_resume": supportsSessionResume
        case "file_editing": supportsFileEditing
        case "sandbox_hints": supportsSandboxHints
        case "mcp_reconciliation": supportsMCPReconciliation
        default: false
        }
    }
}
