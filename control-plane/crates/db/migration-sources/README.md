# Historical SQL sources

Cargo materializes the files listed in `sha384.txt` at their original paths in
`../migrations/`. The manifest pins the exact SQLx checksum of every historical
migration. Shared fragments and the common fence body retain the original bytes.

`-- @include` inserts one frozen fragment. `-- @fence` records its original
trigger name, event and table, followed by its unchanged WHERE predicate. Four
nonuniform fence triggers remain explicit SQL.

For SQL inspection or external migration tooling, materialize from the workspace.

```sh
../scripts/cargo-managed run --locked -p db --bin materialize-migrations
```

Run the command from `control-plane/`; from the repository root use
`scripts/cargo-managed run --manifest-path control-plane/Cargo.toml --locked -p db --bin materialize-migrations`.
