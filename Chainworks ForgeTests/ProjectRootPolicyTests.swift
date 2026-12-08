import Testing
import Foundation
@testable import Chainworks_Forge

@Suite("Project Root Policy")
@MainActor
struct ProjectRootPolicyTests {
    @Test("Effective project root prefers linked workspace root")
    func effectiveProjectRootPrefersWorkspaceRoot() {
        let resolved = ProjectRootPolicy.effectiveProjectRoot(
            workspaceRootPath: "/tmp/workspace",
            deliveryRepoRootPath: "/tmp/delivery"
        )

        #expect(resolved == "/tmp/workspace")
    }

    @Test("Effective project root falls back to delivery repo root")
    func effectiveProjectRootFallsBackToDeliveryRepoRoot() {
        let resolved = ProjectRootPolicy.effectiveProjectRoot(
            workspaceRootPath: nil,
            deliveryRepoRootPath: "/tmp/delivery"
        )

        #expect(resolved == "/tmp/delivery")
    }

    @Test("Required project access rejects missing effective project root")
    func requiredProjectAccessRejectsMissingRoot() {
        #expect(throws: ProjectRootPolicyError.self) {
            try ProjectRootPolicy.requireProjectRoot(
                workspaceRootPath: nil,
                deliveryRepoRootPath: nil
            )
        }
    }

    @Test("Full MVP workflow requires project access")
    func fullMVPWorkflowRequiresProjectAccess() throws {
        let workflowURL = testRepositoryRootURL()
            .appendingPathComponent("examples/workflows/full-mvp-live.yaml", isDirectory: false)
        let workflow = try YAMLParser.loadWorkflow(from: workflowURL)

        #expect(workflow.workflow.execution.requiresProjectAccess)
    }

    @Test("Canonical workflow requires project access")
    func canonicalWorkflowRequiresProjectAccess() throws {
        let workflowURL = testRepositoryRootURL()
            .appendingPathComponent("examples/workflows/workflow.yaml", isDirectory: false)
        let workflow = try YAMLParser.loadWorkflow(from: workflowURL)

        #expect(workflow.workflow.execution.requiresProjectAccess)
    }

    @Test("Bundled workflow providers match the bundled catalog", arguments: ["workflow", "full-mvp-live"])
    func bundledWorkflowProviderCoverage(workflowName: String) throws {
        let catalogURL = try #require(Bundle.main.url(forResource: "agents", withExtension: "yaml"))
        let workflowURL = try #require(Bundle.main.url(forResource: workflowName, withExtension: "yaml"))
        let catalog = try YAMLParser.loadAgentCatalog(from: catalogURL)
        let workflow = try YAMLParser.loadWorkflow(from: workflowURL)
        let expectedProviders: Set<String> = ["claude_acp", "codex_acp", "antigravity_acp"]

        #expect(Set(workflow.workflow.requiredProviders) == expectedProviders)
        #expect(Set(catalog.app.requiredProviders) == expectedProviders)
        #expect(Set(catalog.backendProfiles.values.map(\.provider)) == expectedProviders)
        #expect(Set(catalog.runtimeProfiles.keys) == Set(catalog.backendProfiles.values.compactMap(\.runtimeProfile)))
        #expect(YAMLValidator.validateProviderCoverage(workflow: workflow, catalog: catalog).isEmpty)
    }
}
