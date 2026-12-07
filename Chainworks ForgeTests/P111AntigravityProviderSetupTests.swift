import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite(.tags(.fast))
struct P111AntigravityProviderSetupTests {
    @Test
    func freshSettingsRegisterAntigravityAsSignedInCLI() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let store = ProviderSettingsStore(fileURL: url)
        let family = try #require(ProviderFamily.from(runtimeIdentifier: "antigravity_acp"))
        #expect(ProviderFamily.from(runtimeIdentifier: "antigravity") == family)
        #expect(ProviderFamily.from(runtimeIdentifier: "antigravity_cli_acp") == family)
        #expect(family.runtimeProviderIdentifier == "antigravity_acp")
        #expect(MVPBoundaryPolicy.isWithinMVPBoundary("antigravity_acp"))

        let registry = ProviderRegistry(
            settingsStore: store,
            secretStore: KeychainSecretStore(useInMemoryStore: true)
        )
        let provider = try #require(registry.preferredProvider(for: family))
        #expect(provider.transport == .cli)
        #expect(provider.authMode == .none)
        #expect(provider.defaultModel == "gemini-4-hydrogen")
        #expect(provider.capabilities.supportsStreaming)
        #expect(provider.capabilities.supportsTools)
        #expect(provider.capabilities.supportsEffortControl)
        #expect(await registry.availableModels(for: provider) == ["gemini-4-hydrogen"])
        #expect(ProviderSettingsStore(fileURL: url).settings == store.settings)
    }

    @Test
    func healthReportsTheDaemonInstallationEvenWhenTheAppCannotResolveItsPath() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let appBinary = directory.appendingPathComponent("app-agy")
        try Data().write(to: appBinary)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: appBinary.path)
        let daemonPath = directory.appendingPathComponent("daemon-agy").path
        #expect(FileManager.default.isExecutableFile(atPath: appBinary.path))
        #expect(!FileManager.default.fileExists(atPath: daemonPath))

        let snapshot = await health(try daemonInstallation(path: daemonPath, available: true))
        #expect(snapshot.status == .healthy)
        #expect(snapshot.summary.contains(daemonPath))
    }

    @Test
    func healthReportsTheDaemonExecutableAsUnavailable() async throws {
        let path = "/test/daemon/agy"
        let snapshot = await health(try daemonInstallation(path: path, available: false))
        #expect(snapshot.status == .degraded)
        #expect(snapshot.blockingIssues.first?.contains(path) == true)
    }

    @Test
    func healthDoesNotInferInstallationWhenDaemonReadbackFails() async {
        let snapshot = await health(#"{"errors":[{"message":"daemonStatus field unavailable"}]}"#)
        #expect(snapshot.status == .unavailable)
        #expect(!snapshot.blockingIssues.isEmpty)
    }

    @Test
    func healthRejectsAntigravityAPIKeyConfiguration() async {
        let snapshot = await health("", authMode: .apiKey)
        #expect(snapshot.status == .degraded)
        #expect(snapshot.blockingIssues.first?.contains("signed-in Antigravity account") == true)
    }

    private func daemonInstallation(path: String, available: Bool) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: [
            "data": ["daemonStatus": ["antigravityInstallation": ["path": path, "available": available]]],
        ])
        return String(decoding: data, as: UTF8.self)
    }

    private func health(
        _ response: String,
        authMode: ProviderAuthMode = .none
    ) async -> ProviderHealthSnapshot {
        await AntigravityACPProviderAdapter(transport: InstallationFixture(response: response)).verify(
            provider: ConfiguredProvider(
                family: .antigravityACP,
                displayName: "Antigravity CLI",
                transport: .cli,
                authMode: authMode
            ),
            secretStore: KeychainSecretStore(useInMemoryStore: true)
        )
    }

    private func temporaryDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory
    }
}

private struct InstallationFixture: P031GraphQLReadTransport {
    let response: String

    func send(_ request: P031GraphQLReadRequest) async throws -> Data {
        #expect(!response.isEmpty)
        #expect(request.operationKind == .query)
        #expect(request.document.contains("daemonStatus"))
        #expect(request.document.contains("antigravityInstallation"))
        return Data(response.utf8)
    }
}
