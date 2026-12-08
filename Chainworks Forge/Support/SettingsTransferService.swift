import Foundation

struct ExportableSettingsPackage: Codable, Equatable {
    var transferSchemaVersion: Int
    var appConfiguration: AppConfiguration
    var providerSettings: ProviderSettings
    var exportedAt: Date
    var appVersion: String
    var secretPlaceholders: [String]
}

enum SettingsTransferError: Error, LocalizedError {
    case unsupportedSchema(Int)
    case missingPlaceholders([String])
    case invalidConfiguration(String)
    case unsupportedProviderFamily(String)

    var errorDescription: String? {
        switch self {
        case .unsupportedSchema(let version):
            return "Settings schema version \(version) is not supported"
        case .missingPlaceholders(let placeholders):
            return "Imported settings require credentials: \(placeholders.joined(separator: ", "))"
        case .invalidConfiguration(let reason):
            return "Imported settings are invalid: \(reason)"
        case .unsupportedProviderFamily(let family):
            return "Imported settings reference unsupported provider family '\(family)'"
        }
    }
}

@MainActor
struct SettingsTransferService {
    static let currentSchemaVersion = 1

    let readConfiguration: @MainActor () -> AppConfiguration
    let applyConfiguration: @MainActor (AppConfiguration) -> Void
    let providerSettingsStore: ProviderSettingsStore
    /// The caller resolves existing credentials; importing never seeds or fabricates them.
    let credentialValue: @MainActor (String) throws -> String?

    func exportSettings(to directory: URL? = nil) throws -> URL {
        let appConfiguration = readConfiguration()
        let outputDirectory = directory
            ?? (appConfiguration.supportBundleExportPath.map {
                URL(fileURLWithPath: $0, isDirectory: true)
            } ?? AppConfiguration.defaultSupportRoot().appendingPathComponent("exports", isDirectory: true))
        SecurityScopedAccess.remember(url: outputDirectory, kind: .supportBundleRoot)

        let placeholders: [String] = providerSettingsStore.settings.configuredProviders.compactMap { provider in
            switch provider.authMode {
            case .none:
                return nil
            case .apiKey, .sessionToken:
                return "provider.\(provider.id.uuidString)"
            }
        }

        let package = ExportableSettingsPackage(
            transferSchemaVersion: Self.currentSchemaVersion,
            appConfiguration: appConfiguration,
            providerSettings: providerSettingsStore.settings,
            exportedAt: Date(),
            appVersion: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "dev",
            secretPlaceholders: placeholders
        )

        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        encoder.dateEncodingStrategy = .iso8601
        let payload = try encoder.encode(package)
        return try SecurityScopedAccess.withAccess(to: outputDirectory) { securedDirectory in
            try FileManager.default.createDirectory(at: securedDirectory, withIntermediateDirectories: true)
            let fileURL = securedDirectory.appendingPathComponent("chainworks-settings.json")
            try payload.write(to: fileURL, options: .atomic)
            return fileURL
        }
    }

    @discardableResult
    func importSettings(from fileURL: URL) throws -> [String] {
        var warnings: [String] = []
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        if !SecurityScopedAccess.remember(url: fileURL, kind: .settingsFile) {
            warnings.append("Imported settings, but access to the selected file could not be bookmarked for future reads.")
        }
        let rawData = try SecurityScopedAccess.loadData(from: fileURL)
        let migratedData = try ProviderSettingsStore.migrateRawTransferPackage(rawData)
        let package = try decoder.decode(ExportableSettingsPackage.self, from: migratedData)

        guard package.transferSchemaVersion == Self.currentSchemaVersion else {
            throw SettingsTransferError.unsupportedSchema(package.transferSchemaVersion)
        }

        try validate(package: package)

        let missingSecrets = package.secretPlaceholders.filter {
            ((try? credentialValue($0)) ?? "").isEmpty
        }

        if !missingSecrets.isEmpty {
            throw SettingsTransferError.missingPlaceholders(missingSecrets)
        }

        try providerSettingsStore.replace(with: package.providerSettings)
        applyConfiguration(package.appConfiguration)

        return warnings
    }

    private func validate(package: ExportableSettingsPackage) throws {
        let appConfiguration = package.appConfiguration
        guard !appConfiguration.runStorageBasePath.isEmpty else {
            throw SettingsTransferError.invalidConfiguration("runStorageBasePath is empty")
        }
        guard !appConfiguration.workflowSourcePath.isEmpty else {
            throw SettingsTransferError.invalidConfiguration("workflowSourcePath is empty")
        }
        guard !appConfiguration.agentCatalogSourcePath.isEmpty else {
            throw SettingsTransferError.invalidConfiguration("agentCatalogSourcePath is empty")
        }

        let configuredProviders = package.providerSettings.configuredProviders
        for provider in configuredProviders {
            if ProviderFamily(rawValue: provider.family.rawValue) == nil {
                throw SettingsTransferError.unsupportedProviderFamily(provider.family.rawValue)
            }
        }
    }
}
