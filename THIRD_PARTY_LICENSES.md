# 第三方依赖与许可证清单

本清单由 `cargo metadata --format-version 1` 依据 `Cargo.lock` 生成（与 v1.0.0 源码树一致），列出 AppTimeTracker 直接与传递依赖的版本、许可证标识与上游仓库。

- 本项目自身以 **MIT OR Apache-2.0** 双许可发布（见 `LICENSE-MIT`、`LICENSE-APACHE`）。
- 下表依赖均为宽松/兼容许可证（MIT、Apache-2.0、BSD-2-Clause、Unlicense、Unicode-3.0 等），不含要求开源衍生作品的强著佐权许可证；其中 `r-efi`、`linux-raw-sys`、`rustix` 等带多许可选项，本项目按 MIT 或 Apache-2.0 选项使用，且这些 crate 仅用于非 Windows 目标，不进入 Windows 发行二进制。
- `libsqlite3-sys` 内嵌的 SQLite 内核为公共领域（Public Domain，https://www.sqlite.org/copyright.html）。
- `unicode-ident` 含 Unicode-3.0 数据许可（宽松，与 MIT/Apache-2.0 兼容）。
- NSIS（仅用于构建安装包，不随源码分发，也不链接进可执行文件）遵循 zlib/libpng 风格许可。

