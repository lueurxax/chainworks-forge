import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
@Suite(.tags(.fast))
struct P111ProviderSettingsMigrationTests {
    private let removedID = UUID(uuidString: "ABCDEF00-0000-4000-8000-000000000001")!
    private let previousCodexID = UUID(uuidString: "ABCDEF00-0000-4000-8000-000000000002")!
    private let claudeID = UUID(uuidString: "ABCDEF00-0000-4000-8000-000000000003")!
    private let codexID = UUID(uuidString: "ABCDEF00-0000-4000-8000-000000000004")!
    private let danglingID = UUID(uuidString: "ABCDEF00-0000-4000-8000-000000000005")!
    private let retiredPreferenceID = UUID(uuidString: "ABCDEF00-0000-4000-8000-000000000006")!

    @Test(arguments: ["gemini", "gemini_acp", "gemini-acp", "gemini_cli", "gemini_cli_acp", "geminiACP"])
    func localVersionOneRemovesRetiredRowsAndReferences(family: String) throws {
        try withSettingsFile { _, url in
            let codex = ConfiguredProvider(id: codexID, family: .codexACP, displayName: "Custom Codex", transport: .httpAPI, endpoint: "https://example.test/agent", authMode: .sessionToken, defaultModel: "gpt-5.3", adapterVersion: "custom-v1", isEnabled: false)
            try legacySettings(version: 1, survivingProviders: [codex], removedFamily: family, preferred: [family: removedID, "claudeACP": removedID, "codexACP": codexID]).write(to: url)

            let store = ProviderSettingsStore(fileURL: url)
            #expect(store.diagnosticsMessage == nil && store.settings.configuredProviders == [codex] && store.settings.preferredProviderIDsByFamily == ["codexACP": codexID])
            #expect(!store.settings.notificationOnProviderFailure && !store.settings.runStartRequiresCleanPreflight)

            let migrated = try Data(contentsOf: url)
            let migratedDict = try jsonDict(migrated)
            let remigrated = try ProviderSettingsStore.migrateRawProviderSettings(migrated)
            #expect(migratedDict["migration_version"] as? Int == 2 && remigrated == migrated)
            #expect(ProviderSettingsStore(fileURL: url).settings == store.settings)
            let reread = try Data(contentsOf: url)
            #expect(reread == migrated)

            store.setPreferredProvider(id: codexID, for: .codexACP)
            let updatedDict = try jsonDict(try Data(contentsOf: url))
            #expect(updatedDict["migration_version"] as? Int == 2 && ProviderSettingsStore(fileURL: url).settings == store.settings)
        }
    }

    @Test
    func migrationPersistsEmptySettingsAfterRemovingDanglingPreference() throws {
        try withSettingsFile { _, url in
            try legacySettings(version: 1, preferred: ["claudeACP": danglingID]).write(to: url)
            let store = ProviderSettingsStore(fileURL: url)
            #expect(store.diagnosticsMessage == nil && store.settings.configuredProviders.isEmpty && store.settings.preferredProviderIDsByFamily.isEmpty)
            #expect(!store.settings.notificationOnProviderFailure && !store.settings.runStartRequiresCleanPreflight)
            let persisted = try jsonDict(try Data(contentsOf: url))
            #expect(persisted["migration_version"] as? Int == 2 && ProviderSettingsStore(fileURL: url).settings == store.settings)
        }
    }

