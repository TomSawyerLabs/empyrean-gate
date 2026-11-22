# Agent notes

The README is the project documentation; read its Development section first.

## Verifying Rust changes

The Rust toolchain works locally. Verify Rust changes here before committing instead of
letting them ride on the CI Checks run:

```sh
cd src-tauri
cargo check --all-targets
cargo test --lib
```

`cargo test --bin engine-smoke` also runs locally. Debug builds take about a minute
incrementally.

The repo does not conform to default `cargo fmt` or `clippy`, and neither is enforced. Don't
reformat or lint-fix code you didn't otherwise change.
