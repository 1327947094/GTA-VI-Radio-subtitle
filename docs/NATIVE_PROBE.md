# Rust 离线候选检索与基础跟踪

`veyra-probe` 用于对照原始指纹候选。它直接读取现有的外部资源，调用系统 SQLite 和项目的 Rust DSP 代码。

## 桌面实时识别

Windows 和 macOS 统一使用 Rust 引擎。版本 1 清单中，电台、音乐和 NPC 使用 compact 索引，警频使用带 DCT 模板的 police_unified 索引。请通过界面选择已有的外部资源目录。

```powershell
cargo build --release --locked --offline --bin veyrasub --bin veyrasub-core
.\target\release\veyrasub.exe --gui --app-dir "$PWD"
```

核心日志中的“Rust 实时识别已启动”表示资源已加载。也可使用 `veyrasub-core --check-resources --manifest <清单路径>` 单独检查资源。

实时后端复用系统采集线程，按设备声道布局混合为双声道，滤波并连续转换至 11025 Hz。切换设备、丢包或时间戳跳变会重置识别并发送清空事件。普通字幕沿用各区域的延迟和停留设置，音乐快照包含曲名、歌手和歌词时间表。由于按识别窗口更新，短句可能被跳过。识别失败时会重试 Rust 后端。仅启用电台和音乐范围内的资源时采用音乐模式。

## 实时后端定向性能测试

在项目根目录指定外部资源清单和原测试录音前 170 秒的 48 kHz 双声道小端 float32 文件。测试以 10 毫秒为单位流式读取录音，尽快送入有界队列，核对目标歌曲、警频字幕、清屏和退出。输出中的查询耗时只统计触发识别的包。模拟积压按处理时间与 10 毫秒包间隔推算，不含资源加载、真实声卡或悬浮窗延迟。

```powershell
$env:VEYRA_TEST_MANIFEST = "../data/GameSub/.distribution/resources.json"
$env:VEYRA_TEST_PCM = "../.cache/native17.f32"
cargo test --release --locked --offline --bin veyrasub-core native_worker::replay_capture_packets -- --ignored --nocapture
```

## 离线回放

在项目根目录构建并回放 11025 Hz、小端 float32 裸 PCM 文件。默认单声道，左右声道交错的立体声输入需要附加 `--stereo`。下面的 FFmpeg 命令仅用于准备输入。

```powershell
cargo build --release --locked --offline --bin veyra-probe
ffmpeg -i input.mp3 -ac 1 -ar 11025 -f f32le input.f32
target/release/veyra-probe.exe ../data/GameSub/resources.json game input.f32
target/release/veyra-probe.exe ../data/GameSub/resources.json music input.f32
ffmpeg -i input.mp3 -ac 2 -ar 11025 -f f32le stereo.f32
target/release/veyra-probe.exe ../data/GameSub/resources.json game stereo.f32 --stereo
```

资源清单路径可以指向任意已有的资源目录。输入文件名为 `-` 时读取二进制标准输入。输出为逐行 JSON。将 `end_sample` 除以 11025 可得相对输入起点的秒数，立体声也按帧计时。截取录音时需另加片段起始时间。使用 Rust 接口时，`push_stereo` 接受完整的左右声道样本对，切换输入格式前需执行 `reset`。

