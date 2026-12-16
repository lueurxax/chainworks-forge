import Testing
@testable import Chainworks_Forge

@MainActor
struct AppTerminationCoordinatorTests {
    private final class ExecutionTerminationControllerSpy: ExecutionTerminationControlling {
        private(set) var prepareForTerminationCallCount = 0
        func prepareForTermination() { prepareForTerminationCallCount += 1 }
    }

    @Test("App termination coordinator invokes execution termination controller on termination")
    func coordinatorInvokesExecutionTermination() {
        let spy = ExecutionTerminationControllerSpy(), coordinator = AppTerminationCoordinator()
        coordinator.executionTerminationController = spy
        coordinator.prepareForTermination()
        #expect(spy.prepareForTerminationCallCount == 1)
    }

    @Test("App termination coordinator tolerates missing execution service")
    func coordinatorAllowsMissingExecutionService() {
        AppTerminationCoordinator().prepareForTermination()
        #expect(Bool(true))
    }

    @Test("Graceful termination exposes canonical bounded shutdown budgets")
    func gracefulTerminationExposesCanonicalBudgets() {
        #expect(AppTerminationCoordinator.hostTotalMs == 30_000 && AppTerminationCoordinator.receiptFlushTailMs == 1_000)
    }

    @Test("Graceful termination preparation is idempotent at coordinator boundary")
    func gracefulTerminationPreparationCanBeCalledRepeatedly() {
        let spy = ExecutionTerminationControllerSpy(), coordinator = AppTerminationCoordinator()
        coordinator.executionTerminationController = spy
        coordinator.prepareForTermination(); coordinator.prepareForTermination()
        #expect(spy.prepareForTerminationCallCount == 2)
    }
}
