import CryptoKit
import Foundation
import Observation

nonisolated struct P117HumanFileMetadata: Decodable, Equatable, Identifiable, Sendable {
    let versionID: String
    let title: String
    let publishedAt: String
    let approvalID: String?
    let mimeType: String
    let sha256: String
    let byteLength: Int64

    var id: String { versionID }

    private enum CodingKeys: String, CodingKey {
        case versionID = "versionId"
        case title, publishedAt
        case approvalID = "approvalId"
        case mimeType, sha256, byteLength
    }
}

nonisolated struct P117HumanFileComponent: Decodable, Equatable, Identifiable, Sendable {
    let componentID: String
    let title: String
    let mimeType: String
    let sha256: String
    let byteLength: Int64
    let streamURL: String

    var id: String { componentID }

    private enum CodingKeys: String, CodingKey {
        case componentID = "componentId"
        case title, mimeType, sha256, byteLength
        case streamURL = "streamUrl"
    }
}

nonisolated struct P117HumanFile: Decodable, Equatable, Sendable {
    let metadata: P117HumanFileMetadata
    let contentText: String?
    let components: [P117HumanFileComponent]

    private enum CodingKeys: String, CodingKey {
        case contentText, components
    }

    init(from decoder: Decoder) throws {
        let fields = try decoder.container(keyedBy: CodingKeys.self)
        metadata = try P117HumanFileMetadata(from: decoder)
        contentText = try fields.decodeIfPresent(String.self, forKey: .contentText)
        components = try fields.decode([P117HumanFileComponent].self, forKey: .components)
    }
}

nonisolated enum P117HumanFileReference: Hashable, Identifiable, Sendable {
    case publication(String)
    case approval(String)

    var id: Self { self }

    var versionID: String {
        switch self {
        case .publication(let id), .approval(let id): id
        }
    }

    static func approvalLink(_ url: URL) -> Self? {
        let components = url.pathComponents
        guard url.scheme == "chainworks", url.host == "approvals", components.count == 2,
              components[1] != "inbox", isPathIdentifier(components[1]) else {
            return nil
        }
        return .approval(components[1])
    }

    fileprivate static func isPathIdentifier(_ value: String) -> Bool {
        !value.isEmpty && value.utf8.allSatisfy { byte in
            (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
                || byte == 45 || byte == 95
        }
    }
}

nonisolated enum P117HumanReadResult<Value: Equatable & Sendable>: Equatable, Sendable {
    case value(Value)
    case unavailable
    case failed

    static func failure(for error: Error) -> Self {
        switch error as? P031GraphQLReadBoundaryError {
        case .httpFailure(let status, _) where [401, 403, 404].contains(status):
            return .unavailable
        case .graphqlErrors(let messages) where messages == ["not_found"] || messages == ["forbidden"]:
            return .unavailable
        default:
            return .failed
        }
    }
}

@MainActor @Observable
final class P117SelectedRead<Key: Equatable & Sendable, Value: Sendable> {
    private var requestID = UUID()
    private var completed: (key: Key, value: Value)?

    func result(for key: Key) -> Value? {
        guard let completed, completed.key == key else { return nil }
        return completed.value
    }

    func load(_ key: Key, using read: @MainActor @Sendable (Key) async -> Value) async {
        guard !Task.isCancelled else { return }
        let id = UUID()
        requestID = id
        completed = nil
        let result = await read(key)
        guard !Task.isCancelled, requestID == id else { return }
        completed = (key, result)
    }
}

nonisolated enum P117HumanFileDownloadError: LocalizedError {
    case invalidLink
    case unavailable
    case integrity

    var errorDescription: String? {
        switch self {
        case .invalidLink: "Forge returned an invalid component link."
        case .unavailable: "Forge could not read this component with your current access."
        case .integrity: "The downloaded component did not match the saved version."
        }
    }
}

nonisolated struct P117HumanFileDownloader: Sendable {
    let endpoint: DaemonClientEndpoint
    var session: URLSession = .shared

    func request(versionID: String, component: P117HumanFileComponent) throws -> URLRequest {
        let path = "/human-files/\(versionID)/components/\(component.componentID)"
        guard P117HumanFileReference.isPathIdentifier(versionID),
              P117HumanFileReference.isPathIdentifier(component.componentID),
              component.streamURL == path,
              let url = URL(string: path, relativeTo: endpoint.baseURL)?.absoluteURL else {
            throw P117HumanFileDownloadError.invalidLink
        }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData)
        request.httpMethod = "GET"
        request.setValue("Bearer \(endpoint.bearerToken)", forHTTPHeaderField: "Authorization")
        return request
    }

    @concurrent
    func save(versionID: String, component: P117HumanFileComponent, to destination: URL) async throws {
        let request = try request(versionID: versionID, component: component)
        let (download, response) = try await session.download(for: request, delegate: P117NoDownloadRedirect())
        let files = FileManager.default
        defer { try? files.removeItem(at: download) }
        guard (response as? HTTPURLResponse)?.statusCode == 200 else {
            throw P117HumanFileDownloadError.unavailable
        }
        try Self.verify(download, component: component)

        let staging = try files.url(
            for: .itemReplacementDirectory, in: .userDomainMask, appropriateFor: destination, create: true
        )
        defer { try? files.removeItem(at: staging) }
        let staged = staging.appendingPathComponent("component")
        try files.copyItem(at: download, to: staged)
        try Task.checkCancellation()
        if files.fileExists(atPath: destination.path) {
            _ = try files.replaceItemAt(destination, withItemAt: staged)
        } else {
            try files.moveItem(at: staged, to: destination)
        }
    }

    static func verify(_ url: URL, component: P117HumanFileComponent) throws {
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        var hash = SHA256()
        var byteLength: Int64 = 0
        while let chunk = try file.read(upToCount: 128 * 1024), !chunk.isEmpty {
            try Task.checkCancellation()
            byteLength += Int64(chunk.count)
            guard byteLength <= component.byteLength else { throw P117HumanFileDownloadError.integrity }
            hash.update(data: chunk)
        }
        let sha256 = hash.finalize().map { String(format: "%02x", $0) }.joined()
        guard byteLength == component.byteLength, sha256 == component.sha256 else {
            throw P117HumanFileDownloadError.integrity
        }
    }
}

nonisolated private final class P117NoDownloadRedirect: NSObject, URLSessionTaskDelegate {
    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        willPerformHTTPRedirection response: HTTPURLResponse,
        newRequest request: URLRequest,
        completionHandler: @escaping @Sendable (URLRequest?) -> Void
    ) {
        completionHandler(nil)
    }
}
