import Foundation
import Testing
@testable import Chainworks_Forge

@Suite("ProcessSupport", .tags(.fast))
@MainActor
struct ProcessSupportTests {
    @Test("Executable discovery searches fallback directories outside inherited PATH")
    func resolveExecutableFindsBinaryInAdditionalSearchDirectory() throws {
        try withTemporaryDirectory(prefix: "proc-support") { dir in
            let url = dir.appendingPathComponent("fake-acp")
            try writeFile("#!/bin/sh\nexit 0\n", at: url)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
            #expect(ProcessSupport.resolveExecutable("fake-acp", basePath: "", additionalSearchDirectories: [dir.path]) == url.path)
        }
    }
}