- `channel` 是资源 ID，`marks` 是查询使用的去重声纹数。窗口尾部低于静音阈值时跳过该声道。
- `view` 为混音（mid）、左声道（left）或右声道（right）。音乐和电台只使用混音。警频优先使用混音，未命中时再查独立声道。NPC 对比各声道。相同输入只查询一次，各声道独立投票。命中来源或位置冲突时，`stage` 为 `conflict`，不确认新来源。
- `stage` 标明常规查询（raw）、高密度补查命中（dense）、警频补查（rescue）、待确认警频的波形或频谱复核（waveform 或 spectral），以及静音（silent）。普通通道的高密度补查须独立达标。警频补查合并同一声道的额外采样偏移和高密度声纹，去重后再做波形复核。
- 如资源清单提供 `spectral_templates`，仅当现有波形候选短于两秒、各声道都未能用波形确认时，才检查该候选的频谱。独立检查新到的音频，不用频谱发现新来源。
- `candidate` 为空表示当前窗口没有通过初筛的候选。有候选时返回曲目编号、音频 ID、不同声纹票数和参考录音内的位置。统一警频使用公开音频 ID。
- 电台、音乐和 NPC 的 `discovery` 表示候选票数及其相对第二名的优势均达标。默认连续两次位置一致才会锁定。已锁定时，预计位置附近的较弱证据也可以维持跟踪。切换时会排除新旧录音共用的声纹。
- `timeline.state` 有搜索中（SEARCHING）、已锁定（LOCKED）、切换中（SWITCHING）和已失锁（LOST）四种状态。锁定时，`position` 是 `stamp` 时刻校正过的曲内位置，`expires` 是锁定的最晚到期时间，`source_end` 是预计的参考录音结束时间。时间戳均以输入起点为零点，单位为秒。`support` 记录最近一次支持锁定的匹配，`revision` 在重新确认锁定时递增。
- 电台静音时清屏，保留节目进度到参考录音结束。同一节目恢复时可用一次局部匹配重新锁定。NPC 静音后清除跟踪记忆。
- 音乐用 50 毫秒的音量检测帧判断播放是否停止。`timeline.reason` 区分正常确认（confirmed）、临时保持（held_playing）、在预计位置前后两秒内重新定位（reanchored）、缺少支持（unsupported）和自然结束（source_end）等情况。临时保持期间应按 `position + end_sample / 11025 - stamp` 推进播放进度。重新定位沿用本次查询的声纹，最长搜索 30 秒，截止于参考录音末尾。
- 音乐模式中，间断至少两秒后恢复的匹配须达到 `min_votes` 才能触发最长 22 秒的延长。弱匹配仍可校正进度。游戏模式仅在警频获得新的锁定证据时向音乐跟踪器传递时间戳，保持旧锁定不会重复延长音乐。
- 警频的 `candidate` 记录达到常规票数的初筛结果。`discovery` 表示经过波形复核并胜出的匹配。复核最多选择三个独立来源，按需解压相应的 DCT 模板，分别验证各个版本。复核可接受低至 6 票的长片段，所以初筛结果可能为空或与最终匹配不同。以 `timeline.state` 和 `timeline.support` 为准。
- 警频通常需要连续两次匹配。强开头可通过独立的前后两段波形提前确认。待确认候选在 0.75 秒内可以用新增音频复核，此时 `support.votes` 为 0，避免把上一窗口的票数重复计入。
- 对长度至少 1.4 秒的警频模板，在开头 0.675 至 0.9 秒之间，票数达到常规门槛两倍且近期匹配密集时，允许用跨度至少 0.35 秒的指纹提前复核。波形相关度须达到 0.65，前后两段均须独立通过验证。若存在竞争候选或最新证据已超过 0.25 秒，则不会单次锁定。
- `music` 模式只读电台、音乐两类资源。`game` 模式读取清单里启用的四类资源。各通道按配置的预热时间和基础间隔查询，窗口使用共享的有界缓冲区。

- 警频补查还会削弱持续背景噪声，分别在 250–750、750–1500、1500–2250 和 2250–3500 Hz 提取峰值，再合并同一声道的声纹。
- `cues` 列出窗口结束时有效的字幕，优先读取简体中文库，其次为清单默认库。`start` 和 `end` 是参考录音内的秒数，包含起点，排除终点。`source`、`translation` 和 `speaker` 分别为原文、译文和说话人。失锁、过期或没有对应字幕时返回空数组。离线输出按识别窗口采样，可能跳过窗口之间的短句。
- `conversation` 标出已确认 NPC 片段对应的话题、句序、角色和声线。若同一录音有多个位置，优先匹配上一句结束后三秒内同话题的下一句。仍有歧义时返回 null，不凭句序生成未听到的台词。

当前实现面向本项目的 NPY v1 紧凑索引。它检查表尺寸、偏移、配置和指纹签名，尚未实现完整资源摘要验证。警频只检查排名靠前的 256 个偏移。其他通道单次查询最多处理 200 万条命中和 65536 个达标偏移，超出会报错。尚未接入 NPC 限定范围补查和桌面字幕渲染。结果仅供开发对照。
