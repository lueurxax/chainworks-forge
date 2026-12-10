# P114 final verification

The canonical gate passed 170 tests on source-identical shared and isolated checkouts. Source/binary identities and executed results are in [verification.json](verification.json), [source manifests](source-after.json), and [canonical log](canonical.log). The six ignored cases are owned child helpers, registered research drivers and the separate installed-model probe; the native four-cut parent and separate real-model test executed explicitly.

The broader workspace ran 132 targets: 4,331 passed, one late P113 provenance case failed, 53 ignored. After the adjacent fix, the complete failing P078 target passed 22/22. [Initial full log](workspace-initial.log), [final affected target](p078-rerun.log). This is not a claim of a second one-shot full-workspace green run. Final readiness uses the required same-tree canonical gate plus the resolved regression.

The real default-manager probe uses a deterministic valid fixture under the actual frozen refinement task in both output modes, one model request each. It is functional proof, separate from blind model-quality trials. [Log](real-provider.log), [receipt](real-provider.json).

The exact original-authority replay applied response 1 and rejected response 2 without inference. Its executable is byte-identical across the last unrelated P070 test-driver change; the saved immutable replay is reused and its digest is bound to the current build metadata. [Reuse receipt](exact-reuse.json). Earlier candidate subdirectories retain their own source pins and are not relabeled as the final source.

The matched study and physical supplement retain their registered source and timing identities. Enrollment remains HOLD.

Documentation retirement and the fresh link/archive checks are recorded in [closeout verification](closeout-verification.md). The [archive metadata](closeout.json) preserves the seven original content digests; this documentation-only check does not replace the source-bound runtime proof above.
