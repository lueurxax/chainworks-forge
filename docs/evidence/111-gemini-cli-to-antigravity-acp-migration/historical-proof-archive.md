# P111 historical proof archive

P111 is [closed with retained history](closeout.md). The [provider platform](../../reference/provider-platform.md), [ACP runtime](../../reference/acp-runtime-transport.md) and [artifact settlement contract](../../reference/artifact-discovery-and-settlement-optimization.md) own current behavior. The [restoration checkpoint](restoration-checkpoint.md) and [R1 closure](r1-closure.md) retain the original findings, chronology, source mapping and limitations. The [final R2 correction and installation](r2-correction-closure.md), its complete receipts, and [main-integration summary and receipts](main-integration.md) remain in the current tree. The detailed integration structural snapshot is archived at the same pinned revision below.

The complete original receipt bytes and both completed plans are available at published commit `dcd0b05d277434c898e26be45b9ad8d0d4d69100`. Every archived link below pins that full commit and the original path; no evidence is regenerated or normalized.

| Original path under this evidence directory | Historical scope | Manifest retained in the current tree |
| --- | --- | --- |
| [live/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/live) | Account-backed roles, simulated peers/release, capacity and cancellation, including failed attempts | [live/manifest.json](live/manifest.json) |
| [installed-host/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/installed-host) | Original `46cc685bd` cutover, migration backup and historical identity comparisons | [installed-host/manifest.json](installed-host/manifest.json) |
| [remote-ui/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/remote-ui) | Original `46cc685bd` smoke, source/build identity and preservation | [remote-ui/manifest.json](remote-ui/manifest.json) |
| [r1/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/r1) | Superseded `bf09d2665` ownership, UI, corrected publication chronology and original PNG exports | [r1/SHA256SUMS](r1/SHA256SUMS) |
| [main-integration/structural-verification.json](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/main-integration/structural-verification.json) | Detailed historical `fb1150c0` source/evidence/SQL/link checks | [main-integration/SHA256SUMS](main-integration/SHA256SUMS), verified using the complete temporary bundle below |
| [verification-receipts.json](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/verification-receipts.json) | Original source scopes, log hashes, passing and failing counts | Exact Git blob at the pinned revision |

The completed [migration plan](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/superpowers/plans/2026-12-07-p111-antigravity.md) and [R1 closure plan](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/superpowers/plans/2026-12-08-p111-r1-closeout.md) retain their original checklists and historical constraints. The cleanup checkpoint's path inventory describes that original tree.

All evidence manifests remain byte-identical proof assets. The four historical manifests above describe files in the pinned source tree; validate them against an extracted archive, rather than the partial receipt directories at HEAD. The R2 and closeout bundles remain complete at HEAD. The main-integration manifest retains every row; its other receipts remain at HEAD. Restore its structural report from the pinned Git blob into a temporary verification copy before checking the complete manifest. Together the seven manifests contain 118 entries.

The closeout and integration records retain checks made at their named revisions. In particular, [structural-verification.json](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/main-integration/structural-verification.json) records the `fb1150c0812ce7bc8f151c8214bb5648f281b7f0` integration candidate, its 109 byte-identical accepted files and then-local link checks. Its unchanged snapshot does not report a check of this later archival tree. The complete original bytes remain at the pinned commit.

## Offline verification

Run from a clone containing the pinned commit. Extract into a fresh temporary directory so the original relative paths, three PNGs and all manifests stay together:

```sh
archive_commit=dcd0b05d277434c898e26be45b9ad8d0d4d69100
archive_root=$(mktemp -d)
git archive "$archive_commit" docs/evidence/111-gemini-cli-to-antigravity-acp-migration docs/superpowers/plans/2026-12-07-p111-antigravity.md docs/superpowers/plans/2026-12-08-p111-r1-closeout.md | tar -xf - -C "$archive_root"
(cd "$archive_root/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/r1" && shasum -a 256 -c SHA256SUMS)
```

Run the other `SHA256SUMS` checks from their respective extracted directories. For each JSON manifest, compare the extracted file at `path` with its exact `bytes` and `sha256` values. A single original file is also available with `git show "$archive_commit:<original-repository-path>"`; the original manifest supplies its expected digest. Normal screenshot links open the immutable GitHub blob page.


## Verify the retained main-integration bundle

The structural report is a historical snapshot, not an input to current builds or a check of the current tree. Its original 100,418 bytes / 2,225 lines have SHA-256 `91f6eb2f25d2bb454bd623c5ebcf7160e0bebf0755952629512587e421840134`. Keep `main-integration/SHA256SUMS` and the qualification receipt unchanged. Do not skip its manifest row or run a partial checksum check against the archive directory at HEAD.

From the repository root, copy all current receipts into a fresh temporary directory, restore the original report there and verify every manifest row:

```sh
set -eu
proof_commit=dcd0b05d277434c898e26be45b9ad8d0d4d69100
proof_path=docs/evidence/111-gemini-cli-to-antigravity-acp-migration/main-integration/structural-verification.json
proof_root=$(mktemp -d)
cp -R docs/evidence/111-gemini-cli-to-antigravity-acp-migration/main-integration "$proof_root/main-integration"
git show "$proof_commit:$proof_path" > "$proof_root/main-integration/structural-verification.json"
(cd "$proof_root/main-integration" && shasum -a 256 -c SHA256SUMS)
```

This verifies the same complete bundle without modifying the checkout, regenerating evidence, normalizing the JSON or treating missing rows as success. The Git object must be available locally; retrieval failure stops the sequence.
