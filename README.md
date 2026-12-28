# VeyraSub

VeyraSub 是一款用 Rust 编写的本地游戏字幕工具。它从你选定的音频输出设备采集声音，用音频指纹匹配 GameSub 资源库，在游戏画面上叠加电台、音乐歌词、NPC 对话和警察无线电字幕。

**使用前请准备好 GameSub 识别资源。** 识别资源可从 [Veyra LocalizationPlus 2.2.x · v2 发布页](https://github.com/liusihang/Veyra-LocalizationPlus/releases#release-v2.2.x-LocalizationPlus-v2) 按需下载，然后通过软件导入。程序包不含声纹库、字幕库或资源清单，也不会自动下载。只有资源库收录且匹配成功的片段才能显示字幕。程序不会将任意语音转写或在线翻译。

[快速开始](#快速开始) · [识别模式](#识别模式) · [字幕布局与快捷键](#字幕布局与快捷键) · [常见问题](#常见问题) · [从源码构建](#从源码构建)

## 快速开始

以下步骤适用于 **Windows x64 便携版**。解压后即可使用，无需另装其他解释器。macOS 版面向 Apple Silicon 和 macOS 14.4 及以上版本，详见 [macOS 构建说明](docs/BUILD_MACOS.md)。

1. **完整解压** ZIP 到可写目录，保留 `bin` 和 `assets`，双击根目录的 `VeyraSub.exe`。
2. 在「识别资源」卡片点击 **导入 ZIP**，直接选择下载的 LocalizationPlus 数据库压缩包。已有解压好的资源库时，点击 **选择目录**。
3. 在「音频来源」选择游戏实际使用的扬声器或耳机。游戏跟随 Windows 默认设备时，保留「系统默认输出」即可。
4. 在主窗口选择 **游戏模式** 或 **音乐模式**，点击 **启动字幕**。等待已启用的资源加载完成，再播放资源库收录的音频。
5. 点击 **设置** 调整字幕位置和样式。需要继续识别时请最小化主窗口，关闭主窗口会退出程序。

[查看主窗口示例](docs/images/app-main-configured.png) · [查看布局编辑器示例](docs/images/app-editor.png)

### 选择目录还是导入 ZIP？

| 操作 | 会发生什么 | 适合的情况 |
| --- | --- | --- |
| 选择目录 | 保存路径，直接读取原目录，不复制资源 | 已有固定资源库，或希望节省磁盘空间 |
| 导入 ZIP | 在后台解压、校验并安装到应用的 `data\`，保留未选类别 | 初次安装或单独更新某类资源 |

按住 Ctrl（macOS 用 Command）可一次选择电台、音乐、NPC、警频四个 ZIP，每类选一个。警频包会自动重建索引，建议导入前预留至少 10 GiB 空间。请等待资源卡更新后再启动字幕。

例如，清单位于 `D:\GameSub\.distribution\resources.json` 时，在界面选择 **`D:\GameSub`** 即可。程序也支持清单直接位于资源根目录的布局，以及旧版的 `data\GameSub\` 目录。请保留清单引用的索引、数据库和模板之间的相对位置。

> 升级或卸载前，如果使用过「导入 ZIP」，请先备份应用目录内的 `data\`。新版 ZIP 不会补齐这些文件。

## 识别模式

| 模式 | 启用的类别 | 适合的场景 |
| --- | --- | --- |
| 音乐模式 | 电台、音乐 | 主要听电台或看歌词，减少其他通道的查询 |
| 游戏模式 | 电台、音乐、NPC、警频 | 正常游玩时同时关注对话、警察无线电与音乐 |

切换模式或调整类别前，先点击 **停止字幕**。可以直接选择预设，也可以在资源卡片中单独勾选类别，然后重新启动字幕。加载计数只统计本次启用的资源，因此音乐模式显示 `2 / 2` 就表示两类资源均已加载。

### 性能档位与监控

Windows 主窗口底部有两个性能按钮。停止字幕后，点击左侧档位按钮循环切换，点击右侧按钮开关监控。设置自动保存，下次启动字幕时生效。切换档位不会改变已选的识别类别。

| 档位 | 补查策略 |
| --- | --- |
| 均衡（默认） | 混音失配且有明显单侧干扰或反相时补查音乐，警频按积压分级补查 |
| 高精准 | 低积压时增加警频补查，音乐混音失配时扩大左右声道查询范围，可能增加 CPU 占用 |
| 自适应 | 从均衡开始，积压或连续慢查询时降至节能，负载持续降低后恢复均衡 |
| 节能 | 减少无明显线索的警频补查，音乐按连续两个窗口一组间歇补查，保留反相静音保护 |

**性能监控默认关闭。** 开启后，主窗口底部每秒更新音频积压、最近查询耗时、最近 30 次查询的 P95、累计丢帧、核心进程工作集内存、实际档位和各通道状态。P95 表示约 95% 的查询批次耗时在该值以内。丢帧按音频采样帧计数。查询耗时不含界面绘制或设置的字幕延迟。

## 字幕布局与快捷键

打开设置后，可以拖动字幕区域、调整大小，并分别设置字体、颜色、背景和显示延迟。音乐区域显示曲名、歌手和滚动歌词，当前句会高亮。歌词默认显示 3 条，可设为 1–7 条。长句折行时仍按一条歌词计数。

选中**音乐区域**，在工具栏第二行打开 **逐字高亮（估算）**，点击 **保存并关闭**。默认关闭，旧配置沿用整句高亮。开启后，当前句以暖金色渐变填充，原文和译文分别计算进度。程序只使用现有歌词的整句起止时间，遇到拖音、停顿、快速演唱或译文语序变化时可能与演唱不同步。无需更换资源。

| Windows 桌面快捷键 | 功能 |
| --- | --- |
| `Ctrl + Alt + O` | 打开设置编辑器，或将已打开的编辑器置于前台 |
| `Ctrl + Alt + H` | 隐藏或恢复字幕，后台继续识别 |
| `Ctrl + Alt + Q` | 停止识别并退出程序 |

更多显示选项、配置字段和操作说明见 [使用指南](docs/USER_GUIDE.md)。

## 常见问题

| 现象 | 优先检查 |
| --- | --- |
| 找不到资源清单 | 选择包含 `.distribution\resources.json` 或 `resources.json` 的文件夹，确认资源已完整解压。 |
| 资源加载失败 | 检查清单引用的文件是否齐全。电台、音乐、NPC 使用 `compact` 索引，警频使用带模板的 `police_unified` 索引。 |
| 已加载但没有字幕 | 确认音频来源、识别类别和字幕显隐状态，再用已知收录的片段测试。混音干扰和音量过低也可能影响匹配。 |
| 有歌词但没有 NPC 或警频 | 停止字幕并切换到游戏模式，确认对应类别已启用且资源已加载。 |
| 看不到字幕窗口 | 用下方演示命令检查布局和可见性。演示不采集音频，也不验证资源是否可用。 |

Windows 便携版默认将配置保存在程序目录下的 `config.json`，设备选择保存在 `ui-state.json`。启动失败时查看 `runtime\gui-core.log` 和 `logs\veyrasub.log`。更多排查步骤见 [故障排查](docs/TROUBLESHOOTING.md)。

### 命令行检查

在解压后的 `VeyraSub` 目录打开 PowerShell，按需运行下列命令。检查资源时请替换为自己的清单路径。

```powershell
# 列出可用的音频输出设备
.\bin\veyrasub-core.exe --list-devices

# 打开清单中启用的资源，列出成功加载的通道后退出
.\bin\veyrasub-core.exe --check-resources --manifest "D:\GameSub\.distribution\resources.json"

# 播放一轮内置字幕演示
.\bin\veyrasub-core.exe --demo-once

# 查看全部核心参数
.\bin\veyrasub-core.exe --help
```

## 从源码构建

### Windows x64

安装稳定版 Rust、x64 MSVC 工具链和 Windows SDK，在包含 `Cargo.toml` 的仓库根目录打开 PowerShell。

**生成便携版 ZIP** 时运行以下命令。产物写入 `dist\`，包含桌面程序、识别核心、字体、说明和许可证。打包不需要工作区存在 `data\` 目录，也不会收集本地配置或识别资源。

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package_windows.ps1
```

如果依赖已缓存，可以在命令末尾追加 `-Offline`。只需更新本地的 `VeyraSub.exe` 和 `bin\veyrasub-core.exe` 时，运行以下命令。

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\build.ps1
```

### macOS Apple Silicon

安装 Xcode 命令行工具和稳定版 Rust 后，在仓库根目录运行以下命令。

```sh
rustup target add aarch64-apple-darwin
bash scripts/build_macos.sh --dist dist-macos
```

脚本使用本地临时签名，未执行 Developer ID 签名或公证。首次运行需允许系统音频采集。目前已做 Rust 目标检查和脚本语法检查，尚未在 Mac 实机验证打包、签名与采集。

### 开发参考

| 文档 | 内容 |
| --- | --- |
| [程序架构](docs/ARCHITECTURE.md) | 桌面应用、核心进程、识别线程与配置 |
| [优化计划与验收记录](docs/OPTIMIZATION_PLAN.md) | 四阶段任务、开发轮次、回放基线和后续验收 |
| [识别与离线回放](docs/NATIVE_PROBE.md) | 使用 `veyra-probe` 检查候选、时间轴和字幕，复现识别问题 |
| [引擎迁移实测](docs/ENGINE_COMPARISON.md) | 同一段录音下的回放耗时、峰值内存与发行包大小 |
| [Windows 便携版说明](docs/WINDOWS_PORTABLE.md) | 解压、资源选择和检查方法 |

## 隐私与许可

音频采集和指纹匹配在本机完成。桌面应用通过本机回环地址与核心进程通信。选择外部资源目录时直接读取原文件，只有主动导入时才会复制资源。

- VeyraSub 采用 [GPL-3.0-or-later](LICENSE) 许可。
- 项目沿用 [Veyra-LocalizationPlus](https://github.com/liusihang/Veyra-LocalizationPlus) 的资源格式与识别工作，相关许可见[上游许可](licenses/Veyra-LocalizationPlus-GPL-3.0.txt)、[第三方声明](licenses/THIRD_PARTY_NOTICES.md)和 [audfprint 许可](licenses/LICENSE-audfprint)。
- 界面字体 Noto Sans SC 采用 SIL Open Font License 1.1，详见[字体许可](licenses/NotoSansSC-OFL.txt)和[来源说明](licenses/FONT_SOURCE.md)。
