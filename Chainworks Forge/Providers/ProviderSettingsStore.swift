import CoreFoundation
import Foundation
import Observation

@Observable
final class ProviderSettingsStore {
    private let fileURL: URL
    @MainActor private(set) var settings: ProviderSettings
    @MainActor private(set) var diagnosticsMessage: String?

    @MainActor
    init(fileURL: URL? = nil, initialSettings: ProviderSettings? = nil) {
        self.fileURL = fileURL ?? Self.defaultFileURL()
        self.settings = .empty
        self.diagnosticsMessage = nil

        if let initialSettings {
            try? persistAndApply(
                Self.sanitized(initialSettings),
                failureSummary: "Failed to persist provider settings during initialization"
            )
            return
        }

        do {
            if let loaded = try loadSettings() {
                settings = loaded
            } else {
                try? persistAndApply(
                    Self.sanitized(Self.seededDefault()),
                    failureSummary: "Failed to create default provider settings store"
                )
            }
        } catch {
            recordFailure(summary: "Failed to load or migrate provider settings", error: error)
        }
    }

    @MainActor
    func replace(with settings: ProviderSettings) throws {
        try persistAndApply(Self.sanitized(settings))
    }

    @MainActor
    func upsert(provider: ConfiguredProvider) {
        var updated = settings
        let provider = Self.sanitized(provider)
        if let index = updated.configuredProviders.firstIndex(where: { $0.id == provider.id }) {
            updated.configuredProviders[index] = provider
        } else {
            updated.configuredProviders.append(provider)
        }
        updated.configuredProviders.sort { $0.displayName < $1.displayName }

        if updated.preferredProviderIDsByFamily[provider.family.rawValue] == nil {
            updated.preferredProviderIDsByFamily[provider.family.rawValue] = provider.id
        }
        try? persistAndApply(updated)
    }

    @MainActor
    func removeProvider(id: UUID) {
        guard let provider = settings.configuredProviders.first(where: { $0.id == id }) else { return }
        var updated = settings
        updated.configuredProviders.removeAll { $0.id == id }
        if updated.preferredProviderIDsByFamily[provider.family.rawValue] == id {
            updated.preferredProviderIDsByFamily[provider.family.rawValue] =
                updated.configuredProviders.first(where: { $0.family == provider.family && $0.isEnabled })?.id
        }
        try? persistAndApply(updated)
    }

    @MainActor
    func setPreferredProvider(id: UUID, for family: ProviderFamily) {
        var updated = settings
        updated.preferredProviderIDsByFamily[family.rawValue] = id
        try? persistAndApply(updated)
    }

