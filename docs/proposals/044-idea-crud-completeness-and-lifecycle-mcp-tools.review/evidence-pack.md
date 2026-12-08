# P044 R2 readiness evidence

The 17 April 2026 inventory covered code and documents in the dirty worktree at `bf06b30f4a6c439dc046410756b9d18a972b25b2`. It supplied the evidence for the [R2 readiness verdict](proposal-readiness-review.md). The reviewers collected no runtime or external evidence.

| Evidence from the reviewed tree | Effect on readiness |
|---|---|
| The run-start command inserted a run and set the idea to Active. The proposed generic status update could clear `archived_at`. | The idea-only status matrix omitted an existing writer. |
| Archive checked for active runs separately from writing the status. | A concurrent start could leave a nonterminal run on an archived idea. |
| The domain-model description used SwiftData vocabulary. Rust lifecycle, workspace, MCP authorization and gates had separate owners. | Each owner needed to be cited, along with a compatibility decision for `IdeasList`. |

[P044 R3](../044-idea-crud-completeness-and-lifecycle-mcp-tools.md) specifies the revised guards, capability compatibility and their tests. Use the original inventory to trace an R2 finding to the code, assumptions and file locations that the reviewers inspected.

[Full R2 evidence inventory and failure matrix](https://github.com/lueurxax/chainworks-forge/blob/2708074a04a87c6185294624bf31ba4035cb019f/docs/proposals/044-idea-crud-completeness-and-lifecycle-mcp-tools.review/evidence-pack.md)
