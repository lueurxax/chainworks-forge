# September 2026 engineering reports

The [Xcode integration record](xcode-headless-completion-2026-09-20.md) summarizes the trusted-local implementation and records the outstanding installed-host checks. The [raw evidence index](xcode-headless-historical-captures.md) identifies the original captures. The [September 21 investigation](blocked-runs-root-causes-2026-09-21.md) and [September 28 triage](blocked-runs-triage-2026-09-28.md) preserve run-level findings and open holds from that period.

Each link below opens the original report at commit `d27fb8f9ee31aad843624a369c09f2214300a508`. Hashes cover the complete Markdown bytes. To read and verify a report offline in a clone containing that commit, substitute its filename in the following commands.

```sh
report=docs/evidence/xcode-headless-i1-live-2026-09-19.md
git show "d27fb8f9ee31aad843624a369c09f2214300a508:$report"
git show "d27fb8f9ee31aad843624a369c09f2214300a508:$report" | shasum -a 256
```

| Original report | SHA-256 |
| --- | --- |
| [xcode-headless-mcp-research-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-mcp-research-2026-09-19.md) | `c5b68528bdb54af0b8a17afbc2061094b7d68756cba6fdb8c58698bc99a8c5d7` |
| [xcode-headless-review-response-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-review-response-2026-09-19.md) | `6162738d4c9cfddf675a3486ddb66c648c20e8c37c26afc12942e02fed105a43` |
| [xcode-headless-i1-review-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-i1-review-2026-09-19.md) | `66bd6de181e1651f39e0e1bd5f0ae9d85ed4365f37d34e4c3eb166582bdd5a1c` |
| [xcode-headless-i1-offline-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-i1-offline-2026-09-19.md) | `85d3aeeba839d98edef90ea94cc3b99edb1e0b3a0e2322d47ed007dbdeebdbf9` |
| [xcode-headless-i1-live-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-i1-live-2026-09-19.md) | `fa26ce462913c1be72538704e5a48ddaa4853e3174a1df14668f110419bab3c4` |
| [xcode-headless-offline-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-offline-2026-09-19.md) | `546424e64abb9ab87d4492bd39bcf1354b1c6269b8a067d023c648d5af57aec2` |
| [xcode-headless-offline-review-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-offline-review-2026-09-19.md) | `444a40e12e4a2d9968e9df89f800d710ba0351203bfb9e6d09c0fd8212ee9112` |
| [xcode-headless-journal-integration-2026-09-20.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-journal-integration-2026-09-20.md) | `8b82a9c0ae705de7969ffadc3babbbdcc7c29b81a98d4b7d8012e9216f5cc521` |
| [xcode-headless-journal-review-2026-09-20.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-journal-review-2026-09-20.md) | `3dc23e8ca46998110dfc5d2a869e50a41481e9cf36c9e94d9d31ccc59893175f` |
| [xcode-headless-trusted-runtime-2026-09-20.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/xcode-headless-trusted-runtime-2026-09-20.md) | `08b2c3a5f2833b22b8d3c150338a490be65571fe6228d3e33b0ff4dff7390497` |
| [host-interruption-active-prompt-finalization-2026-09-07.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/host-interruption-active-prompt-finalization-2026-09-07.md) | `e59a9598f23a76aa593e04e9a05d7998325d87cb87e638f664199629cd9e1a8d` |
| [frozen-worktree-strategy-retry-2026-09-19.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/frozen-worktree-strategy-retry-2026-09-19.md) | `947f9ab68f5e44c86962ef6ac67a76bc6495a760f7b0fe107b989e18e638bcab` |
| [project-trust-admission-fix-2026-09-21.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/project-trust-admission-fix-2026-09-21.md) | `5e6a1f9a0bf676c956c4e30365c8d26d0f348eb1d82fa55d7f205aa1c3439aa8` |
| [project-trust-live-retry-2026-09-21.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/project-trust-live-retry-2026-09-21.md) | `f08435db96a8368f8fab5d07463898d5fa8c6e7a19ebb39a89a478eeda3c077b` |
| [blocked-runs-triage-2026-09-20-evening.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/blocked-runs-triage-2026-09-20-evening.md) | `4a2b926026c34cf56c2dee85eedd9930abc16d0b1b533d7a9ce3dee80b37563f` |
| [blocked-runs-triage-2026-09-22.md](https://github.com/lueurxax/chainworks-forge/blob/d27fb8f9ee31aad843624a369c09f2214300a508/docs/evidence/blocked-runs-triage-2026-09-22.md) | `3b5eda95f0f178df2364f7984671d0116db66ccf09c9e62a6f26e9e2d3c184aa` |
