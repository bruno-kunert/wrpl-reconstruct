# Third-party notices

Original wrpl-reconstruct material is available under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. That choice does not relicense dependencies. This source distribution contains no third-party source code, fonts, scripts or game assets. Cargo obtains the following packages from their publishers, in the versions pinned in `Cargo.lock`.

| Package | Version | Declared license |
|---|---|---|
| [wrpl](https://github.com/bruno-kunert/wrpl/tree/v0.2.0) | 0.2.0 | MIT OR Apache-2.0 |
| [adler2](https://crates.io/crates/adler2/2.0.1) | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| [cfg-if](https://crates.io/crates/cfg-if/1.0.5) | 1.0.5 | MIT OR Apache-2.0 |
| [crc32fast](https://crates.io/crates/crc32fast/1.5.6) | 1.5.6 | MIT OR Apache-2.0 |
| [flate2](https://crates.io/crates/flate2/1.1.11) | 1.1.11 | MIT OR Apache-2.0 |
| [miniz_oxide](https://crates.io/crates/miniz_oxide/0.9.1) | 0.9.1 | MIT OR Zlib OR Apache-2.0 |
| [ruzstd](https://crates.io/crates/ruzstd/0.9.1) | 0.9.1 | MIT |
| [simd-adler32](https://crates.io/crates/simd-adler32/0.3.10) | 0.3.10 | MIT |
| [twox-hash](https://crates.io/crates/twox-hash/2.1.5) | 2.1.5 | MIT |

`wrpl` is the only direct runtime dependency. `ruzstd` is also a direct development dependency that encodes synthetic recordings. A binary distribution must include the license texts of the packages it links.

WRPL lists the public references behind the format description in its [provenance](https://github.com/bruno-kunert/wrpl/blob/v0.2.0/docs/provenance.md). War Thunder and Gaijin are names of their respective rights holders and appear only to identify the format and its origin.
