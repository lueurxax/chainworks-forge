import Foundation

struct AppConfiguration: Codable, Equatable, Sendable {
    var runStorageBasePath: String
    var worktreeBasePath: String?
    var workflowSourcePath: String, agentCatalogSourcePath: String
    var supportBundleExportPath: String?
    var activeConfigurationSource: ConfigurationSource

    var runStorageBaseURL: URL { URL(fileURLWithPath: runStorageBasePath, isDirectory: true) }
    var workflowSourceURL: URL { URL(fileURLWithPath: workflowSourcePath) }
    var agentCatalogSourceURL: URL { URL(fileURLWithPath: agentCatalogSourcePath) }

    private static let stockWorkflowRelativePath = "examples/workflows/full-mvp-live.yaml"

    static func seededDefault() -> AppConfiguration {
        let repoRoot = defaultRepositoryRoot(), supportRoot = defaultSupportRoot()
        return AppConfiguration(
            runStorageBasePath: supportRoot.appendingPathComponent("runs", isDirectory: true).path,
            worktreeBasePath: supportRoot.appendingPathComponent("worktrees", isDirectory: true).path,
            workflowSourcePath: (Bundle.main.url(forResource: "full-mvp-live", withExtension: "yaml")
                ?? repoRoot.appendingPathComponent(stockWorkflowRelativePath)).path,
            agentCatalogSourcePath: repoRoot.appendingPathComponent("examples/agents/agents.yaml").path,
            supportBundleExportPath: supportRoot.appendingPathComponent("exports", isDirectory: true).path,
            activeConfigurationSource: .persistedSettings
        )
    }

    static func defaultRepositoryRoot() -> URL {
        defaultRepositoryRoot(
            currentDirectoryPath: FileManager.default.currentDirectoryPath, bundleURL: Bundle.main.bundleURL,
            allowsDocumentsFallback: allowsDocumentsFallbackForCurrentProcess, sourceFilePath: #filePath
        )
    }

    static func defaultRepositoryRoot(currentDirectoryPath: String, bundleURL: URL?, allowsDocumentsFallback: Bool, sourceFilePath: String) -> URL {
        let candidates = candidateRepositoryRoots(
            currentDirectoryPath: currentDirectoryPath, bundleURL: bundleURL,
            allowsDocumentsFallback: allowsDocumentsFallback, sourceFilePath: sourceFilePath
        )
        return candidates.first { FileManager.default.fileExists(atPath: $0.appendingPathComponent("examples/agents/agents.yaml").path) } ?? candidates[0]
    }

    static func candidateRepositoryRoots(
        currentDirectoryPath: String = FileManager.default.currentDirectoryPath,
        bundleURL: URL? = Bundle.main.bundleURL,
        allowsDocumentsFallback: Bool = AppConfiguration.allowsDocumentsFallbackForCurrentProcess,
        sourceFilePath: String = #filePath
    ) -> [URL] {
        var candidates: [URL] = []
        func append(_ url: URL?) {
            guard let standardized = url?.standardizedFileURL, !candidates.contains(where: { $0.standardizedFileURL == standardized }) else { return }
            candidates.append(standardized)
        }
        if let override = ProcessInfo.processInfo.environment["CHAINWORKS_REPOSITORY_ROOT"], !override.isEmpty {
            append(URL(fileURLWithPath: override, isDirectory: true))
        }
        let currentDirectoryURL = URL(fileURLWithPath: currentDirectoryPath, isDirectory: true)
        let currentPath = currentDirectoryURL.standardizedFileURL.path
        let sourceRepositoryRoot = repositoryRootDerivedFromSourcePath(sourceFilePath)
        let sourcePath = sourceRepositoryRoot.standardizedFileURL.path
        let authorizedRoots = SecurityScopedAccess.authorizedRepositoryRoots()
        if authorizedRoots.contains(where: { currentPath == $0.path || currentPath.hasPrefix($0.path + "/") })
            || currentPath == sourcePath || currentPath.hasPrefix(sourcePath + "/") {
            append(currentDirectoryURL)
        }
        append(sourceRepositoryRoot)
        authorizedRoots.forEach(append)
        if let bundleURL {
            append(bundleURL); append(bundleURL.deletingLastPathComponent()); append(bundleURL.deletingLastPathComponent().deletingLastPathComponent())
        }
        if allowsDocumentsFallback, let fallback = bookmarkedDocumentsFallback() { append(fallback) }
        if candidates.isEmpty { append(URL(fileURLWithPath: FileManager.default.currentDirectoryPath, isDirectory: true)) }
        return candidates
    }

