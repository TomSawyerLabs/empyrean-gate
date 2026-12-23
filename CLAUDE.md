# Agent notes

The README is the project documentation; read its Development section first.

## Verifying Rust changes

Verify Rust changes before committing instead of letting them ride on the CI Checks run.
Compile on the Linux build host with `rbuild` (the `sentinel-build` skill), from the repo root:

```sh
rbuild -- 'mkdir -p dist && cd src-tauri && PATH=/usr/lib/llvm-21/bin:$PATH XWIN_ACCEPT_LICENSE=true cargo xwin check --locked --all-targets --target x86_64-pc-windows-msvc'
rbuild -- 'cd crates && cargo test'
```

The app is checked for Windows there because the host has no GTK, webkit2gtk, D-Bus or ALSA:
a plain `cargo check` in `src-tauri` fails. For the same reason the app's own tests run on
this machine, in `src-tauri`: `cargo test --lib`, and `cargo test --bin engine-smoke`. Without
`rbuild`, run everything here: `cargo check --all-targets` takes about a minute incrementally.

The repo does not conform to default `cargo fmt` or `clippy`, and neither is enforced. Don't
reformat or lint-fix code you didn't otherwise change.

## Pushing and releases

Pushing `master` is fine. A version tag is different: it cuts a release that running gates
update themselves to, so ask before tagging, especially near a show.
