import Foundation

struct AntigravityACPProviderAdapter: ProviderAdapter {
    let family: ProviderFamily = .antigravityACP
    let adapterVersion = "antigravity-acp-v1"

    private let executable: String
    private let searchDirectories: [String]

    init(environment: [String: String] = ProcessInfo.processInfo.environment) {
        executable = environment["CHAINWORKS_ANTIGRAVITY_ACP_BINARY"] ?? "agy"
        searchDirectories = ProcessSupport.daemonProviderPathDirectories(
            basePath: environment["PATH"],
            homeDirectory: environment["HOME"]
        )
    }

    func verify(provider: ConfiguredProvider, secretStore: KeychainSecretStore) async -> ProviderHealthSnapshot {
        guard provider.transport == .cli, provider.authMode == .none else {
            return ProviderHealthSnapshot(
                providerID: provider.id,
                status: .degraded,
                checkedAt: Date(),
                summary: "Antigravity requires attention",
                blockingIssues: ["Use the CLI with the daemon user's signed-in Antigravity account."]
            )
        }

        let candidate = resolvedExecutable()
        let isExecutable = candidate.map { FileManager.default.isExecutableFile(atPath: $0.path) } == true
        let issues = isExecutable ? [] : ["Unable to execute '\(candidate?.path ?? executable)' using the daemon provider PATH."]
        return ProviderHealthSnapshot(
            providerID: provider.id,
            status: isExecutable ? .healthy : .degraded,
            checkedAt: Date(),
            summary: isExecutable
                ? "Antigravity CLI is available at \(candidate?.path ?? executable)"
                : "Antigravity requires attention",
            blockingIssues: issues
        )
    }

    func availableModels(provider: ConfiguredProvider, secretStore: KeychainSecretStore) async -> [String] {
        ProviderAdapterSupport.availableModels(for: provider)
    }

    private func resolvedExecutable() -> URL? {
        guard !executable.isEmpty else { return nil }
        let candidates = executable.contains("/")
            ? [URL(fileURLWithPath: executable)]
            : searchDirectories.map {
                URL(fileURLWithPath: $0, isDirectory: true).appendingPathComponent(executable)
            }

        // The daemon picks the first regular file, even if it is not executable.
        return candidates.first { candidate in
            let resolved = candidate.resolvingSymlinksInPath()
            return (try? resolved.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true
        }
    }
}
