# 版本发布

1. 修改 `Cargo.toml` 的包版本，同步 `Cargo.lock` 中的 veyrasub 版本。在 `CHANGELOG.md` 顶部写入对应的二级版本标题和更新内容。
2. 在有 Python 3.11 或更新版本的开发环境运行 `python scripts/release_check.py v0.6.4`，版本号随本次发布替换。检查覆盖标签、Cargo.toml、Cargo.lock 和最新更新记录。追加 ZIP 路径后同时检查包内文件、更新记录与同目录下的校验文件。该脚本只在开发和发版校验阶段需要 Python。
3. 在 GitHub Actions 的 Release 工作流选择手动运行，可构建并下载两端的 ZIP 和校验文件，不发布。Windows 使用 `scripts/package_windows.ps1`，macOS 使用 `scripts/build_macos.sh`。两端构建不需要外部识别资源。
4. 仅当准备正式发布时，才向远端推送与包版本完全匹配的 `vX.Y.Z` 标签。标签触发后，格式检查、Clippy、测试和 cargo audit 全部通过后才会打包。两端均构建、核对版本、校验 ZIP 和 SHA-256 成功才会创建 GitHub Release。发布任务需要仓库允许 GitHub Actions 写入 contents。已有同名发布不会被覆盖。

macOS 产物为 Apple Silicon 应用，使用临时签名。Developer ID 签名与公证需要另行配置证书和凭据。
