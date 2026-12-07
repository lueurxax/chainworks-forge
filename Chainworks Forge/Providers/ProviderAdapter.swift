import Foundation

protocol ProviderAdapter: Sendable {
    var family: ProviderFamily { get }
    var adapterVersion: String { get }

    func verify(
        provider: ConfiguredProvider,
        secretStore: KeychainSecretStore
    ) async -> ProviderHealthSnapshot

    func availableModels(
        provider: ConfiguredProvider,
        secretStore: KeychainSecretStore
    ) async -> [String]
}

enum ProviderAdapterFactory {
    static func makeAdapters() -> [ProviderFamily: any ProviderAdapter] {
        [
            .codexACP: CodexACPProviderAdapter(),
            .claudeACP: ClaudeACPProviderAdapter(),
            .antigravityACP: AntigravityACPProviderAdapter(),
            .auggie: AuggieProviderAdapter(),
            .junie: JunieProviderAdapter()
        ]
    }
}

enum ProviderAdapterSupport {
    static func verifyCLIProvider(
        executable: String,
        provider: ConfiguredProvider,
        summaryPrefix: String,
        secretStore: KeychainSecretStore
    ) async -> ProviderHealthSnapshot {
        let hasExecutable = ProcessSupport.which(executable) != nil
        let hasCredential = hasRequiredCredential(provider: provider, secretStore: secretStore)
        let issues = [
            hasExecutable ? nil : "Executable '\(executable)' is not available on PATH",
            hasCredential ? nil : credentialIssue(for: provider)
        ].compactMap { $0 }

        return ProviderHealthSnapshot(
            providerID: provider.id,
            status: issues.isEmpty ? .healthy : .degraded,
            checkedAt: Date(),
            summary: issues.isEmpty ? "\(summaryPrefix) CLI is available" : "\(summaryPrefix) requires attention",
            blockingIssues: issues
        )
    }

    static func verifyEndpointProvider(
        provider: ConfiguredProvider,
        summaryPrefix: String,
        secretStore: KeychainSecretStore
    ) async -> ProviderHealthSnapshot {
        var issues: [String] = []
        if provider.endpoint?.isEmpty != false {
            issues.append("Endpoint is missing")
        }
        if !hasRequiredCredential(provider: provider, secretStore: secretStore) {
            issues.append(credentialIssue(for: provider))
        }
        return ProviderHealthSnapshot(
            providerID: provider.id,
            status: issues.isEmpty ? .healthy : .degraded,
            checkedAt: Date(),
            summary: issues.isEmpty ? "\(summaryPrefix) endpoint is configured" : "\(summaryPrefix) requires attention",
            blockingIssues: issues
        )
    }

    static func availableModels(for provider: ConfiguredProvider) -> [String] {
        let familyModels: [String]
        switch provider.family {
        case .codexACP:
            familyModels = ["gpt-5.6"]
        case .claudeACP:
            familyModels = ["sonnet", "opus"]
        case .antigravityACP:
            familyModels = [ProviderDefaults.defaultModel(for: .antigravityACP)]
        case .auggie:
            familyModels = ["auggie-default"]
        case .junie:
            familyModels = ["junie-default"]
        }

        guard let defaultModel = provider.defaultModel?.trimmingCharacters(in: .whitespacesAndNewlines),
              !defaultModel.isEmpty else {
            return familyModels
        }

        if familyModels.contains(where: { $0.caseInsensitiveCompare(defaultModel) == .orderedSame }) {
            return familyModels
        }

        return [defaultModel] + familyModels
    }

    private static func hasRequiredCredential(
        provider: ConfiguredProvider,
        secretStore: KeychainSecretStore
    ) -> Bool {
        switch provider.authMode {
        case .none:
            return true
        case .apiKey, .sessionToken:
            return (try? secretStore.secret(for: secretKey(for: provider)))?.isEmpty == false
        }
    }

    static func secretKey(for provider: ConfiguredProvider) -> String {
        "provider.\(provider.id.uuidString)"
    }

    private static func credentialIssue(for provider: ConfiguredProvider) -> String {
        switch provider.authMode {
        case .none:
            return ""
        case .apiKey:
            return "API key is missing"
        case .sessionToken:
            return "Session token is missing"
        }
    }
}

enum ProcessSupport {
    // Same order as the control plane's default_provider_path_dirs.
    nonisolated static func daemonProviderPathDirectories(
        basePath: String?,
        homeDirectory: String?
    ) -> [String] {
        let inherited = (basePath ?? "").split(separator: ":").map(String.init)
        let home = homeDirectory.flatMap { $0.isEmpty ? nil : $0 } ?? NSHomeDirectory()
        let defaults = [
            "\(home)/.local/bin",
            "\(home)/.cargo/bin",
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
            "/usr/local/sbin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin",
        ]
        var seen = Set<String>()
        return (inherited + defaults).filter { seen.insert($0).inserted }
    }

    nonisolated static func which(_ executable: String) -> String? {
        resolveExecutable(executable)
    }

    nonisolated static func resolveExecutable(
        _ executable: String,
        basePath: String? = ProcessInfo.processInfo.environment["PATH"],
        additionalSearchDirectories: [String] = []
    ) -> String? {
        if executable.hasPrefix("/") {
            return FileManager.default.isExecutableFile(atPath: executable) ? executable : nil
        }

        let pathDirectories = (basePath ?? "")
            .split(separator: ":")
            .map(String.init)
        let preferredDirectories = [
            "\(NSHomeDirectory())/.local/bin",
            "\(NSHomeDirectory())/.npm-global/bin",
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/bin",
            "/bin",
            "/usr/sbin",
            "/sbin"
        ]

        var searchDirectories: [String] = []
        for directory in additionalSearchDirectories + preferredDirectories + pathDirectories
        where !directory.isEmpty && !searchDirectories.contains(directory) {
            searchDirectories.append(directory)
        }

        for directory in searchDirectories {
            let candidate = URL(fileURLWithPath: directory, isDirectory: true)
                .appendingPathComponent(executable)
                .path
            if FileManager.default.isExecutableFile(atPath: candidate) {
                return candidate
            }
        }

        return nil
    }
}