    @Test
    func restoringPremigrationCopyReappliesCleanupAfterLegacyOverwrite() throws {
        try withSettingsFile { dir, url in
            let backup = dir.appendingPathComponent("premigration-copy.json")
            let codex = ConfiguredProvider(id: codexID, family: .codexACP, displayName: "Retained Codex", transport: .cli, authMode: .none)
            let input = try legacySettings(version: 1, survivingProviders: [codex], removedFamily: "geminiACP", preferred: ["codexACP": codexID, "geminiACP": removedID])
            try input.write(to: url)
            try FileManager.default.copyItem(at: url, to: backup)

            let first = try startupSettingsReadback(at: url)
            #expect(first.configuredProviders == [codex] && first.preferredProviderIDsByFamily == ["codexACP": codexID])

            let replacement = ConfiguredProvider(id: previousCodexID, family: .codexACP, displayName: "Legacy Seeded Codex", transport: .cli, authMode: .none)
            try legacySettings(version: nil, survivingProviders: [replacement], removedFamily: "geminiACP", preferred: ["codexACP": replacement.id, "geminiACP": removedID]).write(to: url, options: .atomic)
            try Data(contentsOf: backup).write(to: url, options: .atomic)

            let recovered = try startupSettingsReadback(at: url)
            let persisted = try jsonDict(try Data(contentsOf: url))
            let backupBytes = try Data(contentsOf: backup)
            #expect(recovered == first && recovered.configuredProviders == [codex] && recovered.preferredProviderIDsByFamily == ["codexACP": codexID])
            #expect(persisted["migration_version"] as? Int == 2 && backupBytes == input)
        }
    }

    @Test(arguments: [false, true])
    func packagedStartupSurfacesMigrationWriteFailureAndRegistersDaemon(uiAutomation: Bool) throws {
        try withSettingsFile { dir, url in
            let legacy = try legacySettings(version: 1, removedFamily: "geminiACP")
            try legacy.write(to: url)
            try withReadOnlyDirectory(dir) {
                let env = uiAutomation ? ["CHAINWORKS_UI_TEST_SESSION_ID": "protected-settings", "CHAINWORKS_UI_TEST_PROVIDER_SETTINGS_PATH": url.path, "CHAINWORKS_IN_MEMORY_STORE": "1"] : [:]
                var bytesAtReg: Data?
                let error = Chainworks_ForgeApp.preparePackagedStartup(environment: env, providerSettingsFileURL: uiAutomation ? nil : url) { bytesAtReg = try? Data(contentsOf: url) }
                let persisted = try Data(contentsOf: url)
                #expect(error?.contains("Failed to load or migrate provider settings") == true && bytesAtReg == legacy && persisted == legacy)
            }
        }
    }

    @Test
    func packagedStartupPreservesTestHostIsolation() throws {
        try withSettingsFile { _, url in
            let legacy = try legacySettings(version: 1, removedFamily: "geminiACP")
            try legacy.write(to: url)
            for (env, shouldRegister) in [(["XCTestConfigurationFilePath": "/fixture"], false), (["CHAINWORKS_UI_TEST_SESSION_ID": "fixture"], true), (["CHAINWORKS_IN_MEMORY_STORE": "1"], true)] {
                var registered = false
                let error = Chainworks_ForgeApp.preparePackagedStartup(environment: env, providerSettingsFileURL: url) { registered = true }
                let persisted = try Data(contentsOf: url)
                #expect(error == nil && registered == shouldRegister && persisted == legacy)
            }
        }
    }

