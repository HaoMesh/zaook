# zaook-web

zaook 面板前端：NSH 0.12.0 纯 Rust Web / WASM 应用，入口为 `src/lib.rs` 中的 `App`，应用元数据见 `nsh.json`。打包产物由后端 `rust-embed` 内嵌进单个 `zaook-server` 二进制。

常用命令（在仓库根目录执行）：

```sh
nsh package crates/zaook-web --target web     # 打包前端到 .nsh/out/zaook
nsh run --target web --port 8790 --auto-reload crates/zaook-web   # 前端热更新开发
cargo test -p zaook-web --lib                  # 前端单元测试
cargo clippy -p zaook-web --lib --target wasm32-unknown-unknown -- -D warnings
```

构建、测试与部署的完整说明见仓库根目录 [README](../../README.md)。
