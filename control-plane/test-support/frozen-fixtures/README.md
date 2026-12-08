# Complete historical fixtures

`sources/` owns the complete captured legacy catalog and raw MCP exchange.
Readable YAML anchors share identical collections; they do not project or compile
new catalog data. `sha256.json` pins the exact original JSON bytes, including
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
