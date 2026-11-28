# packages/ —— 发布产物（仓库内分发）

这里是 `scripts\build-release.ps1` 产生的**发布包副本**，方便从仓库直接下载，
不必依赖 GitHub Release 的附件通道。

```powershell
# 下载（把 v0.1.0 换成你要的 tag）
#   https://github.com/LinXinJi/toolkit/raw/v0.1.0/packages/toolkit-0.1.0-win64-portable.zip
# 校验
Get-FileHash .\toolkit-0.1.0-win64-portable.zip -Algorithm SHA256
# 与同目录 SHA256SUMS.txt 比对
```

解压到任意目录 → 双击 `toolkit-gui.exe` 即可；详见
[docs/06-tutorial.md §2](../docs/06-tutorial.md) 与 [发布说明](../docs/release-notes-v0.1.0.md)。

## 为什么产物放在仓库里？

GitHub Release 的**附件**上传走 `uploads.github.com`。在只能经本机加速器访问 GitHub 的环境里
（`github.com` / `api.github.com` 可代理，`uploads.github.com` 返回 502，直连真实 IP 被墙），
`gh release upload` 无法完成，所以改为把同一份 zip 提交进仓库，用 **raw 直链**分发——
对下载者没有任何区别。

同时这也让每个 tag 都**自带**对应产物：拿到 tag 就拿到了能跑的包，不依赖任何外部资产通道。

## 约定

- 文件由 `build-release.ps1` 自动生成/覆盖，**不要手改**。
- 每个 release 只保留一份 `toolkit-<版本>-win64-portable.zip` + `SHA256SUMS.txt`；
  仓库体积会随版本线性增长（每版约 5 MB），介意时在发布后删掉旧版本的文件。
- 二进制不进 LFS（本项目不用 LFS，避免依赖 `git-lfs` 与额外域名）。
