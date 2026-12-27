# 第三方声明

VeyraSub 仅使用下列与当前纯 Rust 程序相关的第三方成果；完整许可文本随项目及发布包保留。

## Veyra-LocalizationPlus

本项目沿用 [Veyra-LocalizationPlus](https://github.com/liusihang/Veyra-LocalizationPlus) 的 GameSub 资源格式、识别与字幕条目工作，原作者为 Richard Lew（`@liusihang`），并包含其他上游贡献者的工作。上游项目采用 GNU GPL v3.0；许可全文见 [Veyra-LocalizationPlus-GPL-3.0.txt](Veyra-LocalizationPlus-GPL-3.0.txt)。

当前程序为独立的纯 Rust 实现，不包含上游播放器界面、旧版工作进程或其运行时。

## audfprint

本地指纹与地标分析思路参考 Dan Ellis 的 [audfprint](https://github.com/dpwe/audfprint/tree/cb03ba99feafd41b8874307f0f4e808a6ce34362)（MIT）。许可全文见 [LICENSE-audfprint](LICENSE-audfprint)。

## 字体

界面字体 Noto Sans SC 采用 SIL Open Font License 1.1，见 [NotoSansSC-OFL.txt](NotoSansSC-OFL.txt) 与 [FONT_SOURCE.md](FONT_SOURCE.md)。

## Rust 依赖

各 Rust crate 的许可证文本在打包时由 `scripts/package_windows.ps1` 收集到发布包的 `licenses/rust/` 目录。
