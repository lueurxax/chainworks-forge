# P111 ownership fixture stack

The re-review identified an intermediate debug integration run that aborted on the default libtest thread stack. The raw failure is `/private/tmp/p111-r1-fixwave-identity-green.log`. A fresh exact run of `c125f8d3144979da9011b7da5fc99ee6bdfe9ee0` with `RUST_MIN_STACK` unset passed all fixture assertions in 68.27s, recorded in `/private/tmp/p111-r1-teststack-default-c125-pass.log`. The current-candidate run did not reproduce the earlier failure.

The test now creates a local 8 MiB thread and constructs and runs its async fixture on that thread. The pinned `tokio-macros` 2.7.2 source confirms that the former `#[tokio::test]` selected the current-thread runtime and enabled all drivers. The replacement explicitly keeps both choices and propagates assertions and ordinary errors to libtest. The fixture body is byte-identical to the candidate baseline, and its sole registered test name is unchanged. The strict gate calls the same test and no longer supplies a stack-wide environment value.

Verification commands from the worktree root

```bash
set -e -o pipefail
export CHAINWORKS_AUTO_CACHE_CLEANUP=0
export CARGO_TARGET_DIR='/Users/user/Library/Caches/Chainworks Forge/cargo-target/gates/p111-r1-ownership'
export CHAINWORKS_P111_OWNERSHIP_CARGO_TARGET_DIR="$CARGO_TARGET_DIR"
(
  cd control-plane
  env -u RUST_MIN_STACK ../scripts/cargo-managed test --locked --offline -p engine --test integration p111_selected_reviewers_settle_only_their_current_declared_output -- --exact --nocapture
) 2>&1 | tee /private/tmp/p111-r1-teststack-default-green.log
env -u RUST_MIN_STACK ./scripts/test-gate.sh p111-ownership 2>&1 | tee /private/tmp/p111-r1-teststack-canonical-green.log
env -u RUST_MIN_STACK bash /private/tmp/p111-r1-fixwave-gate-harness.sh "$PWD/scripts/test-gate.sh"
git diff --check
bash -n scripts/test-gate.sh
```

Files changed in this follow-up are `control-plane/crates/engine/tests/integration.rs` and `scripts/test-gate.sh`.

Both post-change entry points exited 0 with `RUST_MIN_STACK` unset. Ordinary Cargo passed the named test in 58.72s and the canonical gate passed it in 62.46s. Both logs match the baseline's six scenario dispositions and include successful repaired-review readback for the current UX attempt. The shell harness accepted one valid result and rejected seven invalid results. Bash syntax and patch whitespace checks passed.