    @Test
    func versionZeroConvertsLegacyClaudeAndGooseTransport() throws {
        try withSettingsFile { _, url in
            let claude = ConfiguredProvider(id: claudeID, family: .claudeACP, displayName: "Custom Claude", transport: .httpAPI, endpoint: "https://example.test/goose", authMode: .none, defaultModel: "sonnet", adapterVersion: "goose-v0", isEnabled: false)
            let codex = ConfiguredProvider(id: codexID, family: .codexACP, displayName: "Current Codex", transport: .cli, authMode: .none)
            var json = try jsonDict(legacySettings(version: nil, survivingProviders: [claude, codex], removedFamily: "gemini", preferred: ["claude": claudeID, "codex": previousCodexID, "gemini": removedID, "codexACP": codexID]))
            var providers = try #require(json["configuredProviders"] as? [[String: Any]])
            providers[0]["family"] = "claude"; providers[0]["transport"] = "goose_server"; providers[1]["transport"] = "goose_server"
            providers.append(["id": previousCodexID.uuidString, "family": "codex", "transport": "goose_server"])
            json["configuredProviders"] = providers
            json.removeValue(forKey: "runStartRequiresCleanPreflight")
            try JSONSerialization.data(withJSONObject: json).write(to: url)

            let store = ProviderSettingsStore(fileURL: url)
            var expectedClaude = claude
            expectedClaude.transport = .cli; expectedClaude.endpoint = nil; expectedClaude.adapterVersion = "acp-v1"; expectedClaude.isEnabled = true
            #expect(store.diagnosticsMessage == nil && store.settings.configuredProviders == [expectedClaude, codex])
            #expect(store.settings.preferredProviderIDsByFamily == ["claudeACP": claudeID, "codexACP": codexID])
            #expect(!store.settings.notificationOnProviderFailure && store.settings.runStartRequiresCleanPreflight)
        }
    }

    @Test(arguments: [0, 1])
    func importRemovesOnlyRetiredSecretPlaceholdersAndExportsVersionTwo(version: Int) throws {
        try withSettingsFile { dir, url in
            let (configStore, providerStore, credentials, transfer) = try makeTransferHarness(configURL: dir.appendingPathComponent("app-configuration.json"), providerURL: url)
            let codex = ConfiguredProvider(id: codexID, family: .codexACP, displayName: "Kept Codex", transport: .cli, authMode: .sessionToken, defaultModel: "gpt-5")
            let kept = "provider.\(codexID.uuidString)", retiredPref = "provider.\(retiredPreferenceID.uuidString.lowercased())", unrelated = "unrelated.\(removedID.uuidString)"
            var importedConfig = configStore.configuration
            importedConfig.runStorageBasePath = "/test/imported-runs"

            let pkg = ExportableSettingsPackage(transferSchemaVersion: 1, appConfiguration: importedConfig, providerSettings: .empty, exportedAt: Date(timeIntervalSince1970: 12), appVersion: "test-build", secretPlaceholders: ["provider.\(removedID.uuidString.lowercased())", retiredPref, kept, unrelated])
            var root = try encodeISO8601Dict(pkg)
            var nested = try jsonDict(legacySettings(version: version, survivingProviders: [codex], removedFamily: version == 0 ? "gemini" : "geminiACP", preferred: ["geminiACP": removedID, "gemini_cli": retiredPreferenceID, "gemini_acp": codexID, "claudeACP": danglingID, "codexACP": codexID]))
            if version == 0 {
                var providers = try #require(nested["configuredProviders"] as? [[String: Any]])
                providers.append(["id": previousCodexID.uuidString, "family": "codex"])
                nested["configuredProviders"] = providers
                root["secretPlaceholders"] = pkg.secretPlaceholders + ["provider.\(previousCodexID.uuidString)"]
            }
            root["providerSettings"] = nested; root["otherPackageField"] = ["value": 7]
            let input = try JSONSerialization.data(withJSONObject: root)
            let exportURL = dir.appendingPathComponent("old-export.json")
            try input.write(to: exportURL)

            let cleaned = try ProviderSettingsStore.migrateRawTransferPackage(input)
            let cleanedRoot = try jsonDict(cleaned)
            let recleaned = try ProviderSettingsStore.migrateRawTransferPackage(cleaned)
            #expect(cleanedRoot["secretPlaceholders"] as? [String] == [kept, unrelated] && cleanedRoot["otherPackageField"] as? [String: Int] == ["value": 7] && cleanedRoot["appVersion"] as? String == "test-build" && recleaned == cleaned)

            let baseline = providerStore.settings
            let error = #expect(throws: SettingsTransferError.self) { try transfer.importSettings(from: exportURL) }
            guard case .missingPlaceholders(let missing)? = error else { Issue.record("Expected credential validation to report only the retained placeholders"); return }
            #expect(missing == [kept, unrelated] && providerStore.settings == baseline)

            credentials.withLock { $0[kept] = "test-value"; $0[unrelated] = "test-value" }
            try transfer.importSettings(from: exportURL)
            let untouchedInput = try Data(contentsOf: exportURL)
            #expect(untouchedInput == input && configStore.configuration == importedConfig && providerStore.settings.configuredProviders == [codex] && providerStore.settings.preferredProviderIDsByFamily == ["codexACP": codexID] && !providerStore.settings.notificationOnProviderFailure)

            let exported = try transfer.exportSettings(to: dir)
            let encodedPkg = try jsonDict(try Data(contentsOf: exported))
            let encodedSettings = try #require(encodedPkg["providerSettings"] as? [String: Any])
            #expect(encodedSettings["migration_version"] as? Int == 2 && encodedPkg["secretPlaceholders"] as? [String] == [kept])
            let first = providerStore.settings
            try transfer.importSettings(from: exported)
            #expect(providerStore.settings == first)
        }
    }

