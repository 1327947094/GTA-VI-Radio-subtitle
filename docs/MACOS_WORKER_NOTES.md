# macOS 识别线程

系统音频由 src/mac/audio.rs 的 Core Audio Process Tap 采集。macOS 和 Windows 共用 src/native_worker.rs 及 src/native/，索引和模板由核心进程直接读取。系统 SQLite 提供只读数据库访问。

应用目录默认为 ~/Library/Application Support/VeyraSub。程序从 Contents/Resources 读取只读字体和图标。无需在应用包内写入配置或识别清单。

参见 [构建说明](BUILD_MACOS.md)。
