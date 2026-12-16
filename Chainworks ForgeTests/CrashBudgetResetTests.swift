import Foundation
import Testing
@testable import Chainworks_Forge

struct CrashBudgetResetTests {
    @Test func `Delete crash budget file removes file when present`() throws {
        try withTemporaryDirectory(prefix: "crashBudgetResetTests") { tmp in
            let url = CrashBudgetFiles.crashBudgetURL(appSupportDir: tmp)
            try Data("{}".utf8).write(to: url)
            #expect(FileManager.default.fileExists(atPath: url.path))
            let outcome = CrashBudgetFiles.deleteCrashBudgetFile(at: url)
            if case .removed = outcome {} else { Issue.record("expected .removed, got \(outcome)") }
            #expect(!FileManager.default.fileExists(atPath: url.path))
        }
    }

    @Test func `Delete crash budget file reports already absent when missing`() throws {
        try withTemporaryDirectory(prefix: "crashBudgetResetTests") { tmp in
            let url = CrashBudgetFiles.crashBudgetURL(appSupportDir: tmp)
            #expect(!FileManager.default.fileExists(atPath: url.path))
            let outcome = CrashBudgetFiles.deleteCrashBudgetFile(at: url)
            if case .alreadyAbsent = outcome {} else { Issue.record("expected .alreadyAbsent, got \(outcome)") }
        }
    }

    @MainActor
    @Test func `Perform reset deletes file and requests single restart`() async throws {
        try await withTemporaryDirectory(prefix: "crashBudgetResetTests") { tmp in
            let url = CrashBudgetFiles.crashBudgetURL(appSupportDir: tmp)
            try Data(#"{"crash_count":5}"#.utf8).write(to: url)
            let restarter = StubRestarter()
            let result = await CrashBudgetResetCoordinator(appSupportDir: tmp, fileManager: .default, restarter: restarter).performReset()
            #expect(result.isFullySuccessful && restarter.restartCount == 1 && !FileManager.default.fileExists(atPath: url.path))
        }
    }

    @MainActor
    @Test func `Perform reset noop when already absent still requests restart`() async throws {
        try await withTemporaryDirectory(prefix: "crashBudgetResetTests") { tmp in
            let restarter = StubRestarter()
            let result = await CrashBudgetResetCoordinator(appSupportDir: tmp, fileManager: .default, restarter: restarter).performReset()
            #expect(result.isFullySuccessful && restarter.restartCount == 1)
            if case .alreadyAbsent = result.fileOutcome {} else { Issue.record("expected .alreadyAbsent, got \(result.fileOutcome)") }
        }
    }

    @MainActor
    @Test func `Perform reset reports restart error while still deleting file`() async throws {
        try await withTemporaryDirectory(prefix: "crashBudgetResetTests") { tmp in
            let url = CrashBudgetFiles.crashBudgetURL(appSupportDir: tmp)
            try Data("{}".utf8).write(to: url)
            struct RestartFailure: Error {}
            let result = await CrashBudgetResetCoordinator(appSupportDir: tmp, fileManager: .default, restarter: StubRestarter(error: RestartFailure())).performReset()
            #expect(result.restartError != nil && !result.isFullySuccessful && !FileManager.default.fileExists(atPath: url.path) && result.summary.contains("restart request failed"))
        }
    }
}

@MainActor
private final class StubRestarter: DaemonRestarter {
    let error: Error?
    var restartCount = 0
    init(error: Error? = nil) { self.error = error }
    func requestRestart() async throws { if let error { throw error }; restartCount += 1 }
}