    @Test(arguments: [
        Data("{".utf8),
        Data(#"{"migration_version":1,"configuredProviders":"wrong","preferredProviderIDsByFamily":{},"notificationOnProviderFailure":true,"runStartRequiresCleanPreflight":true}"#.utf8),
        Data(#"{"migration_version":3,"configuredProviders":[],"preferredProviderIDsByFamily":{},"notificationOnProviderFailure":true,"runStartRequiresCleanPreflight":true}"#.utf8),
    ])
    func invalidLocalSettingsAreRetained(data: Data) throws {
        try withSettingsFile { _, url in
            try data.write(to: url)
            let store = ProviderSettingsStore(fileURL: url)
            let persisted = try Data(contentsOf: url)
            #expect(store.diagnosticsMessage != nil && store.settings.configuredProviders.isEmpty && persisted == data)
        }
    }

    @Test
    func localMigrationWriteFailurePreservesOriginalBytes() throws {
        try withSettingsFile { dir, url in
            let input = try legacySettings(version: 1, removedFamily: "geminiACP")
            try input.write(to: url)
            try withReadOnlyDirectory(dir) {
                let store = ProviderSettingsStore(fileURL: url)
                let persisted = try Data(contentsOf: url)
                #expect(store.diagnosticsMessage != nil && store.settings.configuredProviders.isEmpty && persisted == input)
            }
        }
    }

    @Test
    func atomicWriteFailurePreservesLiveSettingsAndInputFiles() throws {
        try withTemporaryDirectory(prefix: "p111-mig") { dir in
            let settingsDir = dir.appendingPathComponent("settings", isDirectory: true)
            try FileManager.default.createDirectory(at: settingsDir, withIntermediateDirectories: false)
            let providerURL = settingsDir.appendingPathComponent("provider-settings.json"), configURL = dir.appendingPathComponent("app-configuration.json")
            let (configStore, providerStore, _, transfer) = try makeTransferHarness(configURL: configURL, providerURL: providerURL)
            let origSettings = providerStore.settings, origProviderBytes = try Data(contentsOf: providerURL)
            let origConfig = configStore.configuration, origConfigBytes = try Data(contentsOf: configURL)

            var updatedConfig = origConfig; updatedConfig.runStorageBasePath = "/test/alternative"
            var root = try encodeISO8601Dict(ExportableSettingsPackage(transferSchemaVersion: 1, appConfiguration: updatedConfig, providerSettings: .empty, exportedAt: Date(), appVersion: "test", secretPlaceholders: []))
            root["providerSettings"] = try jsonDict(legacySettings(version: 1, removedFamily: "geminiACP"))
            let oldExport = try JSONSerialization.data(withJSONObject: root)
            let inputURL = dir.appendingPathComponent("legacy-export.json")
            try oldExport.write(to: inputURL)

            try withReadOnlyDirectory(settingsDir) {
                #expect(throws: (any Error).self) { try transfer.importSettings(from: inputURL) }
                let providerBytes = try Data(contentsOf: providerURL), configBytes = try Data(contentsOf: configURL), inputBytes = try Data(contentsOf: inputURL)
                #expect(providerStore.diagnosticsMessage != nil && providerStore.settings == origSettings && configStore.configuration == origConfig)
                #expect(providerBytes == origProviderBytes && configBytes == origConfigBytes && inputBytes == oldExport)
            }
        }
    }

    private func withSettingsFile(_ body: (URL, URL) throws -> Void) throws {
        try withTemporaryDirectory(prefix: "p111-mig") { dir in try body(dir, dir.appendingPathComponent("provider-settings.json")) }
    }

    private func makeTransferHarness(configURL: URL, providerURL: URL) throws -> (SettingsPackageConfigurationFixture, ProviderSettingsStore, LockedBox<[String: String]>, SettingsTransferService) {
        let configStore = try SettingsPackageConfigurationFixture(fileURL: configURL)
        let providerStore = ProviderSettingsStore(fileURL: providerURL, initialSettings: .empty)
        let credentials = LockedBox<[String: String]>([:])
        let transfer = SettingsTransferService(readConfiguration: { configStore.configuration }, applyConfiguration: { configStore.replace(with: $0) }, providerSettingsStore: providerStore, credentialValue: { credentials.value[$0] })
        return (configStore, providerStore, credentials, transfer)
    }

    private func startupSettingsReadback(at url: URL) throws -> ProviderSettings {
        var bytes: Data?
        let error = Chainworks_ForgeApp.preparePackagedStartup(environment: [:], providerSettingsFileURL: url) { bytes = try? Data(contentsOf: url) }
        #expect(error == nil)
        let unwrapped = try #require(bytes)
        let dict = try jsonDict(unwrapped)
        #expect(dict["migration_version"] as? Int == 2)
        return try JSONDecoder().decode(ProviderSettings.self, from: unwrapped)
    }

    private func withReadOnlyDirectory(_ dir: URL, _ body: () throws -> Void) throws {
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: dir.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: dir.path) }
        try body()
    }

