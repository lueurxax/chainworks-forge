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

        let preferredID = try #require(store.settings.preferredProviderIDsByFamily[family.rawValue])
        let provider = try #require(store.settings.configuredProviders.first { $0.id == preferredID })
        #expect(provider.transport == .cli)
        #expect(provider.authMode == .none)
        #expect(provider.defaultModel == "gemini-4-hydrogen")
        #expect(provider.capabilities.supportsStreaming)
        #expect(provider.capabilities.supportsTools)
        #expect(provider.capabilities.supportsEffortControl)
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

        let installation = try await health(daemonInstallation(path: daemonPath, available: true))
        #expect(installation.available)
        #expect(installation.path == daemonPath)
        #expect(installation.availabilityLabel == "Available")
    }

    @Test
    func healthReportsTheDaemonExecutableAsUnavailable() async throws {
        let path = "/test/daemon/agy"
        let installation = try await health(daemonInstallation(path: path, available: false))
        #expect(!installation.available)
        #expect(installation.path == path)
        #expect(installation.availabilityLabel == "Unavailable")
    }

    @Test
    func healthDoesNotInferInstallationWhenDaemonReadbackFails() async {
        do {
            _ = try await health(#"{"errors":[{"message":"daemonStatus field unavailable"}]}"#)
            Issue.record("Unavailable daemon readback must not fabricate installation health")
        } catch { }
    }

    @Test
    func healthRejectsMissingDaemonInstallationFields() async {
        do {
            _ = try await health(#"{"data":{"daemonStatus":{"antigravityInstallation":{"path":"/test/agy"}}}}"#)
            Issue.record("Missing availability must not be interpreted as a healthy installation")
        } catch { }
    }

    private func daemonInstallation(path: String, available: Bool) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: [
            "data": ["daemonStatus": ["antigravityInstallation": ["path": path, "available": available]]],
        ])
        return String(decoding: data, as: UTF8.self)
    }

    private func health(_ response: String) async throws -> AntigravityInstallationReadback {
        try await AntigravityInstallationReadback.fetch(transport: InstallationFixture(response: response))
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
