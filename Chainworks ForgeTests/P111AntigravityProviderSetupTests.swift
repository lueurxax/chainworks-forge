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
    func healthUsesInheritedPathBeforeHomeFallbacks() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let inherited = try makeBinary(at: "inherited/agy", in: directory)
        _ = try makeBinary(at: ".local/bin/agy", in: directory)
        let environment = ["HOME": directory.path, "PATH": inherited.deletingLastPathComponent().path]

        let healthy = await health(environment: environment)
        #expect(healthy.status == .healthy)
        #expect(healthy.summary.contains(inherited.path))
        #expect(healthy.blockingIssues.isEmpty)

        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: inherited.path)
        let blocked = await health(environment: environment)
        #expect(blocked.status == .degraded)
        #expect(blocked.blockingIssues.first?.contains(inherited.path) == true)
    }

    @Test
    func healthHonorsExplicitExecutableWithoutFallingBack() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let defaultBinary = try makeBinary(at: "inherited/agy", in: directory)
        let configuredBinary = try makeBinary(at: "custom bin/antigravity", in: directory)
        var environment = [
            "HOME": directory.path,
            "PATH": defaultBinary.deletingLastPathComponent().path,
            "CHAINWORKS_ANTIGRAVITY_ACP_BINARY": configuredBinary.path,
        ]

        let healthy = await health(environment: environment)
        #expect(healthy.status == .healthy)
        #expect(healthy.summary.contains(configuredBinary.path))

        environment["CHAINWORKS_ANTIGRAVITY_ACP_BINARY"] = configuredBinary.deletingLastPathComponent().path
        #expect(await health(environment: environment).status == .degraded)

        environment["CHAINWORKS_ANTIGRAVITY_ACP_BINARY"] = ""
        #expect(await health(environment: environment).status == .degraded)
    }

    @Test
    func healthFindsDaemonHomeFallbackWithoutNpmGlobalPrecedence() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        _ = try makeBinary(at: ".npm-global/bin/agy", in: directory)
        let cargo = try makeBinary(at: ".cargo/bin/agy", in: directory)
        let snapshot = await health(environment: ["HOME": directory.path, "PATH": ""])

        #expect(snapshot.status == .healthy)
        #expect(snapshot.summary.contains(cargo.path))
    }

    @Test
    func healthRejectsAntigravityAPIKeyConfiguration() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let binary = try makeBinary(at: ".local/bin/agy", in: directory)
        let environment = ["HOME": directory.path, "PATH": binary.deletingLastPathComponent().path]
        let snapshot = await health(environment: environment, authMode: .apiKey)

        #expect(snapshot.status == .degraded)
        #expect(snapshot.blockingIssues.first?.contains("signed-in Antigravity account") == true)
    }

    private func health(
        environment: [String: String],
        authMode: ProviderAuthMode = .none
    ) async -> ProviderHealthSnapshot {
        await AntigravityACPProviderAdapter(environment: environment).verify(
            provider: ConfiguredProvider(
                family: .antigravityACP,
                displayName: "Antigravity CLI",
                transport: .cli,
                authMode: authMode
            ),
            secretStore: KeychainSecretStore(useInMemoryStore: true)
        )
    }

    private func makeBinary(at relativePath: String, in directory: URL) throws -> URL {
        let binary = directory.appendingPathComponent(relativePath)
        try FileManager.default.createDirectory(
            at: binary.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        try Data().write(to: binary)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binary.path)
        return binary
    }

    private func temporaryDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory
    }
}
