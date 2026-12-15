import Combine
import Foundation

enum DaemonProcessExit: Equatable, Sendable {
    case cleanExit(code: Int32)
    case duplicateHealthy
    case anomalousPidLock
    case unknownFailure(code: Int32)
    case signalled(signal: Int32)

    static func classify(status: Int32, reason: Process.TerminationReason) -> DaemonProcessExit {
        if case .uncaughtSignal = reason { return .signalled(signal: status) }
        switch status {
        case 0: return .cleanExit(code: 0)
        case 75: return .anomalousPidLock
        default: return .unknownFailure(code: status)
        }
    }

    var isAbnormal: Bool {
        switch self {
        case .cleanExit, .duplicateHealthy: false
        case .anomalousPidLock, .unknownFailure, .signalled: true
        }
    }
}

@MainActor
final class DaemonProcessSupervisor: ObservableObject {
    static let shared = DaemonProcessSupervisor()

    @Published private(set) var lastExit: DaemonProcessExit?
    let anomalousPidLockPublisher = PassthroughSubject<Void, Never>()

    private let crashBudgetURL: URL
    private let nowSecondsProvider: () -> UInt64

    init(
        crashBudgetURL: URL = CrashBudgetFiles.crashBudgetURL(appSupportDir: CrashBudgetFiles.defaultAppSupportDir()),
        nowSecondsProvider: @escaping () -> UInt64 = { UInt64(Date().timeIntervalSince1970) }
    ) {
        self.crashBudgetURL = crashBudgetURL
        self.nowSecondsProvider = nowSecondsProvider
    }

    func record(_ exit: DaemonProcessExit) {
        lastExit = exit
        if case .anomalousPidLock = exit { anomalousPidLockPublisher.send(()) }
        if exit.isAbnormal { CrashBudgetRecorder.recordAbnormalExit(at: crashBudgetURL, now: nowSecondsProvider()) }
    }

    func record(status: Int32, reason: Process.TerminationReason) {
        record(DaemonProcessExit.classify(status: status, reason: reason))
    }
}

struct CrashBudgetFile: Codable, Equatable {
    var first_crash_at: UInt64
    var crash_count: UInt32
    static let empty = CrashBudgetFile(first_crash_at: 0, crash_count: 0)
}

enum CrashBudgetRecorder {
    static let windowSeconds: UInt64 = 60

    static func recordAbnormalExit(at url: URL, now: UInt64) {
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        var file = readOrDefault(at: url)
        if file.crash_count == 0 || now &- file.first_crash_at > windowSeconds {
            file.first_crash_at = now
            file.crash_count = 1
        } else if file.crash_count < UInt32.max {
            file.crash_count += 1
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys]
        if let data = try? encoder.encode(file) { try? data.write(to: url, options: .atomic) }
    }

    static func readOrDefault(at url: URL) -> CrashBudgetFile {
        guard let data = try? Data(contentsOf: url),
              let decoded = try? JSONDecoder().decode(CrashBudgetFile.self, from: data)
        else { return .empty }
        return decoded
    }
}
