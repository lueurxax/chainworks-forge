import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite(.tags(.fast))
struct P111AntigravityProviderSetupTests {
    @Test
    func freshSettingsRegisterAntigravityAsSignedInCLI() async throws {
        try withTemporaryDirectory(prefix: "p111-agy") { dir in
            let url = dir.appendingPathComponent("provider-settings.json")
            let store = ProviderSettingsStore(fileURL: url)
            let family = try #require(ProviderFamily.from(runtimeIdentifier: "antigravity_acp"))
            #expect(ProviderFamily.from(runtimeIdentifier: "antigravity") == family && ProviderFamily.from(runtimeIdentifier: "antigravity_cli_acp") == family)
            #expect(family.runtimeProviderIdentifier == "antigravity_acp" && MVPBoundaryPolicy.isWithinMVPBoundary("antigravity_acp"))
            let preferredID = try #require(store.settings.preferredProviderIDsByFamily[family.rawValue])
            let provider = try #require(store.settings.configuredProviders.first { $0.id == preferredID })
            #expect(provider.transport == .cli && provider.authMode == .none && provider.defaultModel == "gemini-4-hydrogen")
            #expect(provider.capabilities.supportsStreaming && provider.capabilities.supportsTools && provider.capabilities.supportsEffortControl)
            #expect(ProviderSettingsStore(fileURL: url).settings == store.settings)
        }
    }

    @Test
    func healthReportsTheDaemonInstallationEvenWhenTheAppCannotResolveItsPath() async throws {
        try await withTemporaryDirectory(prefix: "p111-agy") { dir in
            let appBinary = dir.appendingPathComponent("app-agy")
            try Data().write(to: appBinary)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: appBinary.path)
            let daemonPath = dir.appendingPathComponent("daemon-agy").path
            #expect(FileManager.default.isExecutableFile(atPath: appBinary.path) && !FileManager.default.fileExists(atPath: daemonPath))
            let inst = try await health(daemonInstallation(path: daemonPath, available: true))
            #expect(inst.available && inst.path == daemonPath && inst.availabilityLabel == "Available")
        }
    }

    @Test
    func healthReportsTheDaemonExecutableAsUnavailable() async throws {
        let inst = try await health(daemonInstallation(path: "/test/daemon/agy", available: false))
        #expect(!inst.available && inst.path == "/test/daemon/agy" && inst.availabilityLabel == "Unavailable")
    }

    @Test
    func healthDoesNotInferInstallationWhenDaemonReadbackFails() async {
        await expectHealthFailure(#"{"errors":[{"message":"daemonStatus field unavailable"}]}"#, "Unavailable daemon readback must not fabricate installation health")
    }

    @Test
    func healthRejectsMissingDaemonInstallationFields() async {
        await expectHealthFailure(#"{"data":{"daemonStatus":{"antigravityInstallation":{"path":"/test/agy"}}}}"#, "Missing availability must not be interpreted as a healthy installation")
    }

    private func expectHealthFailure(_ response: String, _ message: Comment) async {
        do { _ = try await health(response); Issue.record(message) } catch {}
    }

    private func daemonInstallation(path: String, available: Bool) throws -> String {
        String(decoding: try JSONSerialization.data(withJSONObject: ["data": ["daemonStatus": ["antigravityInstallation": ["path": path, "available": available]]]]), as: UTF8.self)
    }

    private func health(_ response: String) async throws -> AntigravityInstallationReadback {
        try await AntigravityInstallationReadback.fetch(transport: InstallationFixture(response: response))
    }
}

private struct InstallationFixture: P031GraphQLReadTransport {
    let response: String
    func send(_ request: P031GraphQLReadRequest) async throws -> Data {
        #expect(!response.isEmpty && request.operationKind == .query && request.document.contains("daemonStatus") && request.document.contains("antigravityInstallation"))
        return Data(response.utf8)
    }
}
