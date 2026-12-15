import Foundation
import Testing
@testable import Chainworks_Forge

struct PackagedBinaryTests {
    private static let binaryName = "chainworks-forge-daemon"

    private static var isReleaseLikeBuild: Bool {
        #if DEBUG
        false
        #else
        true
        #endif
    }

    private func requireBundledDaemonURL(releaseMessage: String, debugMessage: String) throws -> URL? {
        if let url = Bundle.main.url(forAuxiliaryExecutable: Self.binaryName) { return url }
        if Self.isReleaseLikeBuild { Issue.record(Comment(rawValue: releaseMessage)) }
        else { try Test.cancel(Comment(rawValue: debugMessage)) }
        return nil
    }

    @Test func `Bundled daemon binary is present and executable`() throws {
        guard let url = try requireBundledDaemonURL(
            releaseMessage: "\(Self.binaryName) MUST be embedded in Release configurations (P042 AC-9a). Check the Embed Control-Plane Daemon build phase output.",
            debugMessage: "\(Self.binaryName) not embedded in this Debug configuration; run the release build or wire the Embed Control-Plane Daemon build phase"
        ) else { return }
        #expect(FileManager.default.isExecutableFile(atPath: url.path), "bundled daemon must be marked executable: \(url.path)")
        let size = (try FileManager.default.attributesOfItem(atPath: url.path)[.size] as? Int64) ?? 0
        #expect(size > 0, "bundled daemon must be non-empty: \(url.path)")
    }

    @Test func `Bundled daemon binary carries some signature`() throws {
        guard let url = try requireBundledDaemonURL(
            releaseMessage: "\(Self.binaryName) MUST be embedded + signed in Release configurations (P042 AC-9a)",
            debugMessage: "\(Self.binaryName) not embedded in this Debug configuration"
        ) else { return }
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        proc.arguments = ["-dvv", url.path]
        let stderr = Pipe()
        proc.standardOutput = Pipe()
        proc.standardError = stderr
        try proc.run()
        proc.waitUntilExit()
        #expect(proc.terminationStatus == 0, "codesign -dvv must succeed on the embedded daemon")
        let output = String(data: (try? stderr.fileHandleForReading.readToEnd()) ?? Data(), encoding: .utf8) ?? ""
        #expect(output.contains("Signature=") || output.contains("Authority="), "codesign output must mention a signature: \(output)")
    }
}
