import Foundation
import Testing
@testable import Chainworks_Forge

@Suite("ToolchainMappingReadAdapter")
@MainActor
struct ToolchainMappingReadAdapterTests {
    @Test("Toolchain cache policy decode accepts known keys")
    func policyDecodeAcceptsKnownKeys() throws {
        let p = try ToolchainMappingReadAdapter.decodePolicyFromCatalogJSON(#"{"version":1,"enabled":true,"xcode_scope":"run","go_scope":"session"}"#)
        #expect(p?.version == 1 && p?.enabled == true && p?.xcodeScope == .run && p?.goScope == .session)
    }

    @Test("Toolchain cache policy decode rejects unknown keys")
    func policyDecodeRejectsUnknownKeys() throws {
        do {
            _ = try ToolchainMappingReadAdapter.decodePolicyFromCatalogJSON(#"{"version":1,"enabled":true,"xcode_scope":"run","go_scope":"session","unexpected":"value"}"#)
            Issue.record("unknown toolchain_cache_policy key should fail decode")
        } catch ToolchainMappingDecodeError.unknownKeys(let keys) {
            #expect(keys == ["unexpected"])
        } catch {
            Issue.record("expected unknownKeys error, got \(error)")
        }
    }
}
