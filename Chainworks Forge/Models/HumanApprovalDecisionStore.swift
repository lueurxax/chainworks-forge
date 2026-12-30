import Foundation
import Darwin

nonisolated struct P116DecisionIntent: Codable, Equatable, Sendable {
    let context: P116ApprovalContext
    let decision: String
    let rationale: String?
    let callerRequestID: String
    let endpoint: String
    let principalID: String
}

nonisolated struct P116RetiredIntent: Codable, Equatable, Sendable {
    let intent: P116DecisionIntent
    let status: String
    let resolvedAt: Date
}

/// A pending attempt is an immutable complete command, durably saved before transport.
nonisolated final class P116DecisionStore: @unchecked Sendable {
    static let shared: P116DecisionStore = {
        let manager = FileManager.default
        let support = manager.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        return P116DecisionStore(
            directory: support.appendingPathComponent("Chainworks Forge/human-approval-intents", isDirectory: true),
            durabilityRoot: manager.homeDirectoryForCurrentUser
        )
    }()
    private static let lock = NSLock()
    private let directory: URL
    private let durabilityRoot: URL
    private let syncDirectory: @Sendable (URL) throws -> Void
    private var repairedExistingPermissions = false
    private var historyRoot: URL { directory.appendingPathComponent("history", isDirectory: true) }
    private var file: URL { directory.appendingPathComponent("pending-v1.json") }
    init(
        directory: URL,
        durabilityRoot: URL = FileManager.default.temporaryDirectory,
        syncDirectory: @escaping @Sendable (URL) throws -> Void = P116DecisionStore.synchronizeDirectory
    ) {
        self.directory = directory.standardizedFileURL
        self.durabilityRoot = durabilityRoot.standardizedFileURL
        self.syncDirectory = syncDirectory
    }

    func history(approvalID: String) throws -> [P116RetiredIntent] {
        Self.lock.lock(); defer { Self.lock.unlock() }
        return try readHistory(approvalID: approvalID)
    }
    private func historyDirectory(approvalID: String) -> URL {
        historyRoot.appendingPathComponent(P116VerifiedMaterial.digest(Data(approvalID.utf8)), isDirectory: true)
    }
    private func readHistory(approvalID: String) throws -> [P116RetiredIntent] {
        let folder = historyDirectory(approvalID: approvalID)
        guard try repairExistingPermissions(), try secureExisting(historyRoot, directory: true),
              try secureExisting(folder, directory: true) else { return [] }
        return try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: [.fileSizeKey], options: .skipsHiddenFiles).map { url in
            try readRetired(url, approvalID: approvalID)
        }.sorted { $0.resolvedAt > $1.resolvedAt }
    }
    private func readRetired(_ url: URL, approvalID: String) throws -> P116RetiredIntent {
        guard url.pathExtension == "json", UUID(uuidString: url.deletingPathExtension().lastPathComponent) != nil,
              try secureExisting(url, directory: false),
              (try url.resourceValues(forKeys: [.fileSizeKey]).fileSize ?? Int.max) <= 2 * 1024 * 1024 else { throw P116PresentationError.corruptIntentStore }
        let record = try JSONDecoder().decode(P116RetiredIntent.self, from: Data(contentsOf: url))
        guard record.intent.context.approvalID == approvalID,
              record.intent.callerRequestID == url.deletingPathExtension().lastPathComponent,
              ["superseded", "not_actionable"].contains(record.status) else { throw P116PresentationError.corruptIntentStore }
        return record
    }
    func supersede(_ intent: P116DecisionIntent, status: String = "superseded") throws {
        Self.lock.lock(); defer { Self.lock.unlock() }
        guard ["superseded", "not_actionable"].contains(status), UUID(uuidString: intent.callerRequestID) != nil else { throw P116PresentationError.unresolvedIntent }
        let folder = historyDirectory(approvalID: intent.context.approvalID)
        let archive = folder.appendingPathComponent(intent.callerRequestID + ".json")
        var pending = try read()
        if try secureExisting(archive, directory: false) {
            guard try readRetired(archive, approvalID: intent.context.approvalID).intent == intent else { throw P116PresentationError.unresolvedIntent }
            return
        }
        guard pending[intent.context.approvalID] == intent else { throw P116PresentationError.unresolvedIntent }
        let record = P116RetiredIntent(intent: intent, status: status, resolvedAt: Date())
        try ensureIntentDirectory()
        try ensurePrivateDirectory(historyRoot)
        try ensurePrivateDirectory(folder)
        try writePrivateAtomically(try JSONEncoder().encode(record), to: archive)
        try syncDirectory(historyRoot)
        try syncDirectory(directory)
        // Retirement is the durable point. A crash before this cleanup is
        // repaired by read(), which recognizes the exact archived command.
        pending.removeValue(forKey: intent.context.approvalID)
        try write(pending)
    }

    func pending(approvalID: String) throws -> P116DecisionIntent? {
        Self.lock.lock(); defer { Self.lock.unlock() }
        guard let intent = try read()[approvalID] else { return nil }
        try syncSavedIntentLocation()
        return intent
    }
    func pending(runID: String) throws -> [P116DecisionIntent] {
        Self.lock.lock(); defer { Self.lock.unlock() }
        return try read().values.filter { $0.context.runID == runID }
    }

    func prepare(context: P116ApprovalContext, decision: String, rationale: String?, endpoint: String, principalID: String) throws -> P116DecisionIntent {
        Self.lock.lock(); defer { Self.lock.unlock() }
        var pending = try read()
        if let old = pending[context.approvalID] {
            guard old.context == context, old.decision == decision, old.rationale == rationale, old.endpoint == endpoint, old.principalID == principalID else { throw P116PresentationError.unresolvedIntent }
            try syncSavedIntentLocation()
            return old
        }
        guard ["approve", "reject"].contains(decision), context.requestVersion > 0, P116VerifiedMaterial.validHash(context.bundleSHA256) else { throw P116PresentationError.unavailable }
        guard !principalID.isEmpty else { throw P116PresentationError.unavailable }
        let intent = P116DecisionIntent(context: context, decision: decision, rationale: rationale, callerRequestID: UUID().uuidString.lowercased(), endpoint: endpoint, principalID: principalID)
        pending[context.approvalID] = intent
        try write(pending)
        return intent
    }
    func acknowledge(_ intent: P116DecisionIntent) throws {
        Self.lock.lock(); defer { Self.lock.unlock() }
        var pending = try read()
        if pending[intent.context.approvalID] == nil { return }
        guard pending[intent.context.approvalID] == intent else { throw P116PresentationError.unresolvedIntent }
        pending.removeValue(forKey: intent.context.approvalID)
        try write(pending)
    }
    private func read() throws -> [String: P116DecisionIntent] {
        do {
            guard try repairExistingPermissions(), try secureExisting(file, directory: false) else { return [:] }
            let bytes = try Data(contentsOf: file)
            guard bytes.count <= 1024 * 1024 else { throw P116PresentationError.corruptIntentStore }
            var pending = try JSONDecoder().decode([String: P116DecisionIntent].self, from: bytes)
            for (id, intent) in pending {
                guard UUID(uuidString: intent.callerRequestID) != nil else { throw P116PresentationError.corruptIntentStore }
                let archive = historyDirectory(approvalID: id).appendingPathComponent(intent.callerRequestID + ".json")
                if try secureExisting(archive, directory: false) {
                    guard try readRetired(archive, approvalID: id).intent == intent else { throw P116PresentationError.corruptIntentStore }
                    pending.removeValue(forKey: id)
                }
            }
            return pending
        } catch { throw P116PresentationError.corruptIntentStore }
    }
    private func write(_ pending: [String: P116DecisionIntent]) throws {
        let bytes = try JSONEncoder().encode(pending)
        guard bytes.count <= 1024 * 1024 else { throw P116PresentationError.intentTooLarge }
        try ensureIntentDirectory()
        try writePrivateAtomically(bytes, to: file)
    }

    private func syncSavedIntentLocation() throws {
        try ensureIntentDirectory()
        try syncDirectory(directory)
    }

    private func ensureIntentDirectory() throws {
        let parent = directory.deletingLastPathComponent()
        guard parent.pathComponents.starts(with: durabilityRoot.pathComponents) else {
            throw P116PresentationError.corruptIntentStore
        }
        try ensureAncestorDirectory(parent)
        try ensurePrivateDirectory(directory)
    }

    private func repairExistingPermissions() throws -> Bool {
        guard try secureExisting(directory, directory: true) else { return false }
        if repairedExistingPermissions { return true }

        _ = try secureExisting(file, directory: false)
        if try secureExisting(historyRoot, directory: true) {
            let manager = FileManager.default
            let buckets = try manager.contentsOfDirectory(at: historyRoot, includingPropertiesForKeys: nil, options: .skipsHiddenFiles)
            for bucket in buckets where P116VerifiedMaterial.validHash(bucket.lastPathComponent) {
                guard try secureExisting(bucket, directory: true) else { continue }
                let archives = try manager.contentsOfDirectory(at: bucket, includingPropertiesForKeys: nil, options: .skipsHiddenFiles)
                for archive in archives where archive.pathExtension == "json" {
                    _ = try secureExisting(archive, directory: false)
                }
            }
        }
        repairedExistingPermissions = true
        return true
    }

    private func ensureAncestorDirectory(_ url: URL) throws {
        // The app starts from its home directory. Every descendant entry is
        // synchronized even if an interrupted process already created it.
        if url.path == durabilityRoot.path { return }
        try ensureAncestorDirectory(url.deletingLastPathComponent())

        let manager = FileManager.default
        var isDirectory = ObjCBool(false)
        let existed = manager.fileExists(atPath: url.path, isDirectory: &isDirectory)
        if existed {
            guard isDirectory.boolValue else { throw P116PresentationError.corruptIntentStore }
        } else {
            try manager.createDirectory(at: url, withIntermediateDirectories: false)
        }
        try syncDirectoryEntry(url, removeOnFailure: !existed)
    }

    private func ensurePrivateDirectory(_ url: URL) throws {
        let existed = try secureExisting(url, directory: true)
        if !existed {
            guard Darwin.mkdir(url.path, 0o700) == 0 else { throw P116PresentationError.corruptIntentStore }
            guard Darwin.chmod(url.path, 0o700) == 0 else {
                _ = Darwin.rmdir(url.path)
                throw P116PresentationError.corruptIntentStore
            }
        }
        try syncDirectoryEntry(url, removeOnFailure: !existed)
    }

    private func syncDirectoryEntry(_ url: URL, removeOnFailure: Bool) throws {
        do {
            try syncDirectory(url.deletingLastPathComponent().resolvingSymlinksInPath())
        } catch {
            if removeOnFailure { _ = Darwin.rmdir(url.path) }
            throw error
        }
    }

    /// Check the object before changing modes, including paths created by older clients.
    private func secureExisting(_ url: URL, directory: Bool) throws -> Bool {
        let flags = O_RDONLY | O_NOFOLLOW | O_CLOEXEC | (directory ? O_DIRECTORY : O_NONBLOCK)
        let descriptor = Darwin.open(url.path, flags)
        if descriptor < 0 && errno == ENOENT { return false }
        guard descriptor >= 0 else { throw P116PresentationError.corruptIntentStore }
        defer { Darwin.close(descriptor) }

        var info = stat()
        let type = mode_t(directory ? S_IFDIR : S_IFREG)
        guard fstat(descriptor, &info) == 0, info.st_uid == geteuid(),
              info.st_mode & mode_t(S_IFMT) == type, directory || info.st_nlink == 1 else {
            throw P116PresentationError.corruptIntentStore
        }
        let mode: mode_t = directory ? 0o700 : 0o600
        if info.st_mode & 0o7777 != mode {
            guard fchmod(descriptor, mode) == 0, fsync(descriptor) == 0 else { throw P116PresentationError.corruptIntentStore }
        }
        return true
    }

    private func writePrivateAtomically(_ bytes: Data, to destination: URL) throws {
        let folder = destination.deletingLastPathComponent()
        let temporary = folder.appendingPathComponent(".intent-\(UUID().uuidString).tmp")
        let descriptor = Darwin.open(temporary.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard descriptor >= 0 else { throw P116PresentationError.corruptIntentStore }
        let handle = FileHandle(fileDescriptor: descriptor, closeOnDealloc: true)
        defer { _ = Darwin.unlink(temporary.path) }

        guard fchmod(descriptor, 0o600) == 0 else { throw P116PresentationError.corruptIntentStore }
        try handle.write(contentsOf: bytes)
        try handle.synchronize()
        try handle.close()
        guard Darwin.rename(temporary.path, destination.path) == 0 else { throw P116PresentationError.corruptIntentStore }
        try syncDirectory(folder)
    }

    static func synchronizeDirectory(_ url: URL) throws {
        let descriptor = Darwin.open(url.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard descriptor >= 0 else { throw P116PresentationError.corruptIntentStore }
        defer { Darwin.close(descriptor) }
        guard fsync(descriptor) == 0 else { throw P116PresentationError.corruptIntentStore }
    }
}
