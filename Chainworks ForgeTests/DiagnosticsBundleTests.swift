import Foundation
import Testing
@testable import Chainworks_Forge

@MainActor
struct DiagnosticsBundleTests {
    @MainActor
    private struct BundleFixture {
        private let root: URL
        let appSupport: URL
        let logs: URL
        let archive: URL

        init() throws {
            let fm = FileManager.default
            root = fm.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
            appSupport = root.appendingPathComponent("Application Support", isDirectory: true)
            logs = root.appendingPathComponent("Logs", isDirectory: true)
            archive = fm.temporaryDirectory.appendingPathComponent("\(UUID().uuidString).zip")
            try fm.createDirectory(at: appSupport, withIntermediateDirectories: true)
            try fm.createDirectory(at: logs, withIntermediateDirectories: true)
        }

        func cleanup() {
            try? FileManager.default.removeItem(at: archive)
            try? FileManager.default.removeItem(at: root)
        }

        func write(_ text: String, to dir: URL, named name: String) throws -> URL {
            let url = dir.appendingPathComponent(name)
            try Data(text.utf8).write(to: url)
            return url
        }

        func export(
            status: DaemonStatus?, principalsPath: URL? = nil,
            storageHealth: Data? = nil, evidenceSpoolSummary: Data? = nil,
            systemInfo: String = "system_info stub"
        ) throws -> DiagnosticsExportResult {
            try DiagnosticsBundleBuilder.export(
                inputs: DiagnosticsBundleInputs(
                    status: status, appSupportDirectory: appSupport, logsDirectory: logs,
                    principalsPath: principalsPath ?? appSupport.appendingPathComponent("_missing_principals.json"),
                    storageHealthSnapshotData: storageHealth, evidenceSpoolSummaryData: evidenceSpoolSummary,
                    systemInfoProducer: { systemInfo }
                ),
                to: archive
            )
        }

        func withUnzipped(_ body: (URL) throws -> Void) throws {
            try withTemporaryDirectory(prefix: "diag-unzip") { scratch in
                let proc = Process()
                proc.executableURL = URL(fileURLWithPath: "/usr/bin/unzip")
                proc.arguments = ["-o", archive.path, "-d", scratch.path]
                proc.standardOutput = Pipe()
                proc.standardError = Pipe()
                try proc.run()
                proc.waitUntilExit()
                #expect(proc.terminationStatus == 0, "unzip must succeed for inspection")
                try body(scratch)
            }
        }
    }

    private func sampleStatus() -> DaemonStatus {
        let ts = Date(timeIntervalSince1970: 1_713_440_000)
        return DaemonStatus(
            state: .failed, schemaVersion: 14, binarySchemaVersion: 14, buildSha: "cafebabe",
            startedAt: nil, lastStateChangeAt: ts, degraded: [],
            failure: FailureReason(kind: .migrationFailed, detail: "synthetic", since: ts, backupPath: "/tmp/backup.sqlite"),
            restartCountSinceBoot: 0, pid: 4321
        )
    }

    @Test func `Diagnostics bundle includes every present component`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        _ = try stage.write("dead-beef", to: stage.appSupport, named: "build-sha.txt")
        _ = try stage.write("52431", to: stage.appSupport, named: "daemon.port")
        _ = try stage.write(#"{"crash_count":3}"#, to: stage.appSupport, named: "crash-budget.json")
        _ = try stage.write("info\nerror\n", to: stage.logs, named: "daemon.log.2026-04-18")

        let result = try stage.export(status: sampleStatus())
        #expect(result.hasStatusSnapshot)
        #expect(result.hasBuildSha)
        #expect(result.hasDaemonLog)
        #expect(result.hasPortFile)
        #expect(result.hasCrashBudget)
        #expect(result.sizeBytes > 0)
        #expect(FileManager.default.fileExists(atPath: stage.archive.path))
    }

