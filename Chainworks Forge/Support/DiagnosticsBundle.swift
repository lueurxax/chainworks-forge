// P042 §9.4 / §9.5 file-system-only diagnostics bundle exporter.
import Foundation

nonisolated struct DiagnosticsExportResult: Equatable, Sendable {
    var bundleURL: URL
    var sizeBytes: Int64
    var hasStatusSnapshot: Bool
    var hasBuildSha: Bool
    var hasDaemonLog: Bool
    var hasPortFile: Bool
    var hasCrashBudget: Bool
    var hasPrincipalsRedacted: Bool
    var hasStorageHealth: Bool
    var hasEvidenceSpoolSummary: Bool
    var hasSystemInfo: Bool
    var buildShaReported: String

    fileprivate var hasAnyComponent: Bool {
        hasStatusSnapshot || hasBuildSha || hasDaemonLog || hasPortFile || hasCrashBudget
            || hasPrincipalsRedacted || hasStorageHealth || hasEvidenceSpoolSummary || hasSystemInfo
    }
}

nonisolated enum DiagnosticsBundleError: Error, CustomStringConvertible {
    case stagingFailed(Error)
    case zipFailed(status: Int32, stderr: String)
    case noComponentsFound

    var description: String {
        switch self {
        case .stagingFailed(let e): return "diagnostics staging failed: \(e)"
        case .zipFailed(let status, let stderr): return "zip exited \(status): \(stderr)"
        case .noComponentsFound: return "diagnostics bundle has no components — daemon paths and status snapshot were all missing"
        }
    }
}

nonisolated struct DiagnosticsBundleInputs {
    var status: DaemonStatus?
    var appSupportDirectory: URL
    var logsDirectory: URL
    var principalsPath: URL
    var storageHealthSnapshotData: Data?
    var evidenceSpoolSummaryData: Data?
    var systemInfoProducer: () -> String

    nonisolated static func defaults(status: DaemonStatus?) -> DiagnosticsBundleInputs {
        let home = FileManager.default.homeDirectoryForCurrentUser
        return DiagnosticsBundleInputs(
            status: status,
            appSupportDirectory: DaemonPortFile.appSupportDirectory(),
            logsDirectory: home.appendingPathComponent("Library", isDirectory: true)
                .appendingPathComponent("Logs", isDirectory: true)
                .appendingPathComponent("Chainworks Forge", isDirectory: true),
            principalsPath: home.appendingPathComponent(".chainworks", isDirectory: true)
                .appendingPathComponent("auth", isDirectory: true)
                .appendingPathComponent("principals.json", isDirectory: false),
            storageHealthSnapshotData: nil,
            evidenceSpoolSummaryData: nil,
            systemInfoProducer: DiagnosticsBundleBuilder.defaultSystemInfo
        )
    }
}

