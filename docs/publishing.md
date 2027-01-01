# Publishing

Releases are Git tags of this repository. The crate is not on crates.io and `publish = false` prevents an accidental upload.

The `wrpl` name on crates.io belongs to an unrelated project. This crate therefore uses the WRPL 0.3.0 parser from its Git tag. Cargo drops the Git source when it packages a crate. It then looks for `wrpl` 0.3.0 on crates.io, finds only the unrelated project and fails.

## Plan for crates.io

1. WRPL publishes its parser as `wrpl-parser` in a new version. Its library keeps the name `wrpl`.
2. This crate depends on that version with `wrpl = { package = "wrpl-parser", version = "..." }`. No Rust code changes.
3. `publish = false` is removed and `wrpl-reconstruct` is published.

The package does not contain the README image. crates.io loads it from `repository`.

The names `wrpl-parser` and `wrpl-reconstruct` are not reserved.
