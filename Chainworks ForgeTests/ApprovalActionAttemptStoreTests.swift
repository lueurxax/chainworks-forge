import Foundation
import Testing
@testable import Chainworks_Forge

@Suite("Proposal 081 approval action attempt store", .tags(.fast))
struct Proposal081ApprovalActionAttemptStoreTests {
    @Test
    func approvalActionAttemptStoreUsesStableLowercaseUUIDv4RequestID() {
        try! withTemporaryUserDefaults(prefix: "approval-action-attempt-store-tests") { defaults in
            let ids = LockedBox(["11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"])
            let store = P081ApprovalActionAttemptStore(defaults: defaults, storageKey: "approval-action-attempt-store-tests", makeID: { ids.withLock { $0.removeFirst() } })
            let first = store.idempotencyKey(for: "approval-1", action: .approve)
            #expect(first == "11111111-1111-4111-8111-111111111111" && store.idempotencyKey(for: "approval-1", action: .approve) == first && isLowercaseUUIDv4(first))
            store.clear(approvalID: "approval-1", action: .approve)
            let next = store.idempotencyKey(for: "approval-1", action: .approve)
            #expect(next == "22222222-2222-4222-8222-222222222222" && isLowercaseUUIDv4(next))
        }
    }

    @Test
    func approvalActionAttemptStoreRegeneratesPersistedNonUUIDv4RequestID() {
        try! withTemporaryUserDefaults(prefix: "approval-action-attempt-store-tests") { defaults in
            let key = "approval-action-attempt-store-tests"
            defaults.set(["approval:approval-1|action:approve": "019789aa-0000-7000-8000-000000000000"], forKey: key)
            let store = P081ApprovalActionAttemptStore(defaults: defaults, storageKey: key, makeID: { "33333333-3333-4333-8333-333333333333" })
            let regenerated = store.idempotencyKey(for: "approval-1", action: .approve)
            #expect(regenerated == "33333333-3333-4333-8333-333333333333" && isLowercaseUUIDv4(regenerated))
        }
    }

    private func isLowercaseUUIDv4(_ value: String) -> Bool {
        let c = Array(value)
        guard c.count == 36, [8, 13, 18, 23].allSatisfy({ c[$0] == "-" }), c[14] == "4", ["8", "9", "a", "b"].contains(c[19]) else { return false }
        return value.unicodeScalars.allSatisfy { $0.value == 45 || (48...57).contains($0.value) || (97...102).contains($0.value) }
    }
}
