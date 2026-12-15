import Combine
import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
struct SupervisorTests {
    @Test func `Classify exit 75 is anomalous pid lock`() {
        #expect(DaemonProcessExit.classify(status: 75, reason: .exit) == .anomalousPidLock)
    }

    @Test func `Classify exit 0 is clean or duplicate healthy`() {
        #expect(DaemonProcessExit.classify(status: 0, reason: .exit) == .cleanExit(code: 0))
    }

    @Test func `Classify non zero exit is unknown failure`() {
        #expect(DaemonProcessExit.classify(status: 1, reason: .exit) == .unknownFailure(code: 1))
    }

    @Test func `Classify uncaught signal is signalled`() {
        #expect(DaemonProcessExit.classify(status: 9, reason: .uncaughtSignal) == .signalled(signal: 9))
    }

    @Test func `Supervisor records exit and publishes anomalous pid lock`() async {
        let supervisor = DaemonProcessSupervisor()
        var seenAnomalous = 0
        let cancellable = supervisor.anomalousPidLockPublisher.sink { _ in seenAnomalous += 1 }
        defer { cancellable.cancel() }

        supervisor.record(.cleanExit(code: 0))
        #expect(supervisor.lastExit == .cleanExit(code: 0))
        #expect(seenAnomalous == 0)

        supervisor.record(.anomalousPidLock)
        #expect(supervisor.lastExit == .anomalousPidLock)
        #expect(seenAnomalous == 1)

        supervisor.record(.anomalousPidLock)
        #expect(seenAnomalous == 2)
    }

    @Test func `Supervisor records raw status through classifier`() {
        let supervisor = DaemonProcessSupervisor()
        supervisor.record(status: 75, reason: .exit)
        #expect(supervisor.lastExit == .anomalousPidLock)
    }

    @Test func `App surfaces pid lock dialog on exit 75 before ready`() async {
        let supervisor = DaemonProcessSupervisor()
        var receivedDialogSignals = 0
        let cancellable = supervisor.anomalousPidLockPublisher.sink { _ in receivedDialogSignals += 1 }
        defer { cancellable.cancel() }

        supervisor.record(status: 75, reason: .exit)
        #expect(receivedDialogSignals == 1, "UI must receive exactly one dialog signal per exit-75 event")
        #expect(supervisor.lastExit == .anomalousPidLock, "lastExit must expose the typed anomalous-pid-lock classification")
    }

    @Test func `Is abnormal classifies per 6 2 rule`() {
        #expect(!DaemonProcessExit.cleanExit(code: 0).isAbnormal)
        #expect(!DaemonProcessExit.duplicateHealthy.isAbnormal)
        #expect(DaemonProcessExit.anomalousPidLock.isAbnormal)
        #expect(DaemonProcessExit.unknownFailure(code: 1).isAbnormal)
        #expect(DaemonProcessExit.signalled(signal: 9).isAbnormal)
    }

    @Test func `Abnormal exit increments crash budget file`() throws {
        try withTemporaryDirectory(prefix: "supervisorCrashBudgetTests") { dir in
            let budget = CrashBudgetFiles.crashBudgetURL(appSupportDir: dir)
            var fakeNow: UInt64 = 1_000_000
            let supervisor = DaemonProcessSupervisor(crashBudgetURL: budget, nowSecondsProvider: { fakeNow })

            supervisor.record(.unknownFailure(code: 1))
            var decoded = try readBudget(budget)
            #expect(decoded.first_crash_at == 1_000_000)
            #expect(decoded.crash_count == 1)

            fakeNow = 1_000_030
            supervisor.record(.anomalousPidLock)
            decoded = try readBudget(budget)
            #expect(decoded.first_crash_at == 1_000_000)
            #expect(decoded.crash_count == 2)
        }
    }

    @Test func `Abnormal exit after window opens new window`() throws {
        try withTemporaryDirectory(prefix: "supervisorCrashBudgetTests") { dir in
            let budget = CrashBudgetFiles.crashBudgetURL(appSupportDir: dir)
            var fakeNow: UInt64 = 1_000_000
            let supervisor = DaemonProcessSupervisor(crashBudgetURL: budget, nowSecondsProvider: { fakeNow })

            supervisor.record(.unknownFailure(code: 1))
            fakeNow += 61
            supervisor.record(.signalled(signal: 9))
            let decoded = try readBudget(budget)
            #expect(decoded.first_crash_at == 1_000_061)
            #expect(decoded.crash_count == 1, "window expiry must reset the counter to 1 per §6.2")
        }
    }

    @Test func `Clean exit does not touch crash budget file`() throws {
        try withTemporaryDirectory(prefix: "supervisorCrashBudgetTests") { dir in
            let budget = CrashBudgetFiles.crashBudgetURL(appSupportDir: dir)
            let supervisor = DaemonProcessSupervisor(crashBudgetURL: budget, nowSecondsProvider: { 1_000_000 })
            supervisor.record(.cleanExit(code: 0))
            #expect(!FileManager.default.fileExists(atPath: budget.path))
            supervisor.record(.duplicateHealthy)
            #expect(!FileManager.default.fileExists(atPath: budget.path))
        }
    }

    private func readBudget(_ url: URL) throws -> CrashBudgetFile {
        try JSONDecoder().decode(CrashBudgetFile.self, from: try Data(contentsOf: url))
    }
}
