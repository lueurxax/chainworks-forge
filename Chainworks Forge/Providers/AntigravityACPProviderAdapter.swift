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
