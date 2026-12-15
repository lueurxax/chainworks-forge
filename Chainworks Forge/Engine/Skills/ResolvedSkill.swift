import Foundation

enum SkillType: String, Codable, Sendable {
    case external, inline, builtin

    init?(catalogType: String) {
        switch catalogType {
        case "external_skill": self = .external
        case "inline_skill": self = .inline
        case "builtin_agent": self = .builtin
        default: return nil
        }
    }

    var catalogType: String {
        switch self {
        case .external: "external_skill"
        case .inline: "inline_skill"
        case .builtin: "builtin_agent"
        }
    }
}

enum SkillInjectionPolicy: String, Codable, Sendable {
    case prependToSystemPrompt = "prepend_to_system_prompt"
}

struct SkillBundleManifest: Codable, Sendable, Hashable {
    let references, assets, evals, agents: [String]
    var hasCompanions: Bool { !references.isEmpty || !assets.isEmpty || !evals.isEmpty || !agents.isEmpty }
}

struct ResolvedSkill: Codable, Sendable, Hashable {
    let id: String
    let type: SkillType
    let resolvedContent, contentHash, injectedContent, injectedContentHash: String
    let sourcePath, sourceDescription: String?
    let bundleManifest: SkillBundleManifest?
    let role, specializationSummary: String?
    let injectionPolicy: SkillInjectionPolicy

    var contentSummary: String {
        let normalized = resolvedContent
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\n\n", with: "\n")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        return normalized.count > 200 ? String(normalized.prefix(200)) + "..." : normalized
    }
}

enum SkillResolutionError: LocalizedError, Equatable {
    case skillNotFound(String)
    case unsupportedSkillType(String, skillID: String)
    case emptyInlineDescription(skillID: String)
    case externalPathMissing(skillID: String)
    case skillBundleNotFound(path: String, skillID: String)
    case skillEntryPointMissing(path: String, skillID: String)
    case emptyExternalSkill(path: String, skillID: String)
    case unknownBuiltin(name: String, skillID: String)
    case unresolvedEnvironmentVariable(String, path: String, skillID: String)
    case missingRequiredSpecialization(skillID: String, role: String)

    var errorDescription: String? {
        switch self {
        case .skillNotFound(let skillID): "Skill '\(skillID)' not found in catalog"
        case .unsupportedSkillType(let type, let skillID): "Skill '\(skillID)' uses unsupported type '\(type)'"
        case .emptyInlineDescription(let skillID): "Inline skill '\(skillID)' has an empty description"
        case .externalPathMissing(let skillID): "External skill '\(skillID)' is missing a path"
        case .skillBundleNotFound(let path, let skillID): "External skill '\(skillID)' bundle not found at \(path)"
        case .skillEntryPointMissing(let path, let skillID): "External skill '\(skillID)' is missing SKILL.md under \(path)"
        case .emptyExternalSkill(let path, let skillID): "External skill '\(skillID)' has empty SKILL.md content at \(path)"
        case .unknownBuiltin(let name, let skillID): "Builtin skill '\(skillID)' references unknown builtin '\(name)'"
        case .unresolvedEnvironmentVariable(let variable, let path, let skillID): "External skill '\(skillID)' path '\(path)' depends on unset environment variable '\(variable)'"
        case .missingRequiredSpecialization(let skillID, let role): "Skill '\(skillID)' requires a specialization mapping for role '\(role)'"
        }
    }
}
