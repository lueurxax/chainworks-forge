# Complete historical fixtures

`sources/` owns the complete captured `legacy-catalog-v2.yaml` and
`mcp-2025-06-18.yaml` sources for `domain`, `workflow`, and `engine` tests.
Readable YAML anchors share identical collections. Versioned
`legacy_captures_frozen_templates_v1` envelopes additionally use `$use`,
`$replace`, and ordered `$include` expansion. Each envelope owns one complete
capture and its frozen definitions; neither projects nor compiles new catalog
data. Ordinary intentional recapture writes uncompressed YAML and preserves the
other source owner. `sha256.json` pins the exact original JSON bytes, including
object order, Unicode escaping, and final-newline conventions.

The crate's build script restores both original JSON paths before `domain`,
`workflow`, and `engine` tests compile. Missing warm outputs are watched too.
Outside Cargo, run `scripts/materialize-frozen-fixtures` from any directory;
the existing historical MCP Python command also bootstraps the raw capture.

For an intentional legacy recapture, run the existing ignored
`regenerate_security_prepush_compatibility_fixtures` test with its explicit
historical workflow/catalog environment variables. Its `record_legacy` call
validates the new bytes and YAML roundtrip, saves source and pin, then allows
golden prompts to be written. Review all source, pin and golden changes together.
An identical capture preserves existing anchors. Normal builds never repin.