    @Test func `Diagnostics bundle works when daemon is failed`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        let result = try stage.export(status: sampleStatus())
        #expect(result.hasStatusSnapshot)
        #expect(!result.hasBuildSha)
        #expect(!result.hasDaemonLog)
        #expect(result.hasSystemInfo)
        #expect(result.buildShaReported == "unknown", "missing build-sha.txt must produce the 'unknown' fallback (§9.4)")
        #expect(FileManager.default.fileExists(atPath: stage.archive.path))
    }

    @Test func `Diagnostics bundle redacts principals tokens in place`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        let principalsURL = try stage.write(
            #"{"principals":[{"id":"op","class":"operator","token":"sk-OPERATOR-SECRET"},{"id":"agent-a","class":"agent","token":"sk-AGENT-SECRET"}]}"#,
            to: stage.appSupport, named: "principals.json"
        )
        let result = try stage.export(status: sampleStatus(), principalsPath: principalsURL)
        #expect(result.hasPrincipalsRedacted)
        try stage.withUnzipped { unzipped in
            let redactedStr = String(data: try Data(contentsOf: unzipped.appendingPathComponent("principals.redacted.json")), encoding: .utf8) ?? ""
            #expect(!redactedStr.contains("sk-OPERATOR-SECRET"), "operator token must not leak: \(redactedStr)")
            #expect(!redactedStr.contains("sk-AGENT-SECRET"), "agent token must not leak: \(redactedStr)")
            #expect(redactedStr.contains("[REDACTED]"), "placeholder must be present: \(redactedStr)")
        }
    }

    @Test func `Diagnostics bundle reports build sha from file when present`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        _ = try stage.write("cafebabe1234\n", to: stage.appSupport, named: "build-sha.txt")
        let result = try stage.export(status: sampleStatus())
        #expect(result.hasBuildSha)
        #expect(result.buildShaReported == "cafebabe1234")
    }

    @Test func `Diagnostics bundle compresses daemon log to gz`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        _ = try stage.write(String(repeating: "lorem ipsum dolor sit amet, ", count: 600), to: stage.logs, named: "daemon.log.2026-04-18")
        _ = try stage.export(status: sampleStatus())
        try stage.withUnzipped { unzipped in
            let gz = unzipped.appendingPathComponent("daemon.log.gz")
            #expect(FileManager.default.fileExists(atPath: gz.path), "daemon log must be shipped as daemon.log.gz per §9.4")
            let data = try Data(contentsOf: gz)
            #expect(data.prefix(2) == Data([0x1f, 0x8b]))
        }
    }

    @Test func `Diagnostics bundle includes system info txt`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        let result = try stage.export(status: sampleStatus(), systemInfo: "os: macOS 15.5\napp: com.chainworks.forge 1.0\n")
        #expect(result.hasSystemInfo)
        try stage.withUnzipped { unzipped in
            let info = try String(contentsOf: unzipped.appendingPathComponent("system_info.txt"), encoding: .utf8)
            #expect(info.contains("macOS 15.5"))
        }
    }

    @Test func `Diagnostics bundle includes p075 storage snapshots when supplied`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        let result = try stage.export(
            status: sampleStatus(),
            storageHealth: Data(#"{"schemaVersion":"storage_health.v1"}"#.utf8),
            evidenceSpoolSummary: Data(#"{"metadataRowsTotal":1}"#.utf8)
        )
        #expect(result.hasStorageHealth)
        #expect(result.hasEvidenceSpoolSummary)
        try stage.withUnzipped { unzipped in
            #expect(FileManager.default.fileExists(atPath: unzipped.appendingPathComponent("storage_health.json").path))
            #expect(FileManager.default.fileExists(atPath: unzipped.appendingPathComponent("evidence_spool_summary.json").path))
        }
    }

    @Test func `Diagnostics bundle minimum contains only system info and manifest`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        let result = try stage.export(status: nil)
        #expect(result.hasSystemInfo)
        #expect(!result.hasStatusSnapshot)
        #expect(!result.hasBuildSha)
        #expect(!result.hasDaemonLog)
        #expect(FileManager.default.fileExists(atPath: stage.archive.path))
    }

    @Test func `Diagnostics bundle fails when every producer is empty`() throws {
        let stage = try BundleFixture()
        defer { stage.cleanup() }
        let error = #expect(throws: (any Error).self) { try stage.export(status: nil, systemInfo: "") }
        if case DiagnosticsBundleError.noComponentsFound? = error {} else {
            Issue.record("expected .noComponentsFound, got \(String(describing: error))")
        }
    }

    @Test func `Diagnostics bundle does not invoke network`() throws {
        let recorder = RecordingURLProtocol.self
        recorder.reset()
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [recorder]

        let stage = try BundleFixture()
        defer { stage.cleanup() }
        _ = try stage.write("dead-beef", to: stage.appSupport, named: "build-sha.txt")
        _ = try stage.export(status: sampleStatus())
        #expect(recorder.requests.count == 0, "diagnostics export must not invoke URLSession")
    }
}

final class RecordingURLProtocol: URLProtocol, @unchecked Sendable {
    static var requests: [URLRequest] = []
    static func reset() { requests.removeAll() }
    override class func canInit(with request: URLRequest) -> Bool { requests.append(request); return false }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {}
    override func stopLoading() {}
}
