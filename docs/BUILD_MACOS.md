# 构建 macOS 版

目标为 Apple Silicon、macOS 14.4 或更高版本。安装 Xcode 命令行工具和 Rust 稳定版，在项目根目录执行以下命令。

```sh
rustup target add aarch64-apple-darwin
bash scripts/build_macos.sh --dist dist-macos
```

脚本编译桌面和核心程序，从项目复制字体、图标和许可证，生成应用包，执行本地临时签名并验证，最后生成 ZIP 和 SHA-256 校验文件。不读取工作区的识别资源。首次使用需允许系统音频采集，并在应用内选择资源。

使用 --no-package 仅生成应用包。--skip-sign 仅供开发，同时停用打包。--skip-build 复用现有程序，请先确认其对应当前源码。--no-icon 跳过图标转换。若同名 ZIP 已存在，使用新的 --dist 目录。脚本不执行 Developer ID 签名或公证。

此入口已在 Windows 做过 Rust 目标检查和 shell 语法检查，尚未在 Mac 实机验证签名、采集与运行。
