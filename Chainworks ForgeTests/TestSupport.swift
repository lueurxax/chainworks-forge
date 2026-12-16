import Foundation
import Testing

func testRepositoryRootURL(file: StaticString = #filePath) -> URL {
    URL(fileURLWithPath: "\(file)", isDirectory: false).deletingLastPathComponent().deletingLastPathComponent()
}

private func makeTempDirectory(prefix: String) throws -> URL {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("\(prefix)-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    return dir
}

func withTemporaryDirectory(prefix: String = "cw-test", _ body: (URL) throws -> Void) throws {
    let dir = try makeTempDirectory(prefix: prefix)
    defer { try? FileManager.default.removeItem(at: dir) }
    try body(dir)
}

func withTemporaryDirectory(prefix: String = "cw-test", _ body: (URL) async throws -> Void) async throws {
    let dir = try makeTempDirectory(prefix: prefix)
    defer { try? FileManager.default.removeItem(at: dir) }
    try await body(dir)
}

func withTemporaryUserDefaults(prefix: String, _ body: (UserDefaults) throws -> Void) throws {
    let suiteName = "\(prefix)-\(UUID().uuidString)"
    let defaults = try #require(UserDefaults(suiteName: suiteName))
    defer { defaults.removePersistentDomain(forName: suiteName) }
    try body(defaults)
}

func writeFile(_ text: String, at url: URL) throws {
    try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
    try Data(text.utf8).write(to: url)
}

func runProcess(
    _ executable: String, _ arguments: [String], cwd: URL? = nil,
    env: [String: String]? = nil, captureStderrOnly: Bool = false
) throws -> (exitCode: Int32, output: String) {
    let proc = Process(), pipe = Pipe()
    proc.executableURL = URL(fileURLWithPath: executable)
    proc.arguments = arguments
    if let cwd { proc.currentDirectoryURL = cwd }
    if let env { proc.environment = env }
    proc.standardOutput = captureStderrOnly ? FileHandle.nullDevice : pipe
    proc.standardError = pipe
    try proc.run()
    let data = (try? pipe.fileHandleForReading.readToEnd()) ?? Data()
    proc.waitUntilExit()
    return (proc.terminationStatus, String(data: data, encoding: .utf8) ?? "")
}

func decodeJSON<T: Decodable>(_ type: T.Type, _ json: String, decoder: JSONDecoder = JSONDecoder()) throws -> T {
    try decoder.decode(type, from: Data(json.utf8))
}

func jsonDict(_ data: Data) throws -> [String: Any] {
    try #require(JSONSerialization.jsonObject(with: data) as? [String: Any])
}

final class LockedBox<Value>: @unchecked Sendable {
    private let lock = NSLock()
    private var storage: Value
    init(_ initial: Value) { self.storage = initial }
    var value: Value { lock.withLock { storage } }
    @discardableResult func withLock<R>(_ body: (inout Value) -> R) -> R { lock.withLock { body(&storage) } }
}
