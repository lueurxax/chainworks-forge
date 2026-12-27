import Foundation
import Yams

nonisolated enum YAMLParserError: Error, LocalizedError {
    case fileNotFound(String)
    case fileReadFailed(String, Error)
    case decodingFailed(String, Error)

    var errorDescription: String? {
        switch self {
        case .fileNotFound(let path):
            return "YAML file not found: \(path)"
        case .fileReadFailed(let path, let error):
            return "Failed to read YAML at \(path): \(error.localizedDescription)"
        case .decodingFailed(let path, let error):
            return "Failed to decode YAML at \(path): \(error.localizedDescription)"
        }
    }
}

struct YAMLParser: Sendable {
    nonisolated static func loadAgentCatalog(from url: URL) throws -> AgentCatalog {
        try load(AgentCatalog.self, from: url)
    }

    nonisolated static func loadWorkflow(from url: URL) throws -> WorkflowDefinition {
        let yamlString = try readFile(at: url)
        var workflow = try decode(WorkflowDefinition.self, from: yamlString, path: url.path)
        if let node = try? Yams.compose(yaml: yamlString),
           let statesMapping = node["states"]?.mapping {
            workflow.stateOrder = statesMapping.compactMap { $0.key.string }
        }
        return workflow
    }

    nonisolated static func loadCompactWorkflow(from url: URL) throws -> CompactWorkflowDefinition {
        try load(CompactWorkflowDefinition.self, from: url)
    }

    nonisolated static func loadStewardConfig(from url: URL) throws -> StewardConfig {
        try load(StewardConfig.self, from: url)
    }

    private nonisolated static func load<T: Decodable>(_ type: T.Type, from url: URL) throws -> T {
        try decode(type, from: try readFile(at: url), path: url.path)
    }

    private nonisolated static func decode<T: Decodable>(_ type: T.Type, from yamlString: String, path: String) throws -> T {
        do {
            return try YAMLDecoder().decode(type, from: yamlString)
        } catch {
            throw YAMLParserError.decodingFailed(path, error)
        }
    }

    private nonisolated static func readFile(at url: URL) throws -> String {
        guard SecurityScopedAccess.fileExists(at: url) else {
            throw YAMLParserError.fileNotFound(url.path)
        }
        do {
            return try SecurityScopedAccess.loadString(from: url)
        } catch {
            let message = "Failed to read YAML at \(url.path): \(error.localizedDescription)"
            Task { @MainActor in
                ForgeLogger.app.error(message)
            }
            throw YAMLParserError.fileReadFailed(url.path, error)
        }
    }
}
