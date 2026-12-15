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
    static func defaultModel(for family: ProviderFamily) -> String {
        switch family {
        case .codexACP: "gpt-5"
        case .claudeACP: "sonnet"
        case .antigravityACP: "gemini-4-hydrogen"
        case .auggie: "auggie-default"
        case .junie: "junie-default"
        }
    }

    static func canonicalModel(_ model: String?, for family: ProviderFamily, transport: ProviderTransport? = nil) -> String? {
        guard let trimmed = model?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else { return nil }
        if family == .claudeACP {
            let lower = trimmed.lowercased()
            if ["claude-opus", "anthropic/claude-opus", "anthropic.claude-opus"].contains(where: lower.hasPrefix) { return "opus" }
            if ["claude-sonnet", "anthropic/claude-sonnet", "anthropic.claude-sonnet"].contains(where: lower.hasPrefix) { return "sonnet" }
        }
        return trimmed
    }

    static func generatedDisplayName(for family: ProviderFamily, transport: ProviderTransport) -> String {
        "\(family.displayName) \(transport.displayName)"
    }

    static func model(_ model: String, isCompatibleWith family: ProviderFamily) -> Bool {
        let lower = model.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        guard !lower.isEmpty else { return true }
        let expectedPrefixes: [String] = switch family {
        case .codexACP: ["gpt", "codex", "o1", "o3", "o4"]
        case .claudeACP: ["claude", "anthropic", "sonnet", "opus", "default"]
        case .antigravityACP: ["gemini-", "claude-"]
        case .auggie: ["auggie"]
        case .junie: ["junie"]
        }
        return expectedPrefixes.contains(where: lower.hasPrefix)
    }
}

enum ProviderFamily: String, Codable, CaseIterable, Sendable {
    case codexACP, claudeACP, antigravityACP, auggie, junie

    var runtimeProviderIdentifier: String {
        switch self {
        case .codexACP: "codex_acp"
        case .claudeACP: "claude_acp"
        case .antigravityACP: "antigravity_acp"
        case .auggie: "auggie"
        case .junie: "junie"
        }
    }

    var displayName: String {
        switch self {
        case .codexACP: "Codex ACP"
        case .claudeACP: "Claude ACP"
        case .antigravityACP: "Antigravity"
        case .auggie: "Auggie"
        case .junie: "Junie"
        }
    }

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

    static func `default`(for family: ProviderFamily) -> ProviderCapabilities {
        switch family {
        case .codexACP:
            .init(supportsStreaming: true, supportsTools: true, supportsStructuredOutput: false, supportsEffortControl: false, supportsSessionResume: true, supportsFileEditing: true, supportsSandboxHints: false, supportsMCPReconciliation: false)
        case .claudeACP:
            .init(supportsStreaming: true, supportsTools: true, supportsStructuredOutput: true, supportsEffortControl: true, supportsSessionResume: true, supportsFileEditing: true, supportsSandboxHints: true, supportsMCPReconciliation: true)
        case .antigravityACP:
            .init(supportsStreaming: true, supportsTools: true, supportsStructuredOutput: false, supportsEffortControl: true, supportsSessionResume: false, supportsFileEditing: true, supportsSandboxHints: false, supportsMCPReconciliation: false)
        case .auggie, .junie:
            .init(supportsStreaming: true, supportsTools: true, supportsStructuredOutput: false, supportsEffortControl: false, supportsSessionResume: false, supportsFileEditing: true, supportsSandboxHints: false, supportsMCPReconciliation: false)
        }
    }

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
