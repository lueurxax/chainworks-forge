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
        #expect(((try FileManager.default.attributesOfItem(atPath: url.path)[.size] as? Int64) ?? 0) > 0, "bundled daemon must be non-empty: \(url.path)")
    }

    @Test func `Bundled daemon binary carries some signature`() throws {
        guard let url = try requireBundledDaemonURL(
            releaseMessage: "\(Self.binaryName) MUST be embedded + signed in Release configurations (P042 AC-9a)",
            debugMessage: "\(Self.binaryName) not embedded in this Debug configuration"
        ) else { return }
        let r = try runProcess("/usr/bin/codesign", ["-dvv", url.path], captureStderrOnly: true)
        #expect(r.exitCode == 0, "codesign -dvv must succeed on the embedded daemon")
        #expect(r.output.contains("Signature=") || r.output.contains("Authority="), "codesign output must mention a signature: \(r.output)")
    }
}
