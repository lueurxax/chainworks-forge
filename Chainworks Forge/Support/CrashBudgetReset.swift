import Foundation
#if os(macOS)
import ServiceManagement
#endif

enum CrashBudgetFiles {
    nonisolated static func defaultAppSupportDir(fileManager: FileManager = .default) -> URL {
        fileManager.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/Chainworks Forge", isDirectory: true)
    }

    nonisolated static func crashBudgetURL(appSupportDir: URL) -> URL {
        appSupportDir.appendingPathComponent("crash-budget.json", isDirectory: false)
    }

    nonisolated static func deleteCrashBudgetFile(at url: URL, fileManager: FileManager = .default) -> CrashBudgetResetFileOutcome {
        guard fileManager.fileExists(atPath: url.path) else { return .alreadyAbsent }
        do { try fileManager.removeItem(at: url); return .removed } catch { return .failed(error: error) }
    }
}

enum CrashBudgetResetFileOutcome: CustomStringConvertible {
    case removed, alreadyAbsent
    case failed(error: Error)

    var description: String {
        switch self {
        case .removed: "removed"
        case .alreadyAbsent: "alreadyAbsent"
        case .failed(let error): "failed(\(error))"
        }
    }

    var isSuccess: Bool {
        if case .failed = self { return false }
        return true
    }
}

protocol DaemonRestarter {
    @MainActor func requestRestart() async throws
}

#if os(macOS)
struct SMAppServiceDaemonRestarter: DaemonRestarter {
    let plistName: String
    init(plistName: String = "com.chainworks.forge.daemon.plist") { self.plistName = plistName }

    @MainActor
    func requestRestart() async throws {
        let service = SMAppService.agent(plistName: plistName)
        try? await service.unregister()
        try service.register()
    }
}

#if DEBUG
struct DebugPackagedDaemonRestarter: DaemonRestarter {
    @MainActor func requestRestart() async throws { try await Chainworks_ForgeApp.restartPackagedDaemonAgent() }
}
#endif
#endif

@MainActor
struct CrashBudgetResetCoordinator {
    let appSupportDir: URL
    let fileManager: FileManager
    let restarter: DaemonRestarter?

    static var shared: CrashBudgetResetCoordinator {
        let restarter: DaemonRestarter?
        #if os(macOS)
        #if DEBUG
        restarter = DebugPackagedDaemonRestarter()
        #else
        restarter = SMAppServiceDaemonRestarter()
        #endif
        #else
        restarter = nil
        #endif
        return .init(appSupportDir: CrashBudgetFiles.defaultAppSupportDir(), fileManager: .default, restarter: restarter)
    }

    func performReset() async -> CrashBudgetResetResult {
        let url = CrashBudgetFiles.crashBudgetURL(appSupportDir: appSupportDir)
        let fileOutcome = CrashBudgetFiles.deleteCrashBudgetFile(at: url, fileManager: fileManager)
        var restartError: Error?
        if fileOutcome.isSuccess, let restarter {
            do { try await restarter.requestRestart() } catch { restartError = error }
        }
        return .init(fileOutcome: fileOutcome, restartError: restartError)
    }
}

struct CrashBudgetResetResult {
    let fileOutcome: CrashBudgetResetFileOutcome
    let restartError: Error?

    var isFullySuccessful: Bool { fileOutcome.isSuccess && restartError == nil }

    var summary: String {
        switch (fileOutcome, restartError) {
        case (.removed, nil): "Crash budget cleared and the daemon was asked to restart."
        case (.removed, .some(let err)): "Crash budget cleared, but the daemon restart request failed: \(err)"
        case (.alreadyAbsent, nil): "Crash budget was already clear; no action needed."
        case (.alreadyAbsent, .some(let err)): "Crash budget was already clear; the restart request failed: \(err)"
        case (.failed(let err), _): "Could not clear crash budget: \(err)"
        }
    }
}
