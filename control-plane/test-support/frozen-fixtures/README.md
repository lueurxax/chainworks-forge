# Complete historical fixtures

`sources/` owns the complete captured legacy catalog and raw MCP exchange.
Readable YAML anchors share identical collections. Versioned
`legacy_captures_frozen_templates_v1` envelopes additionally use the same `$use`,
`$replace` and ordered `$include` expansion as the operator-readback source below.
Each envelope owns one complete capture and its frozen definitions; neither
projects nor compiles new catalog data. Ordinary intentional recapture writes
uncompressed YAML and preserves the other source owner. `sha256.json` pins the
exact original JSON bytes, including
object order, Unicode escaping and final-newline conventions.

The crate's build script restores both original JSON paths before domain,
workflow and engine tests compile. Missing warm outputs are watched too.
Outside Cargo, run `scripts/materialize-frozen-fixtures` from any directory;
the existing historical MCP Python command also bootstraps the raw capture.

For an intentional legacy recapture, run the existing ignored
`regenerate_security_prepush_compatibility_fixtures` test with its explicit
historical workflow/catalog environment variables. Its `record_legacy` call
validates the new bytes and YAML roundtrip, saves source and pin, then allows
golden prompts to be written. Review all source, pin and golden changes together.
An identical capture preserves existing anchors. Normal builds never repin.

The operator-readback source defines repeated historical records once. `$use`
selects a named base, ordinary fields override existing keys in place, and
`$replace` replaces a dictionary whose shape changes. `$include:<name>` inserts
an ordered field group at that position. Lists replace as complete values.
The 31 definitions own frozen fixture values, never live projection behavior.

The companion layout file preserves original compact containers, Unicode escapes
and final newlines. The companion SHA file pins all 47 output paths. Missing
or corrupt outputs are restored; source or pin errors fail before any write.
All three sources and every output path are watched by the existing build owner.

Run `scripts/materialize-frozen-fixtures` before a manual fixture read or direct
`lint-rollout-contract` or standalone P103 validator call on a fresh checkout.
Both validators remain pure and perform no subprocess execution or auto-repair.
Proposal gates restore fixtures before validating their historical paths. Cargo
dev dependencies restore them before domain, workflow, engine and MCP tests
compile.

To change a retained capture, review source data, layout and byte pins together.
Normal builds never repin. Re-run the owner tests and the consuming proposal
checks after any intentional capture update.
