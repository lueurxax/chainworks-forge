# P044 R2 proposal-readiness review

The 17 April 2026 review rated R2 **Red** with high confidence. It inspected the dirty worktree at `bf06b30f4a6c439dc046410756b9d18a972b25b2` and collected no runtime evidence. Architecture and reliability were red, security amber and performance green. Product was unscored.

| Finding in R2 | Decision in the revised draft |
|---|---|
| P044-CRIT-01. Starting a run could activate a Draft or Archived idea and clear `archived_at`. | R3 restricts start to Active ideas. A valid update promotes Draft, and unarchive restores Archived to Active. |
| P044-HIGH-02. Archive eligibility and run creation could race. | R3 requires atomic archive eligibility and a compatible start guard, with a concurrent archive/start test. |
| P044-MED-03. The SwiftData status vocabulary was insufficient for Rust lifecycle changes. | R3 cites the lifecycle, workspace, northbound authorization and test-gate contracts. |
| P044-MED-04. Renaming `IdeasList` could break serialized callers. | R3 requires compatibility for the old capability name. |

R2 called for another readiness review after the corrections. [P044 R3](../044-idea-crud-completeness-and-lifecycle-mcp-tools.md) remains Draft and proposes `proposal-044-ideas` as its acceptance gate. The [R2 source inventory](evidence-pack.md) records the basis for these findings.

[Full R2 review, severity ratings, acceptance criteria and follow-up questions](https://github.com/lueurxax/chainworks-forge/blob/2708074a04a87c6185294624bf31ba4035cb019f/docs/proposals/044-idea-crud-completeness-and-lifecycle-mcp-tools.review/proposal-readiness-review.md)
