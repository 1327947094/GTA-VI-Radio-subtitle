# VeyraSub Windows x64 纯 Rust 便携版

1. 解压整个文件夹到可写位置，双击 VeyraSub.exe。
2. 在界面中选择已有的 GameSub 资源目录，或使用「导入资源」。压缩包不含识别资源。
3. 音乐模式加载电台和音乐。游戏模式额外加载 NPC 和警频。

识别资源（GameSub 四库）可从 [Veyra LocalizationPlus 资源发布页](https://github.com/liusihang/Veyra-LocalizationPlus/releases#release-localizationplus-db-2026.12.7) 按需下载，然后通过软件导入。

在设置中选中音乐区，可调整逐字亮起和亮起颜色。点击文字或颜色按钮打开系统色盘。旧版升级后，建议先在原分辨率下保存一次布局，之后切换分辨率会自动适配。

停止识别后，可在主窗口底部切换性能档位或开启性能监控。建议先用均衡档。若游戏中音频积压持续增加，可试用自适应或节能档。

运行时的 `runtime/instance.json` 含有本地控制令牌。请勿分享该文件，建议解压到个人可写目录。

程序使用内置 Rust 引擎，支持 compact 电台、音乐和 NPC 资源，以及带模板的 police_unified 警频资源。首次运行后生成的 runtime 目录用于保存运行状态和临时清单。

要单独检查外部资源能否加载，可在解压目录打开 PowerShell，替换下面的清单路径后执行。检查会尝试加载清单中启用的全部支持频道，不启动音频采集。

```powershell
.\bin\veyrasub-core.exe --check-resources --manifest "D:\GameSub\.distribution\resources.json"
```
