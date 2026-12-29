# Contributing

- Report only recorded observations. Do not infer causes, player deaths or AI control.
- Give a value whose meaning is unknown a neutral name and keep it raw.
- Wire decoding belongs in [WRPL](https://github.com/bruno-kunert/wrpl), not in this crate.
- Do not contribute recordings, reports of real matches, identifying values, game assets, decompiled code or excerpts from sources without a compatible license.
- Tests must use synthetic recordings and assert behavior that a user of the library, CLI or report can observe.

## Required checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --all-features
cargo +1.89.0 check --locked --all-targets --all-features
cargo test --locked
cargo test --locked --all-features
cargo build --release --locked --all-features
```

The [CI workflow](.github/workflows/ci.yml) runs them on Linux and runs the tests and the release build on Windows.
