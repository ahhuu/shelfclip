# GitHub Actions CI 配置（待启用）

> 状态：**尚未启用**。当前 GitHub App 集成没有 Workflows 权限，无法通过 API 写入 `.github/workflows/` 目录（返回 403）。请仓库所有者用下面任一方式启用，启用后可删除本文件：
>
> 1. **网页手动添加（最快）**：在 GitHub 仓库页点 `Actions` → `New workflow` → `set up a workflow yourself`，将下方 YAML 全文粘贴进去，文件名改为 `ci.yml`，提交到 `main`。
> 2. **本地提交**：把下方内容保存为 `.github/workflows/ci.yml` 后 `git add` / `commit` / `push`。
> 3. 给 Muse GitHub App 授予 Workflows 权限后，让 Agent 重新提交。

## ci.yml 全文

```yaml
name: CI

on:
  push:
    branches: [main]
  pull_request:
    branches: [main]

permissions:
  contents: read

concurrency:
  group: ci-${{ github.ref }}
  cancel-in-progress: true

jobs:
  build-and-test:
    # ShelfClip 是 Windows 应用（依赖 Win32 / WebView2），CI 必须跑在 Windows 上。
    # windows-latest 自带 WebView2 运行时与 MSVC 工具链，Tauri v2 的 cargo test 可直接运行。
    runs-on: windows-latest
    timeout-minutes: 30
    steps:
      - name: Checkout
        uses: actions/checkout@v4

      - name: Setup Node.js
        uses: actions/setup-node@v4
        with:
          node-version: 20
          cache: npm

      - name: Setup Rust
        uses: dtolnay/rust-toolchain@stable

      - name: Cache Cargo build artifacts
        uses: Swatinem/rust-cache@v2
        with:
          workspaces: src-tauri

      - name: Install frontend dependencies
        run: npm ci

      - name: Frontend typecheck and build
        # package.json 中 build = tsc --noEmit && vite build
        run: npm run build

      - name: Rust unit tests
        run: cargo test --manifest-path src-tauri/Cargo.toml
```

## 说明与未验证项

- `windows-latest` 镜像自带 WebView2 运行时、MSVC 与 Windows SDK，Tauri v2 的 `cargo test` 一般无需额外安装步骤；但本配置**尚未在 GitHub Actions 上实际跑过**，首次运行请留意：Rust 依赖首次编译较慢（已加 rust-cache 缓解）、`npm ci` 要求 `package-lock.json` 与 `package.json` 同步。
- CI 只做前端类型检查+构建与 Rust 单元测试，不打包安装包、不跑性能回归（`perf:regression` 依赖真实桌面环境，不适合 CI）。
