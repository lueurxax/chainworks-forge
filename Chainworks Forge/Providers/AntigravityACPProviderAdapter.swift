import Foundation

struct AntigravityInstallationReadback: Decodable, Equatable, Sendable {
    let path: String?
    let available: Bool

    var availabilityLabel: String { available ? "Available" : "Unavailable" }

    static func fetch(transport: (any P031GraphQLReadTransport)? = nil) async throws -> Self {
        let transport = transport ?? P031URLSessionGraphQLReadTransport(endpoint: .operatorDefault())
        return try await read(using: transport)
    }

    private static func read(using transport: some P031GraphQLReadTransport) async throws -> Self {
        let client = P031GraphQLReadClient(transport: transport)
        let result = try await client.execute(
            Payload.self,
            operationName: "AntigravityInstallation",
            document: """
                query AntigravityInstallation {
                    daemonStatus { antigravityInstallation { path available } }
                }
                """
        )
        return result.daemonStatus.antigravityInstallation
    }

    private struct Payload: Decodable {
        struct DaemonStatus: Decodable {
            let antigravityInstallation: AntigravityInstallationReadback
        }

        let daemonStatus: DaemonStatus
    }
}

struct AntigravityACPProviderAdapter: ProviderAdapter {
    let family: ProviderFamily = .antigravityACP
    let adapterVersion = "antigravity-acp-v1"

    private let transport: (any P031GraphQLReadTransport)?

    init(transport: (any P031GraphQLReadTransport)? = nil) {
        self.transport = transport
    }

    func verify(provider: ConfiguredProvider, secretStore: KeychainSecretStore) async -> ProviderHealthSnapshot {
        let status: ProviderStatus
        let summary: String
        let issues: [String]
        if provider.transport != .cli || provider.authMode != .none {
            status = .degraded
            summary = "Antigravity requires attention"
            issues = ["Use the CLI with the daemon user's signed-in Antigravity account."]
        } else if let installation = try? await AntigravityInstallationReadback.fetch(transport: transport) {
            if installation.available, let path = installation.path {
                status = .healthy
                summary = "Antigravity CLI is available at \(path)"
                issues = []
            } else {
                status = .degraded
                summary = "Antigravity requires attention"
                let executable = installation.path ?? "agy"
                issues = ["The daemon cannot execute '\(executable)'."]
            }
        } else {
            status = .unavailable
            summary = "Antigravity installation unknown"
            issues = ["The daemon did not report its Antigravity installation."]
        }

        return ProviderHealthSnapshot(
            providerID: provider.id,
            status: status,
            checkedAt: Date(),
            summary: summary,
            blockingIssues: issues
        )
    }

    func availableModels(provider: ConfiguredProvider, secretStore: KeychainSecretStore) async -> [String] {
        ProviderAdapterSupport.availableModels(for: provider)
    }
}
