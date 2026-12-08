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
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let codex = ConfiguredProvider(
            id: codexID,
            family: .codexACP,
            displayName: "Custom Codex",
            transport: .httpAPI,
            endpoint: "https://example.test/agent",
            authMode: .sessionToken,
            defaultModel: "gpt-5.3",
            adapterVersion: "custom-v1",
            isEnabled: false
        )
        let data = try legacySettings(
            version: 1,
            survivingProviders: [codex],
            removedFamily: family,
            preferred: [family: removedID, "claudeACP": removedID, "codexACP": codexID]
        )
        try data.write(to: url)

        let store = ProviderSettingsStore(fileURL: url)
        #expect(store.diagnosticsMessage == nil)
        #expect(store.settings.configuredProviders == [codex])
        #expect(store.settings.preferredProviderIDsByFamily == ["codexACP": codexID])
        #expect(!store.settings.notificationOnProviderFailure)
        #expect(!store.settings.runStartRequiresCleanPreflight)

        let migrated = try Data(contentsOf: url)
        let json = try jsonObject(migrated)
        #expect(json["migration_version"] as? Int == 2)
        #expect(try ProviderSettingsStore.migrateRawProviderSettings(migrated) == migrated)
        #expect(ProviderSettingsStore(fileURL: url).settings == store.settings)
        #expect(try Data(contentsOf: url) == migrated)

        store.setPreferredProvider(id: codexID, for: .codexACP)
        let saved = try jsonObject(Data(contentsOf: url))
        #expect(saved["migration_version"] as? Int == 2)
        #expect(ProviderSettingsStore(fileURL: url).settings == store.settings)
    }

    @Test
    func migrationPersistsEmptySettingsAfterRemovingDanglingPreference() throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let data = try legacySettings(version: 1, preferred: ["claudeACP": danglingID])
        try data.write(to: url)

        let store = ProviderSettingsStore(fileURL: url)
        #expect(store.diagnosticsMessage == nil)
        #expect(store.settings.configuredProviders.isEmpty)
        #expect(store.settings.preferredProviderIDsByFamily.isEmpty)
        #expect(!store.settings.notificationOnProviderFailure)
        #expect(!store.settings.runStartRequiresCleanPreflight)
        #expect(try jsonObject(Data(contentsOf: url))["migration_version"] as? Int == 2)
        #expect(ProviderSettingsStore(fileURL: url).settings == store.settings)
    }

    @Test
    func restoringPremigrationCopyReappliesCleanupAfterLegacyOverwrite() throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let backup = directory.appendingPathComponent("premigration-copy.json")
        let codex = ConfiguredProvider(
            id: codexID, family: .codexACP, displayName: "Retained Codex",
            transport: .cli, authMode: .none
        )
        let input = try legacySettings(
            version: 1,
            survivingProviders: [codex],
            removedFamily: "geminiACP",
            preferred: ["codexACP": codexID, "geminiACP": removedID]
        )
        try input.write(to: url)
        try FileManager.default.copyItem(at: url, to: backup)

        let firstReadback = try startupSettingsReadback(at: url)
        #expect(firstReadback.configuredProviders == [codex])
        #expect(firstReadback.preferredProviderIDsByFamily == ["codexACP": codexID])

        let replacement = ConfiguredProvider(
            id: previousCodexID, family: .codexACP, displayName: "Legacy Seeded Codex",
            transport: .cli, authMode: .none
        )
        let legacyOverwrite = try legacySettings(
            version: nil,
            survivingProviders: [replacement],
            removedFamily: "geminiACP",
            preferred: ["codexACP": replacement.id, "geminiACP": removedID]
        )
        try legacyOverwrite.write(to: url, options: .atomic)
        try Data(contentsOf: backup).write(to: url, options: .atomic)

        let recovered = try startupSettingsReadback(at: url)
        #expect(recovered == firstReadback)
        #expect(recovered.configuredProviders == [codex])
        #expect(recovered.preferredProviderIDsByFamily == ["codexACP": codexID])
        #expect(try jsonObject(Data(contentsOf: url))["migration_version"] as? Int == 2)
        #expect(try Data(contentsOf: backup) == input)
    }

    private func startupSettingsReadback(at url: URL) throws -> ProviderSettings {
        var registeredSettingsBytes: Data?
        let error = Chainworks_ForgeApp.preparePackagedStartup(
            environment: [:], providerSettingsFileURL: url
        ) {
            registeredSettingsBytes = try? Data(contentsOf: url)
        }
        #expect(error == nil)
        let bytes = try #require(registeredSettingsBytes)
        #expect(try jsonObject(bytes)["migration_version"] as? Int == 2)
        return try JSONDecoder().decode(ProviderSettings.self, from: bytes)
    }

    @Test(arguments: [false, true])
    func packagedStartupSurfacesMigrationWriteFailureAndRegistersDaemon(uiAutomation: Bool) throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let legacy = try legacySettings(version: 1, removedFamily: "geminiACP")
        try legacy.write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: directory.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: directory.path) }

        let environment = uiAutomation ? [
            "CHAINWORKS_UI_TEST_SESSION_ID": "protected-settings",
            "CHAINWORKS_UI_TEST_PROVIDER_SETTINGS_PATH": url.path,
            "CHAINWORKS_IN_MEMORY_STORE": "1",
        ] : [:]
        var bytesAtRegistration: Data?
        let error = Chainworks_ForgeApp.preparePackagedStartup(
            environment: environment, providerSettingsFileURL: uiAutomation ? nil : url
        ) {
            bytesAtRegistration = try? Data(contentsOf: url)
        }
        #expect(error?.contains("Failed to load or migrate provider settings") == true)
        #expect(bytesAtRegistration == legacy)
        #expect(try Data(contentsOf: url) == legacy)
    }

    @Test
    func packagedStartupPreservesTestHostIsolation() throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let legacy = try legacySettings(version: 1, removedFamily: "geminiACP")
        try legacy.write(to: url)

        for (environment, shouldRegister) in [
            (["XCTestConfigurationFilePath": "/fixture"], false),
            (["CHAINWORKS_UI_TEST_SESSION_ID": "fixture"], true),
            (["CHAINWORKS_IN_MEMORY_STORE": "1"], true),
        ] {
            var registered = false
            let error = Chainworks_ForgeApp.preparePackagedStartup(
                environment: environment, providerSettingsFileURL: url
            ) {
                registered = true
            }
            #expect(error == nil)
            #expect(registered == shouldRegister)
            #expect(try Data(contentsOf: url) == legacy)
        }
    }

    @Test
    func versionZeroConvertsLegacyClaudeAndGooseTransport() throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let claude = ConfiguredProvider(
            id: claudeID, family: .claudeACP, displayName: "Custom Claude",
            transport: .httpAPI, endpoint: "https://example.test/goose", authMode: .none,
            defaultModel: "sonnet", adapterVersion: "goose-v0", isEnabled: false
        )
        let codex = ConfiguredProvider(
            id: codexID, family: .codexACP, displayName: "Current Codex",
            transport: .cli, authMode: .none
        )
        let raw = try legacySettings(
            version: nil,
            survivingProviders: [claude, codex],
            removedFamily: "gemini",
            preferred: ["claude": claudeID, "codex": previousCodexID, "gemini": removedID, "codexACP": codexID]
        )
        var json = try jsonObject(raw)
        var providers = try #require(json["configuredProviders"] as? [[String: Any]])
        providers[0]["family"] = "claude"
        providers[0]["transport"] = "goose_server"
        providers[1]["transport"] = "goose_server"
        providers.append(["id": previousCodexID.uuidString, "family": "codex", "transport": "goose_server"])
        json["configuredProviders"] = providers
        json.removeValue(forKey: "runStartRequiresCleanPreflight")
        try JSONSerialization.data(withJSONObject: json).write(to: url)

        let store = ProviderSettingsStore(fileURL: url)
        var expectedClaude = claude
        expectedClaude.transport = .cli
        expectedClaude.endpoint = nil
        expectedClaude.adapterVersion = "acp-v1"
        expectedClaude.isEnabled = true
        #expect(store.diagnosticsMessage == nil)
        #expect(store.settings.configuredProviders == [expectedClaude, codex])
        #expect(store.settings.preferredProviderIDsByFamily == ["claudeACP": claudeID, "codexACP": codexID])
        #expect(!store.settings.notificationOnProviderFailure)
        #expect(store.settings.runStartRequiresCleanPreflight)
    }

    @Test(arguments: [0, 1])
    func importRemovesOnlyRetiredSecretPlaceholdersAndExportsVersionTwo(version: Int) throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let configurationStore = try SettingsPackageConfigurationFixture(
            fileURL: directory.appendingPathComponent("app-configuration.json")
        )
        let providerStore = ProviderSettingsStore(
            fileURL: directory.appendingPathComponent("provider-settings.json"), initialSettings: .empty
        )
        var credentials: [String: String] = [:]
        let transfer = SettingsTransferService(
            readConfiguration: { configurationStore.configuration },
            applyConfiguration: { configurationStore.replace(with: $0) },
            providerSettingsStore: providerStore,
            credentialValue: { credentials[$0] }
        )
        let codex = ConfiguredProvider(
            id: codexID, family: .codexACP, displayName: "Kept Codex",
            transport: .cli, authMode: .sessionToken, defaultModel: "gpt-5"
        )
        let keptPlaceholder = "provider.\(codexID.uuidString)"
        let retiredPreferencePlaceholder = "provider.\(retiredPreferenceID.uuidString.lowercased())"
        let unrelatedPlaceholder = "unrelated.\(removedID.uuidString)"
        var importedConfiguration = configurationStore.configuration
        importedConfiguration.runStorageBasePath = "/test/imported-runs"
        let package = ExportableSettingsPackage(
            transferSchemaVersion: 1,
            appConfiguration: importedConfiguration,
            providerSettings: .empty,
            exportedAt: Date(timeIntervalSince1970: 12),
            appVersion: "test-build",
            secretPlaceholders: [
                "provider.\(removedID.uuidString.lowercased())", retiredPreferencePlaceholder,
                keptPlaceholder, unrelatedPlaceholder
            ]
        )
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        var root = try jsonObject(encoder.encode(package))
        var nested = try jsonObject(legacySettings(
            version: version,
            survivingProviders: [codex],
            removedFamily: version == 0 ? "gemini" : "geminiACP",
            preferred: [
                "geminiACP": removedID,
                "gemini_cli": retiredPreferenceID,
                "gemini_acp": codexID,
                "claudeACP": danglingID,
                "codexACP": codexID
            ]
        ))
        if version == 0 {
            var providers = try #require(nested["configuredProviders"] as? [[String: Any]])
            providers.append(["id": previousCodexID.uuidString, "family": "codex"])
            nested["configuredProviders"] = providers
        }
        root["providerSettings"] = nested
        if version == 0 {
            root["secretPlaceholders"] = package.secretPlaceholders + ["provider.\(previousCodexID.uuidString)"]
        }
        root["otherPackageField"] = ["value": 7]
        let input = try JSONSerialization.data(withJSONObject: root)
        let url = directory.appendingPathComponent("old-export.json")
        try input.write(to: url)

        let cleaned = try ProviderSettingsStore.migrateRawTransferPackage(input)
        let cleanedRoot = try jsonObject(cleaned)
        #expect(cleanedRoot["secretPlaceholders"] as? [String] == [keptPlaceholder, unrelatedPlaceholder])
        #expect(cleanedRoot["otherPackageField"] as? [String: Int] == ["value": 7])
        #expect(cleanedRoot["appVersion"] as? String == "test-build")
        #expect(try ProviderSettingsStore.migrateRawTransferPackage(cleaned) == cleaned)

        let baseline = providerStore.settings
        let error = #expect(throws: SettingsTransferError.self) { try transfer.importSettings(from: url) }
        guard case .missingPlaceholders(let missing)? = error else {
            Issue.record("Expected credential validation to report only the retained placeholders")
            return
        }
        #expect(missing == [keptPlaceholder, unrelatedPlaceholder])
        #expect(providerStore.settings == baseline)

        credentials[keptPlaceholder] = "test-value"
        credentials[unrelatedPlaceholder] = "test-value"
        try transfer.importSettings(from: url)
        #expect(try Data(contentsOf: url) == input)
        #expect(configurationStore.configuration == importedConfiguration)
        #expect(providerStore.settings.configuredProviders == [codex])
        #expect(providerStore.settings.preferredProviderIDsByFamily == ["codexACP": codexID])
        #expect(!providerStore.settings.notificationOnProviderFailure)

        let exported = try transfer.exportSettings(to: directory)
        let encodedPackage = try jsonObject(Data(contentsOf: exported))
        let encodedSettings = try #require(encodedPackage["providerSettings"] as? [String: Any])
        #expect(encodedSettings["migration_version"] as? Int == 2)
        #expect(encodedPackage["secretPlaceholders"] as? [String] == [keptPlaceholder])
        let first = providerStore.settings
        try transfer.importSettings(from: exported)
        #expect(providerStore.settings == first)
    }

    @Test(arguments: [
        Data("{".utf8),
        Data(#"{"migration_version":1,"configuredProviders":"wrong","preferredProviderIDsByFamily":{},"notificationOnProviderFailure":true,"runStartRequiresCleanPreflight":true}"#.utf8),
        Data(#"{"migration_version":3,"configuredProviders":[],"preferredProviderIDsByFamily":{},"notificationOnProviderFailure":true,"runStartRequiresCleanPreflight":true}"#.utf8)
    ])
    func invalidLocalSettingsAreRetained(data: Data) throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        try data.write(to: url)

        let store = ProviderSettingsStore(fileURL: url)
        #expect(store.diagnosticsMessage != nil)
        #expect(store.settings.configuredProviders.isEmpty)
        #expect(try Data(contentsOf: url) == data)
    }

    @Test
    func localMigrationWriteFailurePreservesOriginalBytes() throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appendingPathComponent("provider-settings.json")
        let input = try legacySettings(version: 1, removedFamily: "geminiACP")
        try input.write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: directory.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: directory.path) }

        let store = ProviderSettingsStore(fileURL: url)
        #expect(store.diagnosticsMessage != nil)
        #expect(store.settings.configuredProviders.isEmpty)
        #expect(try Data(contentsOf: url) == input)
    }

    @Test
    func atomicWriteFailurePreservesLiveSettingsAndInputFiles() throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }
        let settingsDirectory = directory.appendingPathComponent("settings", isDirectory: true)
        try FileManager.default.createDirectory(at: settingsDirectory, withIntermediateDirectories: false)
        let providerURL = settingsDirectory.appendingPathComponent("provider-settings.json")
        let providerStore = ProviderSettingsStore(fileURL: providerURL, initialSettings: .empty)
        let originalSettings = providerStore.settings
        let originalProviderBytes = try Data(contentsOf: providerURL)
        let configurationURL = directory.appendingPathComponent("app-configuration.json")
        let configurationStore = try SettingsPackageConfigurationFixture(fileURL: configurationURL)
        let originalConfiguration = configurationStore.configuration
        let originalConfigurationBytes = try Data(contentsOf: configurationURL)
        let transfer = SettingsTransferService(
            readConfiguration: { configurationStore.configuration },
            applyConfiguration: { configurationStore.replace(with: $0) },
            providerSettingsStore: providerStore,
            credentialValue: { _ in nil }
        )
        var updatedConfiguration = originalConfiguration
        updatedConfiguration.runStorageBasePath = "/test/alternative"
        let package = ExportableSettingsPackage(
            transferSchemaVersion: 1, appConfiguration: updatedConfiguration,
            providerSettings: .empty, exportedAt: Date(), appVersion: "test", secretPlaceholders: []
        )
        let encoder = JSONEncoder()
        encoder.dateEncodingStrategy = .iso8601
        var root = try jsonObject(encoder.encode(package))
        root["providerSettings"] = try jsonObject(legacySettings(version: 1, removedFamily: "geminiACP"))
        let oldExport = try JSONSerialization.data(withJSONObject: root)
        let inputURL = directory.appendingPathComponent("legacy-export.json")
        try oldExport.write(to: inputURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o500], ofItemAtPath: settingsDirectory.path)
        defer { try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: settingsDirectory.path) }

        #expect(throws: (any Error).self) { try transfer.importSettings(from: inputURL) }
        #expect(providerStore.diagnosticsMessage != nil)
        #expect(providerStore.settings == originalSettings)
        #expect(configurationStore.configuration == originalConfiguration)
        #expect(try Data(contentsOf: providerURL) == originalProviderBytes)
        #expect(try Data(contentsOf: configurationURL) == originalConfigurationBytes)
        #expect(try Data(contentsOf: inputURL) == oldExport)
    }

    private func legacySettings(
        version: Int?,
        survivingProviders: [ConfiguredProvider] = [],
        removedFamily: String? = nil,
        preferred: [String: UUID] = [:]
    ) throws -> Data {
        let encoded = try JSONEncoder().encode(survivingProviders)
        var providers = try #require(JSONSerialization.jsonObject(with: encoded) as? [[String: Any]])
        if let removedFamily {
            providers.append(["id": removedID.uuidString, "family": removedFamily])
        }
        var root: [String: Any] = [
            "configuredProviders": providers,
            "preferredProviderIDsByFamily": preferred.mapValues(\.uuidString),
            "notificationOnProviderFailure": false,
            "runStartRequiresCleanPreflight": false
        ]
        root["migration_version"] = version
        return try JSONSerialization.data(withJSONObject: root)
    }

    private func jsonObject(_ data: Data) throws -> [String: Any] {
        try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func temporaryDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        return url
    }
}


@MainActor
private final class SettingsPackageConfigurationFixture {
    private let fileURL: URL
    private(set) var configuration: AppConfiguration

    init(fileURL: URL) throws {
        self.fileURL = fileURL
        configuration = AppConfiguration.seededDefault()
        try persist(configuration)
    }

    func replace(with value: AppConfiguration) {
        do {
            try persist(value)
            configuration = value
        } catch {
            Issue.record("Could not persist settings-package configuration fixture: \(error)")
        }
    }

    private func persist(_ value: AppConfiguration) throws {
        try FileManager.default.createDirectory(at: fileURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        encoder.dateEncodingStrategy = .iso8601
        try encoder.encode(value).write(to: fileURL, options: .atomic)
    }
}
