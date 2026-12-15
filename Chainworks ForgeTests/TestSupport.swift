import Foundation
import Testing

/// Repository root resolved from this source file's path (two levels up from
/// `Chainworks ForgeTests/`). Model-free helper used by the surviving live tests.
func testRepositoryRootURL(file: StaticString = #filePath) -> URL {
    URL(fileURLWithPath: "\(file)", isDirectory: false)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
}

func withTemporaryDirectory(
    prefix: String = "cw-test",
    _ body: (URL) throws -> Void
) throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("\(prefix)-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    try body(dir)
}

func withTemporaryDirectory(
    prefix: String = "cw-test",
    _ body: (URL) async throws -> Void
) async throws {
    let dir = FileManager.default.temporaryDirectory
        .appendingPathComponent("\(prefix)-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: dir) }
    try await body(dir)
}

func withTemporaryUserDefaults(
    prefix: String,
    _ body: (UserDefaults) throws -> Void
) throws {
    let suiteName = "\(prefix)-\(UUID().uuidString)"
    let defaults = try #require(UserDefaults(suiteName: suiteName))
    defer { defaults.removePersistentDomain(forName: suiteName) }
    try body(defaults)
}

func decodeJSON<T: Decodable>(
    _ type: T.Type,
    _ json: String,
    decoder: JSONDecoder = JSONDecoder()
) throws -> T {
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

    @discardableResult
    func withLock<R>(_ body: (inout Value) -> R) -> R {
        lock.withLock { body(&storage) }
    }
}
