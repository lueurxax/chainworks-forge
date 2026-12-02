# P045 initial proposal-readiness review

The 17 April 2026 review rated the original draft **Red** with high confidence and complete repo-local evidence. It inspected a dirty worktree at `bf06b30f4a6c439dc046410756b9d18a972b25b2`. Architecture, reliability and security were red, performance green and product amber. The review collected no runtime evidence.

| Finding | Correction specified in R2 |
|---|---|
| ARCH-045-01, ARCH-045-02. Resume and agent retry depended on missing durable state. | Specify the resume cursor, retry lineage and executor ownership of the new attempt. |
| REL-045-03. Skipping a stage could bypass workflow and artifact guards. | Define skip policy and its transition checks. |
| SEC-045-04, TEST-045-05. MCP authorization, discovery and the proof lane were ambiguous. | Define capabilities and namespace registration, and allocate `proposal-045-recovery`. |
| READY-045-06. Read-only suggestions and evidence had contradictory journal and ranking contracts. | Journal the four mutating commands. Read evidence directly and rank suggestions deterministically. |
| SEC-045-07. Approval re-arm had no loop bound or durable lineage. | Track approval lineage and limit re-arm to once per stage attempt. |

[P045 R2](../045-run-recovery-and-granular-retry-mcp-tools.md) remains Draft. It owns the proof obligations for the revised contract. The original [evidence pack](evidence-pack.md) describes the code examined during this review.

[Full initial review, severity ratings and acceptance criteria](https://github.com/lueurxax/chainworks-forge/blob/2708074a04a87c6185294624bf31ba4035cb019f/docs/proposals/045-run-recovery-and-granular-retry-mcp-tools.review/proposal-readiness-review.md)
