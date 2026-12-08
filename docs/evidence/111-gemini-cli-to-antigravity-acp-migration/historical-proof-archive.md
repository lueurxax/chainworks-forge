# P111 historical proof archive

P111 is [closed with retained history](closeout.md). The [provider platform](../../reference/provider-platform.md), [ACP runtime](../../reference/acp-runtime-transport.md) and [artifact settlement contract](../../reference/artifact-discovery-and-settlement-optimization.md) own current behavior. The [restoration checkpoint](restoration-checkpoint.md) and [R1 closure](r1-closure.md) retain the original findings, chronology, source mapping and limitations. The [final R2 correction and installation](r2-correction-closure.md), its complete receipts, and [main-integration proof](main-integration.md) remain in the current tree.

The complete original receipt bytes and both completed plans are available at published commit `dcd0b05d277434c898e26be45b9ad8d0d4d69100`. Every archived link below pins that full commit and the original path; no evidence is regenerated or normalized.

| Original path under this evidence directory | Historical scope | Manifest retained in the current tree |
| --- | --- | --- |
| [live/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/live) | Account-backed roles, simulated peers/release, capacity and cancellation, including failed attempts | [live/manifest.json](live/manifest.json) |
| [installed-host/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/installed-host) | Original `46cc685bd` cutover, migration backup and historical identity comparisons | [installed-host/manifest.json](installed-host/manifest.json) |
| [remote-ui/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/remote-ui) | Original `46cc685bd` smoke, source/build identity and preservation | [remote-ui/manifest.json](remote-ui/manifest.json) |
| [r1/](https://github.com/lueurxax/chainworks-forge/tree/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/r1) | Superseded `bf09d2665` ownership, UI, corrected publication chronology and original PNG exports | [r1/SHA256SUMS](r1/SHA256SUMS) |
| [verification-receipts.json](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/verification-receipts.json) | Original source scopes, log hashes, passing and failing counts | Exact Git blob at the pinned revision |

The completed [migration plan](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/superpowers/plans/2026-12-07-p111-antigravity.md) and [R1 closure plan](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/superpowers/plans/2026-12-08-p111-r1-closeout.md) retain their original checklists and historical constraints. The cleanup checkpoint's path inventory describes that original tree.

All evidence manifests remain byte-identical proof assets. The four historical manifests above describe files in the pinned source tree; validate them against an extracted archive, rather than the partial receipt directories at HEAD. The other three manifests still cover the retained R2, closeout and main-integration bundles. Together the seven manifests contain 118 entries.

The closeout and integration records retain checks made at their named revisions. In particular, [structural-verification.json](main-integration/structural-verification.json) records the `fb1150c0812ce7bc8f151c8214bb5648f281b7f0` integration candidate, its 109 byte-identical accepted files and then-local link checks. Its unchanged snapshot does not report a check of this later archival tree. The complete original bytes remain at the pinned commit.

## Offline verification

Run from a clone containing the pinned commit. Extract into a fresh temporary directory so the original relative paths, three PNGs and all manifests stay together:

```sh
archive_commit=dcd0b05d277434c898e26be45b9ad8d0d4d69100
archive_root=$(mktemp -d)
git archive "$archive_commit" docs/evidence/111-gemini-cli-to-antigravity-acp-migration docs/superpowers/plans/2026-12-07-p111-antigravity.md docs/superpowers/plans/2026-12-08-p111-r1-closeout.md | tar -xf - -C "$archive_root"
(cd "$archive_root/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/r1" && shasum -a 256 -c SHA256SUMS)
```

Run the other `SHA256SUMS` checks from their respective extracted directories. For each JSON manifest, compare the extracted file at `path` with its exact `bytes` and `sha256` values. A single original file is also available with `git show "$archive_commit:<original-repository-path>"`; the original manifest supplies its expected digest. Normal screenshot links open the immutable GitHub blob page.
