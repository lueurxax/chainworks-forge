import Testing
import Foundation
@testable import Chainworks_Forge

@Suite("Project Root Policy")
@MainActor
struct ProjectRootPolicyTests {
    @Test("Effective project root prefers linked workspace root")
    func effectiveProjectRootPrefersWorkspaceRoot() {
        #expect(ProjectRootPolicy.effectiveProjectRoot(workspaceRootPath: "/tmp/workspace", deliveryRepoRootPath: "/tmp/delivery") == "/tmp/workspace")
    }

    @Test("Effective project root falls back to delivery repo root")
    func effectiveProjectRootFallsBackToDeliveryRepoRoot() {
        #expect(ProjectRootPolicy.effectiveProjectRoot(workspaceRootPath: nil, deliveryRepoRootPath: "/tmp/delivery") == "/tmp/delivery")
    }

    @Test("Required project access rejects missing effective project root")
    func requiredProjectAccessRejectsMissingRoot() {
        #expect(throws: ProjectRootPolicyError.self) { try ProjectRootPolicy.requireProjectRoot(workspaceRootPath: nil, deliveryRepoRootPath: nil) }
    }

    private func sourceRootURL() -> URL {
        ProcessInfo.processInfo.environment["CHAINWORKS_TEST_SOURCE_ROOT"].map { URL(fileURLWithPath: $0) } ?? testRepositoryRootURL()
    }

    @Test("Full MVP workflow requires project access")
    func fullMVPWorkflowRequiresProjectAccess() throws {
        #expect(try YAMLParser.loadWorkflow(from: sourceRootURL().appendingPathComponent("examples/workflows/full-mvp-live.yaml", isDirectory: false)).workflow.execution.requiresProjectAccess)
    }

    @Test("Canonical workflow requires project access")
    func canonicalWorkflowRequiresProjectAccess() throws {
        #expect(try YAMLParser.loadWorkflow(from: sourceRootURL().appendingPathComponent("examples/workflows/workflow.yaml", isDirectory: false)).workflow.execution.requiresProjectAccess)
    }

    @Test("Bundled workflow providers match the bundled catalog", arguments: ["workflow", "full-mvp-live"])
    func bundledWorkflowProviderCoverage(workflowName: String) throws {
        let catalog = try YAMLParser.loadAgentCatalog(from: try #require(Bundle.main.url(forResource: "agents", withExtension: "yaml")))
        let workflow = try YAMLParser.loadWorkflow(from: try #require(Bundle.main.url(forResource: workflowName, withExtension: "yaml")))
        let expected: Set<String> = ["claude_acp", "codex_acp", "antigravity_acp"]
        #expect(Set(workflow.workflow.requiredProviders) == expected && Set(catalog.app.requiredProviders) == expected && Set(catalog.backendProfiles.values.map(\.provider)) == expected)
        #expect(Set(catalog.runtimeProfiles.keys) == Set(catalog.backendProfiles.values.compactMap(\.runtimeProfile)) && YAMLValidator.validateProviderCoverage(workflow: workflow, catalog: catalog).isEmpty)
    }
}