    static func repositoryRootDerivedFromSourcePath(_ sourceFilePath: String = #filePath) -> URL {
        URL(fileURLWithPath: sourceFilePath, isDirectory: false).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }

    static func preferredExampleURL(
        configuredURL: URL? = nil, repoRelativePath: String, bundledURL: URL? = nil,
        currentDirectoryPath: String = FileManager.default.currentDirectoryPath,
        allowsDocumentsFallback: Bool = AppConfiguration.allowsDocumentsFallbackForCurrentProcess,
        sourceFilePath: String = #filePath
    ) -> URL? {
        let trimmed = repoRelativePath.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        var candidates: [URL?] = [configuredURL]
        // The shipped workflow must match the shipped daemon, whatever checkout is nearby.
        if trimmed == stockWorkflowRelativePath { candidates.append(bundledURL) }
        let sourceRepositoryRoot = repositoryRootDerivedFromSourcePath(sourceFilePath)
        let currentDirectoryURL = URL(fileURLWithPath: currentDirectoryPath, isDirectory: true)
        let currentPath = currentDirectoryURL.standardizedFileURL.path, sourcePath = sourceRepositoryRoot.standardizedFileURL.path
        if currentPath == sourcePath || currentPath.hasPrefix(sourcePath + "/") || SecurityScopedAccess.hasBookmark(for: currentDirectoryURL) {
            candidates.append(currentDirectoryURL.appendingPathComponent(trimmed))
        }
        candidates.append(sourceRepositoryRoot.appendingPathComponent(trimmed))
        candidates.append(contentsOf: SecurityScopedAccess.authorizedRepositoryRoots().map { $0.appendingPathComponent(trimmed) })
        candidates.append(defaultRepositoryRoot(
            currentDirectoryPath: currentDirectoryPath, bundleURL: nil,
            allowsDocumentsFallback: allowsDocumentsFallback, sourceFilePath: sourceFilePath
        ).appendingPathComponent(trimmed))
        if allowsDocumentsFallback, let fallback = bookmarkedDocumentsFallback() { candidates.append(fallback.appendingPathComponent(trimmed)) }
        candidates.append(bundledURL)
        return candidates.compactMap { $0 }.first { SecurityScopedAccess.fileExists(at: $0) }
    }

    private static func bookmarkedDocumentsFallback() -> URL? {
        let fallback = URL(fileURLWithPath: NSHomeDirectory(), isDirectory: true).appendingPathComponent("Documents/Chainworks Forge", isDirectory: true)
        return SecurityScopedAccess.hasBookmark(for: fallback) ? fallback : nil
    }

    static func defaultSupportRoot() -> URL {
        let fm = FileManager.default, env = ProcessInfo.processInfo.environment
        if env["CHAINWORKS_IN_MEMORY_STORE"] == "1" {
            let base = fm.temporaryDirectory.appendingPathComponent("ChainworksForgeSupport", isDirectory: true)
            if let sessionID = env["CHAINWORKS_UI_TEST_SESSION_ID"], !sessionID.isEmpty { return base.appendingPathComponent(sessionID, isDirectory: true) }
            return base
        }
        let appSupport = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? fm.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support", isDirectory: true)
        return appSupport.appendingPathComponent("Chainworks Forge", isDirectory: true)
    }

    static var allowsDocumentsFallbackForCurrentProcess: Bool {
        let env = ProcessInfo.processInfo.environment
        return env["CHAINWORKS_IN_MEMORY_STORE"] != "1" && env["CHAINWORKS_UI_TEST_SESSION_ID"] == nil && env["CHAINWORKS_UI_TEST_INITIAL_TAB"] == nil
    }
}

enum ConfigurationSource: String, Codable, CaseIterable, Sendable {
    case persistedSettings = "persisted_settings", seededFromEnv = "seeded_from_env", developmentEnvOverride = "development_env_override"

    var displayName: String {
        switch self {
        case .persistedSettings: "Persisted Settings"
        case .seededFromEnv: "Seeded from Environment"
        case .developmentEnvOverride: "Development Env Override"
        }
    }
}