nonisolated struct DiagnosticsBundleBuilder {
    static func export(inputs: DiagnosticsBundleInputs, to destination: URL, exportedAt: Date = Date()) throws -> DiagnosticsExportResult {
        let fm = FileManager.default
        let staging = fm.temporaryDirectory.appendingPathComponent("chainworks-diagnostics-\(UUID().uuidString)", isDirectory: true)
        do { try fm.createDirectory(at: staging, withIntermediateDirectories: true) }
        catch { throw DiagnosticsBundleError.stagingFailed(error) }
        defer { try? fm.removeItem(at: staging) }

        var result = DiagnosticsExportResult(
            bundleURL: destination, sizeBytes: 0, hasStatusSnapshot: false, hasBuildSha: false,
            hasDaemonLog: false, hasPortFile: false, hasCrashBudget: false, hasPrincipalsRedacted: false,
            hasStorageHealth: false, hasEvidenceSpoolSummary: false, hasSystemInfo: false, buildShaReported: "unknown"
        )

        if let status = inputs.status {
            let enc = JSONEncoder()
            enc.outputFormatting = [.prettyPrinted, .sortedKeys]
            enc.dateEncodingStrategy = .iso8601
            try enc.encode(status).write(to: staging.appendingPathComponent("status.json"))
            result.hasStatusSnapshot = true
        }

        let buildShaURL = inputs.appSupportDirectory.appendingPathComponent("build-sha.txt", isDirectory: false)
        if fm.fileExists(atPath: buildShaURL.path) {
            let sha = (try? String(contentsOf: buildShaURL, encoding: .utf8))?.trimmingCharacters(in: .whitespacesAndNewlines)
            let canonical = sha?.isEmpty == false ? sha! : "unknown"
            try Data(canonical.utf8).write(to: staging.appendingPathComponent("build_sha.txt"))
            result.hasBuildSha = true
            result.buildShaReported = canonical
        } else {
            try Data("unknown".utf8).write(to: staging.appendingPathComponent("build_sha.txt"))
        }

        let portURL = inputs.appSupportDirectory.appendingPathComponent("daemon.port")
        if fm.fileExists(atPath: portURL.path) {
            try fm.copyItem(at: portURL, to: staging.appendingPathComponent("daemon.port"))
            result.hasPortFile = true
        }
        let crashURL = inputs.appSupportDirectory.appendingPathComponent("crash-budget.json")
        if fm.fileExists(atPath: crashURL.path) {
            try fm.copyItem(at: crashURL, to: staging.appendingPathComponent("crash-budget.json"))
            result.hasCrashBudget = true
        }

        if let log = mostRecentLog(in: inputs.logsDirectory) {
            try gzipFile(from: log, to: staging.appendingPathComponent("daemon.log.gz", isDirectory: false))
            result.hasDaemonLog = true
        }

        if fm.fileExists(atPath: inputs.principalsPath.path), let data = try? Data(contentsOf: inputs.principalsPath) {
            try redactPrincipals(from: data).write(to: staging.appendingPathComponent("principals.redacted.json"))
            result.hasPrincipalsRedacted = true
        }

        let systemInfo = inputs.systemInfoProducer()
        if !systemInfo.isEmpty, let data = systemInfo.data(using: .utf8) {
            try data.write(to: staging.appendingPathComponent("system_info.txt"))
            result.hasSystemInfo = true
        }

        if let data = inputs.storageHealthSnapshotData, !data.isEmpty {
            try data.write(to: staging.appendingPathComponent("storage_health.json"))
            result.hasStorageHealth = true
        }
        if let data = inputs.evidenceSpoolSummaryData, !data.isEmpty {
            try data.write(to: staging.appendingPathComponent("evidence_spool_summary.json"))
            result.hasEvidenceSpoolSummary = true
        }

        let manifest: [String: Any] = [
            "exported_at": ISO8601DateFormatter().string(from: exportedAt),
            "app_version": Bundle.main.infoDictionary?["CFBundleShortVersionString"] ?? "dev",
            "build_sha": result.buildShaReported,
            "components": [
                "status_snapshot": result.hasStatusSnapshot, "build_sha": result.hasBuildSha,
                "daemon_log": result.hasDaemonLog, "port_file": result.hasPortFile,
                "crash_budget": result.hasCrashBudget, "principals_redacted": result.hasPrincipalsRedacted,
                "storage_health": result.hasStorageHealth, "evidence_spool_summary": result.hasEvidenceSpoolSummary,
                "system_info": result.hasSystemInfo,
            ],
        ]
        try JSONSerialization.data(withJSONObject: manifest, options: [.prettyPrinted, .sortedKeys])
            .write(to: staging.appendingPathComponent("manifest.json"))

        guard result.hasAnyComponent else { throw DiagnosticsBundleError.noComponentsFound }
        try runZip(staging: staging, output: destination)
        result.sizeBytes = (try? fm.attributesOfItem(atPath: destination.path)[.size] as? Int64) ?? 0
        return result
    }

    static func defaultSystemInfo() -> String {
        let pi = ProcessInfo.processInfo, osv = pi.operatingSystemVersion
        return """
        system_info.txt
        os: macOS \(osv.majorVersion).\(osv.minorVersion).\(osv.patchVersion)
        app: \(Bundle.main.bundleIdentifier ?? "unknown") \(Bundle.main.infoDictionary?["CFBundleShortVersionString"] ?? "dev")
        locale: \(Locale.current.identifier)
        processor_count: \(pi.activeProcessorCount)
        memory_mb: \(pi.physicalMemory / 1024 / 1024)
        """
    }

    static func redactPrincipals(from data: Data) -> Data {
        guard var root = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              var principals = root["principals"] as? [[String: Any]]
        else {
            return (try? JSONSerialization.data(withJSONObject: ["error": "principals file unparseable; not included raw"], options: [.prettyPrinted, .sortedKeys])) ?? Data()
        }
        for i in principals.indices where principals[i]["token"] != nil {
            principals[i]["token"] = "[REDACTED]"
        }
        root["principals"] = principals
        return (try? JSONSerialization.data(withJSONObject: root, options: [.prettyPrinted, .sortedKeys])) ?? Data()
    }

    static func gzipFile(from source: URL, to destination: URL) throws {
        let tempInput = destination.deletingPathExtension()
        try FileManager.default.copyItem(at: source, to: tempInput)
        try runSubprocess(executable: "/usr/bin/gzip", arguments: ["-f", tempInput.path], currentDirectory: nil, stderrPrefix: "gzip: ", launchError: DiagnosticsBundleError.stagingFailed)
    }

    private static func mostRecentLog(in dir: URL) -> URL? {
        (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil))?
            .filter { $0.lastPathComponent.hasPrefix("daemon.log") }
            .sorted { $0.lastPathComponent > $1.lastPathComponent }.first
    }

    private static func runZip(staging: URL, output: URL) throws {
        try runSubprocess(executable: "/usr/bin/zip", arguments: ["-r", output.path, "."], currentDirectory: staging, stderrPrefix: "") {
            DiagnosticsBundleError.zipFailed(status: -1, stderr: "\($0)")
        }
    }

    private static func runSubprocess(
        executable: String, arguments: [String], currentDirectory: URL?, stderrPrefix: String,
        launchError: (Error) -> DiagnosticsBundleError
    ) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.currentDirectoryURL = currentDirectory
        let stderr = Pipe()
        process.standardError = stderr
        do { try process.run() } catch { throw launchError(error) }
        process.waitUntilExit()
        if process.terminationStatus != 0 {
            let errStr = (try? stderr.fileHandleForReading.readToEnd()).flatMap { String(data: $0, encoding: .utf8) } ?? ""
            throw DiagnosticsBundleError.zipFailed(status: process.terminationStatus, stderr: "\(stderrPrefix)\(errStr)")
        }
    }
}