    private func encodeISO8601Dict<T: Encodable>(_ value: T) throws -> [String: Any] {
        let encoder = JSONEncoder(); encoder.dateEncodingStrategy = .iso8601
        return try jsonDict(encoder.encode(value))
    }

    private func legacySettings(version: Int?, survivingProviders: [ConfiguredProvider] = [], removedFamily: String? = nil, preferred: [String: UUID] = [:]) throws -> Data {
        var providers = try #require(JSONSerialization.jsonObject(with: try JSONEncoder().encode(survivingProviders)) as? [[String: Any]])
        if let removedFamily { providers.append(["id": removedID.uuidString, "family": removedFamily]) }
        var root: [String: Any] = ["configuredProviders": providers, "preferredProviderIDsByFamily": preferred.mapValues(\.uuidString), "notificationOnProviderFailure": false, "runStartRequiresCleanPreflight": false]
        root["migration_version"] = version
        return try JSONSerialization.data(withJSONObject: root)
    }
}

@MainActor
private final class SettingsPackageConfigurationFixture {
    private let fileURL: URL
    private(set) var configuration: AppConfiguration
    init(fileURL: URL) throws { self.fileURL = fileURL; configuration = .seededDefault(); try persist(configuration) }
    func replace(with value: AppConfiguration) {
        do { try persist(value); configuration = value }
        catch { Issue.record("Could not persist settings-package configuration fixture: \(error)") }
    }
    private func persist(_ value: AppConfiguration) throws {
        try FileManager.default.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        let encoder = JSONEncoder(); encoder.outputFormatting = [.prettyPrinted, .sortedKeys]; encoder.dateEncodingStrategy = .iso8601
        try encoder.encode(value).write(to: fileURL, options: .atomic)
    }
}