| crate | 版本 | 直接依赖 | 许可证（crate 声明） | 上游仓库 |
|---|---|---|---|---|
| ahash | 0.8.17 |  | MIT OR Apache-2.0 | https://github.com/tkaitchuck/ahash |
| bitflags | 2.13.4 |  | MIT OR Apache-2.0 | https://github.com/bitflags/bitflags |
| bumpalo | 3.20.4 |  | MIT OR Apache-2.0 | https://github.com/fitzgen/bumpalo |
| cc | 1.16.0 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/cc-rs |
| cfg-if | 1.0.5 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/cfg-if |
| equivalent | 1.0.3 |  | Apache-2.0 OR MIT | https://github.com/indexmap-rs/equivalent |
| errno | 0.3.15 |  | MIT OR Apache-2.0 | https://github.com/lambda-fairy/rust-errno |
| fallible-iterator | 0.3.0 |  | MIT/Apache-2.0 | https://github.com/sfackler/rust-fallible-iterator |
| fallible-streaming-iterator | 0.1.9 |  | MIT/Apache-2.0 | https://github.com/sfackler/fallible-streaming-iterator |
| fastrand | 2.5.0 |  | Apache-2.0 OR MIT | https://github.com/smol-rs/fastrand |
| find-msvc-tools | 0.1.18 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/cc-rs |
| futures-core | 0.3.34 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| futures-task | 0.3.34 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| futures-util | 0.3.34 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| getrandom | 0.4.4 |  | MIT OR Apache-2.0 | https://github.com/rust-random/getrandom |
| hashbrown | 0.14.5 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/hashbrown |
| hashbrown | 0.17.2 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/hashbrown |
| hashlink | 0.9.1 |  | MIT OR Apache-2.0 | https://github.com/kyren/hashlink |
| indexmap | 2.15.0 |  | Apache-2.0 OR MIT | https://github.com/indexmap-rs/indexmap |
| itoa | 1.0.19 |  | MIT OR Apache-2.0 | https://github.com/dtolnay/itoa |
| js-sys | 0.3.109 |  | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/js-sys |
| libc | 0.2.192 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/libc |
| libsqlite3-sys | 0.30.1 |  | MIT | https://github.com/rusqlite/rusqlite |
| linux-raw-sys | 0.12.1 |  | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://github.com/sunfishcode/linux-raw-sys |
| memchr | 2.8.4 |  | Unlicense OR MIT | https://github.com/BurntSushi/memchr |
| once_cell | 1.21.4 |  | MIT OR Apache-2.0 | https://github.com/matklad/once_cell |
| pin-project-lite | 0.2.19 |  | Apache-2.0 OR MIT | https://github.com/taiki-e/pin-project-lite |
| pkg-config | 0.3.34 |  | MIT OR Apache-2.0 | https://github.com/rust-lang/pkg-config-rs |
| proc-macro2 | 1.0.113 |  | MIT OR Apache-2.0 | https://github.com/dtolnay/proc-macro2 |
| quote | 1.0.47 |  | MIT OR Apache-2.0 | https://github.com/dtolnay/quote |
| r-efi | 7.2.0 |  | MIT OR Apache-2.0 OR LGPL-2.1-or-later | https://github.com/r-efi/r-efi |
| rusqlite | 0.32.1 | 是 | MIT | https://github.com/rusqlite/rusqlite |
| rustix | 1.1.7 |  | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | https://github.com/bytecodealliance/rustix |
| rustversion | 1.0.23 |  | MIT OR Apache-2.0 | https://github.com/dtolnay/rustversion |
| serde | 1.0.230 | 是 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| serde_core | 1.0.230 |  | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| serde_derive | 1.0.230 |  | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| serde_json | 1.0.158 | 是 | MIT OR Apache-2.0 | https://github.com/serde-rs/json |
| serde_spanned | 0.6.9 |  | MIT OR Apache-2.0 | https://github.com/toml-rs/toml |
| shlex | 2.0.1 |  | MIT OR Apache-2.0 | https://github.com/comex/rust-shlex |
| slab | 0.4.12 |  | MIT | https://github.com/tokio-rs/slab |
| smallvec | 1.16.7 |  | MIT OR Apache-2.0 | https://github.com/smallvec/smallvec |
| syn | 2.0.119 |  | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| syn | 3.0.14 |  | MIT OR Apache-2.0 | https://github.com/dtolnay/syn |
| tempfile | 3.27.0 | 是 | MIT OR Apache-2.0 | https://github.com/Stebalien/tempfile |
| tokio | 1.55.1 |  | MIT | https://github.com/tokio-rs/tokio |
| toml | 0.8.23 | 是 | MIT OR Apache-2.0 | https://github.com/toml-rs/toml |
| toml_datetime | 0.6.11 |  | MIT OR Apache-2.0 | https://github.com/toml-rs/toml |
| toml_edit | 0.22.27 |  | MIT OR Apache-2.0 | https://github.com/toml-rs/toml |
| toml_write | 0.1.2 |  | MIT OR Apache-2.0 | https://github.com/toml-rs/toml |
| unicode-ident | 1.0.27 |  | (MIT OR Apache-2.0) AND Unicode-3.0 | https://github.com/dtolnay/unicode-ident |
| uuid | 1.30.1 | 是 | Apache-2.0 OR MIT | https://github.com/uuid-rs/uuid |
| vcpkg | 0.2.15 |  | MIT/Apache-2.0 | https://github.com/mcgoo/vcpkg-rs |
| version_check | 0.9.5 |  | MIT/Apache-2.0 | https://github.com/SergioBenitez/version_check |
| wasm-bindgen | 0.2.132 |  | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen |
| wasm-bindgen-macro | 0.2.132 |  | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/macro |
| wasm-bindgen-macro-support | 0.2.132 |  | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/main/crates/macro-support |
| wasm-bindgen-shared | 0.2.132 |  | MIT OR Apache-2.0 | https://github.com/wasm-bindgen/wasm-bindgen/tree/master/crates/shared |
| windows | 0.58.0 | 是 | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_aarch64_gnullvm | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_aarch64_msvc | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_i686_gnu | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_i686_gnullvm | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_i686_msvc | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_x86_64_gnu | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_x86_64_gnullvm | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows_x86_64_msvc | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-core | 0.58.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-implement | 0.58.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-interface | 0.58.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-link | 0.101.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-link | 0.2.1 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-result | 0.2.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-strings | 0.1.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-sys | 0.101.0 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-sys | 0.61.2 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| windows-targets | 0.52.6 |  | MIT OR Apache-2.0 | https://github.com/microsoft/windows-rs |
| winnow | 0.7.15 |  | MIT | https://github.com/winnow-rs/winnow |
| zerocopy | 0.8.66 |  | BSD-2-Clause OR Apache-2.0 OR MIT | https://github.com/google/zerocopy |
| zerocopy-derive | 0.8.66 |  | BSD-2-Clause OR Apache-2.0 OR MIT | https://github.com/google/zerocopy |
| zmij | 1.0.23 |  | MIT | https://github.com/dtolnay/zmij |
