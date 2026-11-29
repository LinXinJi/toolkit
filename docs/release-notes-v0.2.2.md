# Toolkit v0.2.2 —— 便携版（重要修复：请更新）

> **v0.2.0 / v0.2.1 的安装包是"开发模式"构建，会去连 `127.0.0.1:1420`（Vite），
> 所以在没开开发服务器的机器上双击只会看到「无法访问此页面 / 无法连接」。**
> 本版修好了，请用这个版本。

---

## 下载与安装

```text
https://github.com/LinXinJi/toolkit/raw/v0.2.2/packages/toolkit-0.2.2-win64-portable.zip
```

解压到任意目录（例如 `D:\Toolkit`）→ 双击 `toolkit-gui.exe`。

- **从 0.2.0/0.2.1 更新**：关掉 GUI → 用 zip 解压覆盖（`-Force`）→ `data\` 不会被覆盖
- **校验**：`packages\SHA256SUMS.txt`（`Get-FileHash -Algorithm SHA256`）

```powershell
powershell -Command "Expand-Archive .\toolkit-0.2.2-win64-portable.zip D:\Toolkit -Force"
D:\Toolkit\toolkit.exe doctor
```

---

## 本版修复

### 双击 exe 提示「无法访问此页面 / 无法连接」

**根因**：Tauri 2 用 cargo 特性 `custom-protocol` 区分发布模式与开发模式：

```rust
// tauri 2 源码
pub const fn is_dev() -> bool { !cfg!(feature = "custom-protocol") }
```

我们的 `src-tauri/Cargo.toml` 从未声明这个特性，所以**即使 `cargo build --release`**，
打出来的二进制仍然处于 dev 模式：WebView 不加载内嵌资源，而是去访问 `build.devUrl`
（`http://127.0.0.1:1420`）。开发机上 Vite 开着所以一切正常，用户机器上就只有一个错误页。

**修法**：

- `src-tauri/Cargo.toml` 增加 `custom-protocol = ["tauri/custom-protocol"]`
- `scripts\build-release.ps1` 的编译命令改为 `cargo build --release --features custom-protocol`
- 验证方式（可复现）：在 1420 上放一个哑 TCP 监听器，启动 exe —— 发布模式**不会**连它；
  旧的 0.2.1 包会连上。

### 另一处（0.2.1 已发布，本版一并带上）

- 「左栏显示 1826 条待确认、点进去是空的」：加筛选条（搜索词/类型一旦生效就显形），
  空状态改成「有 N 条，但当前筛选一条都不剩」+ 清除按钮
- debug 构建缺 Vite 时弹原生对话框说明原因（不再白窗）

---

## 已知问题

- 便携包未签名：首次运行会被 SmartScreen 拦一次
- 没有安装程序（NSIS/MSI），只发便携 zip
- `crates/store/tests/m0.rs::fts_is_updated_on_rename` 为已知红灯（分析见 docs/03）
- 配置文件不支持在应用内编辑（改前请先拍快照）

## 关于分发方式

Release 附件走 `uploads.github.com`，在只能经加速器访问 GitHub 的环境里传不上去，
所以产物提交在仓库 `packages\`，用 raw 直链分发。详见 [packages/README.md](../packages/README.md)。