    private func persist(_ settings: ProviderSettings) throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        try write(encoder.encode(settings))
    }

    private func write(_ data: Data) throws {
        let directory = fileURL.deletingLastPathComponent()
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try data.write(to: fileURL, options: .atomic)
    }

    private func loadSettings() throws -> ProviderSettings? {
        let raw: Data
        do {
            raw = try Data(contentsOf: fileURL)
        } catch {
            let failure = error as NSError
            if failure.domain == NSCocoaErrorDomain,
               failure.code == NSFileReadNoSuchFileError,
               (try? FileManager.default.destinationOfSymbolicLink(atPath: fileURL.path)) == nil {
                return nil
            }
            throw error
        }

        let migrated = try Self.migrateRawProviderSettings(raw)
        let loaded = try JSONDecoder().decode(ProviderSettings.self, from: migrated)
        let normalized = Self.sanitized(loaded)
        if normalized != loaded {
            try persist(normalized)
        } else if migrated != raw {
            try write(migrated)
        }
        return normalized
    }

    @MainActor
    private func persistAndApply(
        _ updated: ProviderSettings,
        failureSummary: String = "Failed to save provider settings"
    ) throws {
        do {
            try persist(updated)
        } catch {
            recordFailure(summary: failureSummary, error: error)
            throw error
        }
        settings = updated
        diagnosticsMessage = nil
    }

    @MainActor
    private func recordFailure(summary: String, error: Error) {
        let message = "\(summary): \(error.localizedDescription)"
        diagnosticsMessage = message
        ForgeLogger.app.error(message)
    }

    // MARK: - Raw settings migration

    /// Migrates persisted settings before the decoder evaluates provider family enum values.
    static func migrateRawProviderSettings(_ data: Data) throws -> Data {
        guard var json = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw ProviderSettingsStoreError.invalidField("provider settings")
        }
        guard try migrateProviderSettingsFields(&json) != nil else { return data }
        return try JSONSerialization.data(withJSONObject: json, options: [.sortedKeys])
    }

    /// Migrates nested settings and removes their retired providers' credential requirements.
    static func migrateRawTransferPackage(_ data: Data) throws -> Data {
        guard var json = try JSONSerialization.jsonObject(with: data) as? [String: Any],
              var nested = json["providerSettings"] as? [String: Any] else {
            throw ProviderSettingsStoreError.invalidField("providerSettings")
        }
        guard let removedIDs = try migrateProviderSettingsFields(&nested) else { return data }
        json["providerSettings"] = nested

        if !removedIDs.isEmpty, var placeholders = json["secretPlaceholders"] as? [String] {
            let prefix = "provider."
            placeholders.removeAll { key in
                guard key.hasPrefix(prefix),
                      let id = UUID(uuidString: String(key.dropFirst(prefix.count))) else { return false }
                return removedIDs.contains(id)
            }
            json["secretPlaceholders"] = placeholders
        }
        return try JSONSerialization.data(withJSONObject: json, options: [.sortedKeys])
    }

    /// Returns IDs removed by this migration, or nil when the input is already current.
    private static func migrateProviderSettingsFields(_ json: inout [String: Any]) throws -> Set<UUID>? {
        let versionKey = "migration_version"
        let currentVersion = ProviderSettings.currentMigrationVersion
        let version: Int
        if let rawVersion = json[versionKey] {
            guard let number = rawVersion as? NSNumber,
                  CFGetTypeID(number) != CFBooleanGetTypeID(),
                  let parsed = number as? Int else {
                throw ProviderSettingsStoreError.invalidField(versionKey)
            }
            version = parsed
        } else {
            version = 0
        }

        guard (0...currentVersion).contains(version) else {
            throw ProviderSettingsStoreError.unsupportedMigrationVersion(version)
        }
        guard version < currentVersion else { return nil }

        if version == 0 {
            json["configuredProviders"] = json["configuredProviders"] ?? []
            json["preferredProviderIDsByFamily"] = json["preferredProviderIDsByFamily"] ?? [:]
            json["notificationOnProviderFailure"] = json["notificationOnProviderFailure"] ?? true
            json["runStartRequiresCleanPreflight"] = json["runStartRequiresCleanPreflight"] ?? true
        }
        guard let providers = json["configuredProviders"] as? [[String: Any]] else {
            throw ProviderSettingsStoreError.invalidField("configuredProviders")
        }
        guard let preferred = json["preferredProviderIDsByFamily"] as? [String: Any] else {
            throw ProviderSettingsStoreError.invalidField("preferredProviderIDsByFamily")
        }

        let retiredFamilies: Set<String> = ["gemini", "geminiACP", "gemini_acp", "gemini-acp", "gemini_cli", "gemini_cli_acp"]
        let removedFamilies = version == 0 ? retiredFamilies.union(["codex"]) : retiredFamilies
        var removedIDs = Set<UUID>()
        let survivingProviders = try providers.compactMap { provider -> [String: Any]? in
            guard let family = provider["family"] as? String else { return provider }
            if removedFamilies.contains(family) {
                if let rawID = provider["id"] as? String, let id = UUID(uuidString: rawID) {
                    removedIDs.insert(id)
                }
                return nil
            }

            guard version == 0 else { return provider }
            var migrated = provider
            if family == "claude" {
                migrated["family"] = ProviderFamily.claudeACP.rawValue
                migrated["transport"] = ProviderTransport.cli.rawValue
                migrated["endpoint"] = NSNull()
                if migrated["displayName"] as? String == "Claude Goose" {
                    migrated["displayName"] = "Claude ACP"
                }
                migrated["capabilities"] = try encodedCapabilitiesJSON(.default(for: .claudeACP))
                migrated["adapterVersion"] = "acp-v1"
                migrated["isEnabled"] = true
            } else if migrated["transport"] as? String == "goose_server" {
                migrated["transport"] = ProviderTransport.cli.rawValue
            }
            return migrated
        }

        let survivingIDs = Set(survivingProviders.compactMap { provider in
            (provider["id"] as? String).flatMap(UUID.init(uuidString:))
        })
        json["configuredProviders"] = survivingProviders

        var retainedPreferences = preferred
        for family in removedFamilies {
            if let rawID = retainedPreferences.removeValue(forKey: family) as? String,
               let id = UUID(uuidString: rawID) {
                removedIDs.insert(id)
            }
        }
        retainedPreferences = retainedPreferences.filter { _, rawID in
            // Leave malformed values for the typed decoder to reject.
            guard let rawID = rawID as? String, let id = UUID(uuidString: rawID) else { return true }
            return survivingIDs.contains(id)
        }
        if version == 0,
           let legacyClaude = retainedPreferences.removeValue(forKey: "claude"),
           retainedPreferences[ProviderFamily.claudeACP.rawValue] == nil {
            retainedPreferences[ProviderFamily.claudeACP.rawValue] = legacyClaude
        }
        json["preferredProviderIDsByFamily"] = retainedPreferences
        json[versionKey] = currentVersion
        return removedIDs.subtracting(survivingIDs)
    }

    private static func encodedCapabilitiesJSON(_ capabilities: ProviderCapabilities) throws -> [String: Any] {
        let data = try JSONEncoder().encode(capabilities)
        guard let object = try JSONSerialization.jsonObject(with: data) as? [String: Any] else {
            throw ProviderSettingsStoreError.invalidField("capabilities")
        }
        return object
    }

    private static func sanitized(_ settings: ProviderSettings) -> ProviderSettings {
        var normalized = settings
        normalized.configuredProviders = settings.configuredProviders.map { sanitized($0) }
        return normalized
    }

    private static func sanitized(_ provider: ConfiguredProvider) -> ConfiguredProvider {
        var provider = provider
        provider.defaultModel = ProviderDefaults.canonicalModel(
            provider.defaultModel,
            for: provider.family,
            transport: provider.transport
        )

        if let defaultModel = provider.defaultModel,
           !ProviderDefaults.model(defaultModel, isCompatibleWith: provider.family) {
            provider.defaultModel = ProviderDefaults.defaultModel(for: provider.family)
        }

        let generatedNamesForOtherFamilies = ProviderFamily.allCases
            .filter { $0 != provider.family }
            .map { ProviderDefaults.generatedDisplayName(for: $0, transport: provider.transport) }
        if generatedNamesForOtherFamilies.contains(provider.displayName) {
            provider.displayName = ProviderDefaults.generatedDisplayName(for: provider.family, transport: provider.transport)
        }
        return provider
    }

    static func defaultFileURL() -> URL {
        AppConfiguration.defaultSupportRoot()
            .appendingPathComponent("provider-settings.json")
    }

    private static func seededDefault() -> ProviderSettings {
        let environment = ProcessInfo.processInfo.environment
        var providers: [ConfiguredProvider] = [
            ConfiguredProvider(
                family: .codexACP,
                displayName: "Codex ACP",
                transport: .cli,
                authMode: .apiKey,
                defaultModel: "gpt-5"
            ),
            ConfiguredProvider(
                family: .claudeACP,
                displayName: "Claude ACP",
                transport: .cli,
                authMode: .apiKey,
                defaultModel: "sonnet"
            ),
            ConfiguredProvider(
                family: .antigravityACP,
                displayName: "Antigravity CLI",
                transport: .cli,
                authMode: .none,
                defaultModel: ProviderDefaults.defaultModel(for: .antigravityACP)
            ),
            ConfiguredProvider(
                family: .auggie,
                displayName: "Auggie CLI",
                transport: .cli,
                authMode: .apiKey,
                defaultModel: "auggie-default",
                isEnabled: false
            ),
            ConfiguredProvider(
                family: .junie,
                displayName: "Junie CLI",
                transport: .cli,
                authMode: .apiKey,
                defaultModel: "junie-default",
                isEnabled: false
            )
        ]

        if let liveProvider = environment["CHAINWORKS_LIVE_PROVIDER"],
           let family = ProviderFamily.from(runtimeIdentifier: liveProvider) {
            providers.removeAll { $0.family == family }
            providers.append(ConfiguredProvider(
                family: family,
                displayName: "\(family.displayName) Seeded",
                transport: .cli,
                authMode: .none,
                defaultModel: environment["CHAINWORKS_LIVE_MODEL"],
                capabilities: .default(for: family)
            ))
        }

        let preferred = Dictionary(uniqueKeysWithValues: providers.map { ($0.family.rawValue, $0.id) })

        return ProviderSettings(
            configuredProviders: providers,
            preferredProviderIDsByFamily: preferred,
            notificationOnProviderFailure: true,
            runStartRequiresCleanPreflight: true
        )
    }
}

private enum ProviderSettingsStoreError: LocalizedError {
    case invalidField(String)
    case unsupportedMigrationVersion(Int)

    var errorDescription: String? {
        switch self {
        case .invalidField(let field):
            return "Invalid provider settings field '\(field)'"
        case .unsupportedMigrationVersion(let version):
            return "Provider settings migration version \(version) is not supported"
        }
    }
}
