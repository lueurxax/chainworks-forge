import Foundation

struct ProviderSettings: Codable, Equatable, Sendable {
    static let currentMigrationVersion = 2

    var migrationVersion = ProviderSettings.currentMigrationVersion
    var configuredProviders: [ConfiguredProvider]
    var preferredProviderIDsByFamily: [String: UUID]
    var notificationOnProviderFailure: Bool
    var runStartRequiresCleanPreflight: Bool

    private enum CodingKeys: String, CodingKey {
        case migrationVersion = "migration_version"
        case configuredProviders
        case preferredProviderIDsByFamily
        case notificationOnProviderFailure
        case runStartRequiresCleanPreflight
    }

    static let empty = ProviderSettings(
        configuredProviders: [],
        preferredProviderIDsByFamily: [:],
        notificationOnProviderFailure: true,
        runStartRequiresCleanPreflight: true
    )
}
