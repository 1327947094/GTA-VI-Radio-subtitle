# VeyraSub 架构

## 1. 运行流程

桌面应用启动一个核心进程并通过本地设置服务读取状态。核心在进程内运行采集线程和识别线程。音频包进入容量为 64 的有界队列。识别线程将输入转换为 11025 Hz 双声道，按采样时钟调度启用的通道，再通过 AppEvent 发送字幕和音乐快照。切换设备时清空旧时间轴。

调度器最多使用一个额外的搜索线程。两个或更多通道同时到期时优先分派警频。高精准档也可分派音乐或 NPC。未启用警频时，至少有四个可用逻辑处理器才为高精准档创建工作线程。若线程创建失败，回退到本地串行查询。结果按清单顺序送入跟踪器。

### 启动、故障恢复与空闲调度

加载前先验证清单并筛选通道。每组同时打开的通道数为可用逻辑处理器数的一半向下取整，最少一个、最多四个，包含当前线程。辅助线程无法创建时由当前线程接手。各通道独立打开 SQLite 连接和索引，结果按清单顺序合并。

识别线程捕获单次运行中可展开的 panic，清空过期字幕并报告失败阶段。连续失败按 2、4、8、16、30 秒重试，等待期间丢弃旧音频并响应停止。引擎就绪满 60 秒后再发生错误，间隔回到 2 秒。进程被强制终止或不可展开的异常不在恢复范围内。

核心没有活动字幕、排队字幕、歌词或淡出动画时，释放 Windows 高精度定时器并最多休眠 80 ms。字幕和配置事件主动唤醒核心，音频包计数在每次循环合并。演示模式保持原帧率。主窗口在切换状态、编辑、导入或打开设备菜单时按约 80 ms 刷新，稳定后 Windows 约 200 ms，macOS 约 160 ms。

## 2. 进程与文件布局

Windows 和 macOS 共用 `src/gui/backend.rs` 的状态机与 HTTP 客户端。两端原生窗口引入 `src/editor_model.rs` 处理布局、命中测试和输入动作，使用 `src/main_window_model.rs` 处理主窗口布局、设备选择和配置操作，使用 `src/resource_import.rs` 管理 ZIP 导入，再由 `src/performance_controls.rs` 定义性能按钮和档位切换。


- src/bin/veyrasub.rs 分派桌面和核心参数。Windows 从 bin 目录寻找核心，macOS 的两个文件都在 Contents/MacOS。
- src/main.rs 读取配置，调用 src/manifest.rs 过滤外部资源清单，再由 src/native_worker.rs 启动识别。
- src/native.rs 与 src/native/ 管理索引、模板、字幕、跟踪和时间轴。src/dsp.rs 作为 Rust 库静态链接。
- runtime 只保存本地运行状态和派生清单。识别库独立提供。

## 3. 入口与命令行

无参数时进入桌面。使用 --gui 和 --manifest 可将指定清单传给桌面应用。--check-resources 和 --manifest 一起使用时，会检查清单中已启用的支持频道并退出。详细参数见核心的 --help。

## 4. 后端管理器（`src\gui\backend.rs`）

UI 线程不直接碰子进程或 socket。`BackendHandle` 内部有一条管理线程，用 `mpsc` 收命令 `Cmd`（`Start`、`Stop`、`ToggleVisible`、`ApplyConfig`、`RefreshDevices`、`SelectDevice`、`SetResourceDir`、`Shutdown`、`DevicesListed`、`CoreState`）；`Starting`/`Stopping` 时用每 50 ms 一次（`RECV_TICK`）的 `recv_timeout` 驱动截止时间检查，`Running`/`Idle` 时阻塞等待命令（状态由长轮询 watch 线程推送，见 §4.3）；UI 只读一份克隆的 `BackendSnapshot`。

### 4.1 对外快照

`BackendSnapshot` 是 UI 的唯一数据源：

- `status`: `BackendStatus::{Idle, Starting, Running, Stopping, Error(String)}`
- `backend_url`、`backend_pid`、`shutdown_done`
- `devices: Vec<Device{id,name,is_default}>`、`devices_loading`、`selected_device`、`selected_device_name`
- `last_error`、`worker`、`worker_detail`、`device`、`capture`、`packets_sent`
- `resources_loaded`、`resources_total`、`resources_issues`
- `generation`（快照代次，UI 据此决定何时重画）

`DEFAULT_DEVICE_LABEL = "系统默认输出（跟随 Windows 切换）"`，表示不指定设备 id，由核心跟随 Windows 默认输出。

### 4.2 启动：接管或新建

`cmd_start()` 只接受 `Idle` 或 `Error` 状态：

1. **先尝试接管已运行的核心。** 读 `runtime\instance.json`，用短超时（连接 250 ms、读 300 ms）请求其 `settings_url` 的 `/api/state`。成功则 `adopted = true`，记录该核心的 pid 与 URL，直接进入 `Running`，不再启动第二个核心。这使 GUI 可以接管此前从核心 CLI 启动的实例。
2. **没有存活实例**：`spawn_core()` 启动自己的 `Child`，状态进入 `Starting`，`deadline = now + 12 s`。每 80 ms 轮询实例文件/状态，直到 `/api/state` 回答、进程提前退出或超时；超时/失败进入 `Error`，把原因写进 `last_error`。

`spawn_core` 的完整启动参数：

```
veyrasub-core.exe --app-dir <app_dir> --config <config_path>
                  [--manifest <manifest>] [--device-id <id> --device-label <label>]
                  --no-hotkeys
```

- 只有设备被显式选择（`selected_device` 非空且去空格后非空）才传 `--device-id`/`--device-label`；label 为空时用 id。默认“跟随 Windows”不传，核心自己用系统默认设备。
- 只有显式传了 `--manifest` 才出现在命令行；`resource_dir` 不经这里传，核心从 `--config` 指向的配置读取（§8.1）。因此运行中或下次启动更换资源时，关键是已写盘的 `resource_dir`。
- `--no-hotkeys`：全局热键由 GUI 独占，核心不再注册。
- 标准输入接空设备；stdout/stderr 经同一条管道写入 `runtime\gui-core.log`，上一轮文件先移至 `gui-core.log.1`（打不开时退回 null），不弹控制台。
- Windows 创建标志 `CREATE_NO_WINDOW`（0x0800_0000），所以 `veyrasub-core.exe` 是控制台子系统也不会闪黑窗。

常量：`START_TIMEOUT = 12 s`、`START_POLL_INTERVAL = 80 ms`、`STATE_LONG_POLL_WAIT = 25 s`、`STOP_WAIT = 5 s`。

### 4.3 运行与长轮询

进入 `Running` 后，独立的 `gui-state-watch` 线程长轮询 `GET /api/state?since=<rev>&wait_ms=25000`：核心状态修订号变化时立即返回，25 s 无变化返回心跳。响应只含 GUI 消费的状态字段（`worker`、`device`、`capture`、`packets_sent`、资源计数/问题等）与 `rev`。结果经 `Cmd::CoreState`（带 session 代次，旧会话事件丢弃）回管理线程写入快照；管理线程在 `Running`/`Idle` 时阻塞等待命令，不再定时唤醒，`Stop`/`ToggleVisible`/`ApplyConfig` 不会被状态请求堵住。`packets_sent` 不单独触发推送，随约 1 Hz 的性能摘要或下一次状态变化带回。接管没有长轮询的旧核心（响应无 `rev`）时，watch 线程退回 500 ms 间隔轮询。

控制服务仅供原生客户端使用。带有 `Origin` 的请求会被拒绝。请求读取限时 3 秒，同时处理的连接最多 16 个。实例描述文件通过同目录临时文件替换发布，macOS 权限为 0600。请将程序和运行目录放在当前用户的私有可写目录，能读取该文件的进程也能取得令牌。

所有 `/api/*` 请求必须带 `X-Veyra-Token` 头：核心启动时生成随机 token 写入 `runtime/instance.json`，GUI 从描述文件读取；同时校验 `Host` 必须是 `127.0.0.1:<实际端口>`，防 DNS rebinding。鉴权失败（401/403）直接进入 `Error`，不重试。其他连续失败时：

- `FAIL_SOFT = 6`：累计到 6 次先核对子进程/实例文件；
- `FAIL_HARD = 12`：再失败则判定核心已死，进入 `Error` 并写 `last_error`（watch 线程按 100 ms→2 s 退避重连）。

`ToggleVisible` 只是向核心 `POST /api/action {"action":"toggle_visible"}`（连接 250 ms/读 600 ms），由核心切换四块字幕的显示；核心不在 `Running` 时不会发。

配置保存后，服务线程通过条件变量等待主循环确认对应的配置版本，最多等待 250 ms。响应中的 `applied` 指示此次等待是否收到确认。超时后配置仍保留，主循环继续应用。

`ApplyConfig` 仅在 `Running` 时 POST 同一路径的 `/api/config`（连接 400 ms/读 1500 ms，超时比普通 action 长）。HTTP 2xx 视为成功，并只清除以“应用配置失败”开头的旧错误；非 2xx 或网络错误把 `last_error` 设为“应用配置失败：…”。**它是异步命令**：调用方（主窗保存处理）不等它的结果；成败都通过后续快照的 `last_error` 体现。见 §6.5。

### 4.4 设备枚举

`begin_device_refresh()` 把序号 `seq` 加一，在独立线程里运行 `veyrasub-core.exe --list-devices`（`CREATE_NO_WINDOW`，stdin 空，stdout/stderr 捕获）。核心以 JSON 数组打印设备；`parse_devices` 先直接解析，失败时容忍 JSON 前面混入日志行，从每个 `[` 起再试。结果通过 `Cmd::DevicesListed` 回管理线程：

- 序号不等于当前 `seq` 的旧响应被丢弃（避免快速点“刷新”时旧结果盖新结果）。
- 成功则更新 `devices`，清 `devices_loading`；若此前有设备错误且它正是当前 `last_error`，一并清掉。
- 失败则设 `device_error`；只有列表为空时才写进 `last_error`（不让一次刷新失败盖掉更重要的启动错误），旧列表保留。

启动时 `load_ui_selection(app_dir)` 读设备记忆：先读 `ui-state.json`；只有它**读不出/不是合法 JSON** 时才退回读旧 `launcher.json`（0.2.x 的设备选择尽力迁移）。`ui-state.json` 只要合法就优先，哪怕它明确记的是 `device_id: null`（跟随系统默认）。两种文件都接受 `device_id` / `selected_device` / `device` 以及 `device_name` / `device_label` / 内联的 `{id,name}` 形态。

选中设备时 `cmd_select_device(id, name)` 把选项规范化为 `(Option<String>, 显示名)`：`None` → 默认标签；`Some(id)` → 名字优先用调用方给的/列表里找到的，否则用 id。随后同步写 `ui-state.json`（临时文件 + 重命名）；写入失败被忽略（设备选择只是偏好，不影响运行）。设备切换只在 `Idle`/`Error` 状态下允许；运行中切换会被 UI 禁用（核心在启动时读取设备）。

### 4.5 停止与退出

- **“停止字幕”**（`cmd_stop`）：仅 `Running`/`Starting` 可进入 `Stopping`。先向已知的 `backend_url` 发 `POST /api/action {"action":"quit"}`（每 120 ms 重试直到 `quit_sent` 或超时）；若是 `Starting` 还没得到 URL，则从 `instance.json` 读，并核对 pid 属于自己的 `Child`（或接管时记录的 pid）后才用。
  - 自己启动的 `Child` 用 `try_wait()` 检测退出；
  - 接管的实例要靠 `/api/state` 不再可达来判断（每 100 ms 一探）；
  - 距上次 `quit_sent` 满 `STOP_WAIT = 5 s` 仍未退出 → `force_terminate_child()`：自己的 `Child` 先 `kill()` 再 `wait()`，接管的 pid 用 `TerminateProcess`。之后 `complete_stop()` 清掉实例文件（**仅当其中的 pid 等于自己这轮的核心 pid**）、回收子进程句柄、回到 `Idle`。
- **“退出”/关主窗**（`Cmd::Shutdown`，`cmd_shutdown`）：置 `shutdown_requested`，然后与停止同样的流程；`complete_stop` 看到该标志时置 `shutdown_done = true` 并让管理线程退出，主窗收到后 `PostQuitMessage`，GUI 进程结束。
- 退出期间主窗把热键注销、禁用大部分控件；`exiting` 状态下再次点退出或热键 Q 都不会重复触发。

需要注意的边界：如果核心不是由这个 GUI 启动、只是被接管，而它又不响应 quit，`TerminateProcess` 会按记录的 pid 结束它；若它在此之前已经退出且 PID 被别的无关进程复用，这是纯粹按 PID 兜底的固有风险，正常情况下（5 s 内响应）不会走到。

### 4.6 资源目录、摘要与导入（0.4.0；0.5.0 增加识别类别）

`BackendConfig` 新增 `resource_dir: Option<PathBuf>`；`app.rs` 把 `config.resource_dir.trim()` 后的非空字符串转为 `Some`，空字符串为 `None`。`BackendHandle::set_resource_dir(dir)` 发送 `Cmd::SetResourceDir`：

- 管理线程的 `cmd_set_resource_dir` 更新 `self.cfg.resource_dir`。
- `manifest_path(cfg)` 的优先级是：显式 `manifest` → `resources::find_manifest(resource_dir)` → `<app_dir>\data\GameSub\.distribution\resources.json`。`read_manifest_total` 只计 `"enabled": true` 的资源项，**不按 `enabled_kinds` 过滤**；它是未启动/启动失败时的 GUI 摘要。
- 只有当前是 `Idle` / `Error` 时才把快照的 `resources_loaded`、`resources_total` 设为这个总数并清空 `resources_issues`；运行中设置资源不会即时切换，下一次 `Start` 才会由核心重新解析配置。

GUI 资源摘要只在 Idle/Error 时由这份清单重算，因此未启动时的 `4 / 4` 是“清单启用的四类资源齐全”，不是 worker 正在运行。若已配置的 `resource_dir` 在 GUI 这里找不到清单，`manifest_path` 会退回 `<app_dir>` 内默认位置读摘要；核心真正启动时则对无效的已配置目录明确报错（§8.1）。正常通过“选择目录”/导入写入的目录已经过 `inspect_dir` 校验，不会进入这个分叉。

**0.5.0 的识别类别。** 未启动时，资源卡四个类别胶囊与 `ctx.config.enabled_kinds` 一一对应，切换后立即 `config::save`；此时数字仍来自原始清单的 `read_manifest_total`，所以可能看到 `4 / 4` 加“已启用 N 类”。点“启动字幕”后，核心的 `/api/state` 覆盖 GUI 摘要：`loaded/total` 按 `enabled_kinds` 选出的清单计算（如只启用电台、NPC 时是 `2 / 2`），同时反映到运行状态卡。核心运行时不要在 GUI 或 `config.json` 改动类别来企图热切换。

`main_window.rs` 的资源卡与操作：

- **状态派生。** `importing` 显示“正在导入…”；`all_ready = total > 0 && loaded >= total` 且启用类别数 1–3 时显示“已启用 N 类”；`all_ready` 且四类全选显示“全部就绪”；Starting/Running/Stopping 且未就绪显示“加载中”；`total == 0` 显示“未配置资源”；其余为“资源不完整”。数字是 `loaded / total`，后跟“类资源可用”。目录行在配置为空时显示“目录：自动查找 data\GameSub”，否则显示已保存路径。
- **识别类别胶囊（0.5.0）。** 四个胶囊常驻资源卡（`main.kind.radio`、`main.kind.music`、`main.kind.npc`、`main.kind.police`），标签“电台 / 音乐 / NPC / 警察”，选中时填充对应区域强调色、未选变暗；旧版按 `total>0 && index<loaded` 点亮的独立圆点由可点击胶囊取代。点击走 `toggle_kind`：仅在 `buttons_enabled` 时接受；最后一个已选类别再点无效；否则更新 `ctx.config.enabled_kinds`（保持 `radio,music,npc,police` 顺序）并保存，失败则回滚并写 `local_error`。运行中不热切换，只在下次 Start 被核心读取。
- **按钮与胶囊可用性。** `buttons_enabled = (Idle | Error) && !exiting && !editor_open && !importing`；因此 Running、Starting、Stopping、编辑器打开、退出中、导入进行中时类别胶囊和目录按钮都禁用。按钮命中区 id 是 `main.resources.choose`、`main.resources.import`（导入中标签变为“导入中…”）。
- **选择目录。** `folder_picker::pick_folder` 用 Win32 Shell 的 `SHBrowseForFolderW`（`BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX`，以主窗为 owner）选文件夹。取消是 no-op；选中后 `resources::inspect_dir` 校验；失败写 `local_error = "识别资源目录不可用：{err}"`。成功调用 `apply_resource_dir(root)`：把路径写入内存配置并 `config::save`（失败 `"保存资源目录失败：{err}"`），清旧错误，然后 `backend.set_resource_dir(Some(root))` 刷新摘要。选择只读，不复制。
- **导入 ZIP**。原生文件选择器支持多选。确认覆盖后，后台线程调用 `resources::archive::import`，资源卡显示解压、索引还原和校验进度。成功后自动应用资源目录，失败时显示错误并保留原配置。

`src\resources.rs` 的目录约定与安全边界：

- `find_manifest(selection)` 接受文件（文件名忽略大小写为 `resources.json`）或目录。目录依次查找 `.distribution\resources.json`、`resources.json`、`GameSub\.distribution\resources.json`、`data\GameSub\.distribution\resources.json`、`GameSub\resources.json`、`data\GameSub\resources.json`。因此可选 `GameSub`、`.distribution`、直接清单、`data` 或应用根。
- `inspect_dir` 读取清单 → `manifest::filter_document` → 校验。清单必须过滤出至少一个启用的已知资源；每个启用资源的 `database` 必须是非空字符串且指向实际文件；`PATH_FIELDS`（`index`、`conversations`、`track_index`、`templates`、`spectral_templates`、`police_metadata`、`references`、`police_reset_audio`、`mission_lyrics`、`config`、`subtitles`）的非空路径（字符串或数组/对象内的路径）也必须存在，字符串形式的 `config` 同样检查，内联对象跳过。错误信息带资源 id 与字段/路径。它返回规范化后的资源根，不修改目录。
- `archive::import` 在应用 `data` 或已有的 `data/GameSub` 下创建临时目录，只解压允许的资源文件。警频分发包需要重建索引并校验摘要。引擎成功打开新资源后，按类别合并已有清单，备份并替换文件，最后写入清单。安装失败时恢复备份。

## 5. 主窗口（`src\gui\main_window.rs`、`draw.rs`、`theme.rs`）

- **窗口技术**：`VeyraSubAppClass`，`WS_POPUP` + `WS_MINIMIZEBOX` + `WS_SYSMENU` 风格的边框自绘窗（`WS_EX_APPWINDOW`），客户区固定为 1040×690 逻辑像素（`theme::LOGICAL_W` / `LOGICAL_H`），创建时按当前 DPI 换算为物理像素并居中于主工作区；窗口没有可拖拽调整的边框。标题栏是自绘的，拖动用 `WM_NCLBUTTONDOWN` + `HTCAPTION`；最小化/关闭按钮在自绘标题栏里，各有命中区 id。用 Direct2D `ID2D1HwndRenderTarget` + DirectWrite 绘制；所有布局常量是 96-DPI 逻辑像素，绘制前乘当前 DPI 缩放。
- **视觉**：深墨背景 + 琥珀强调色（`theme.rs`），三张信息卡（识别资源 / 运行状态 / 快捷键）、设备下拉与刷新、启动/停止与设置与退出按钮、状态 pill 和错误条。设计依据 `.cache\app-0.3.0\UX_SPEC.md`；0.4.0 的真实主窗截图见 [README](../README.md)，0.3.1 的编辑器与运行中截图保留为历史。
- **命中区**：每个可交互区域通过 `Hit`（id、矩形、label、kind、color、disabled、on 等）登记在 `SharedGuiState.hits` 里；正常运行时它是内部绘制/点击测试的同一份数据，`VEYRASUB_GUI_TEST=1` 时也由测试 API 暴露给 QA。主要 id：`main.win.minimize`、`main.win.close`、`main.device`、`main.device.refresh`、`main.start_stop`（深色的同区别名 `main.stop`）、`main.settings`、`main.exit`；0.4.0 增加 `main.resources.choose`、`main.resources.import`；编辑器内工具条与底栏的 id 由 `editor.rs` 生成。
- **设备下拉**：点击 `main.device` 在窗口内弹出列表（不是系统菜单），列出 `devices` 加上“系统默认输出”项；当前选中打勾；`devices_loading` 时显示“正在查找播放设备…”；空列表显示“未检测到其他播放设备”；运行中/启动中/停止中禁用并提示不可切换。
- **状态 pill**：`Idle` “未启动”、`Starting` “启动中…”、`Running` “运行中”、`Stopping` “停止中…”、`Error` “出错”。主按钮文案随状态：未启动/出错为“启动字幕”，启动中“启动中…”，停止中“停止中…”，运行中“停止字幕”。启动/停止/退出进行中或退出中禁用相关按钮。
- **错误条**：显示 `snapshot.last_error` 或 `AppInit.local_error`（初始配置读失败、资源目录校验/保存/导入失败等）；有错误时主窗展示摘要并给出上下文，而不是静默失败。错误清除条件按来源分别处理（见 §4.3、§4.6）。
- **计时器与消息**：窗口定时器触发重绘、从 backend 拉最新快照、看 editor 是否产出了 `EditorOutcome`；`WM_HOTKEY` 见 §5.1；`WM_CLOSE` → `request_exit`；`WM_DESTROY` → 注销热键并 `PostQuitMessage`。
- **资源与状态卡**：识别资源卡显示 `loaded / total`、四个可点击的类别胶囊、状态摘要（“全部就绪”“已启用 N 类”“加载中”“资源不完整”“未配置资源”“正在导入…”）、目录行和“选择目录”“导入 ZIP”按钮（§4.6）；运行状态卡显示“识别进行中”“worker 已连接 · 本地识别”、设备与已发送包数；快捷键卡列出三个 GUI 热键。页脚版本号为 `0.5.0`，并有“本地处理 · 不上传音频”的提示。

### 5.1 GUI 热键

`main_window.rs` 在窗口创建后 `RegisterHotKey(hwnd, id, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, vk)` 注册三个全局热键：

| 热键 | 处理 |
|---|---|
| `Ctrl+Alt+O` | 打开编辑器（已开则聚焦）；`exiting`/`Starting`/`Stopping` 时忽略 |
| `Ctrl+Alt+H` | 仅当未退出且 `Running` 时向核心 `toggle_visible`，显示/隐藏字幕 |
| `Ctrl+Alt+Q` | 与“退出”相同的优雅退出 |

注册失败（被其他程序占用）不致命，不弹错；用按钮仍可完成同样操作。`WM_DESTROY` 时 `UnregisterHotKey` 三个 id。核心被 GUI 以 `--no-hotkeys` 启动，因此核心的 Ctrl+Alt+H/Q 不会与 GUI 热键重复触发；**直接用核心 CLI 运行时核心只注册 H（显隐）和 Q（退出）**（`--no-hotkeys` 可关），不注册 O——设置编辑器只在桌面 App 里。

### 5.2 打开编辑器与处理结果

`open_settings(hwnd)` 在 `!exiting` 且非 `Starting`/`Stopping` 时：若已有编辑器则 `editor::focus()`；否则用 `ctx.config.clone()`、主窗所在显示器的工作区（物理像素，不含任务栏）与 `system_scale()` 调 `editor::open()`。0.5.0 额外传入 `categories_locked = matches!(status, Starting | Running | Stopping)`：运行中可打开编辑器改样式/延迟并保存生效，但“识别类别”控件只读并显示锁定提示。失败写 `local_error` “无法打开设置：…”。

主窗收到 `editor::take_outcome()`：

- `Cancelled` → `editor::close()`，不动配置。
- `Saved(cfg)` → 主窗**先** `config::save(&config_path, &cfg)`：
  - **成功**：更新 `ctx.config = cfg`，清 `local_error`；若 backend 为 `Running` 则 `backend.apply_config(cfg.clone())`（异步 POST `/api/config`），然后 `editor::close()`。
  - **失败**：`ctx.local_error = Some("保存配置失败：…")`，随后 `editor::close()` 并立刻用**同一份 `cfg`** 再 `editor::open()`，使工作副本保留、用户可重试。

这就是 0.3.0 实际的保存语义：**先落盘，运行中随后异步通知核心；没有“保存中”状态，也不以 POST 成功作为关闭条件**。核心侧收到 `/api/config` 后还会再做一次 `sanitize`、写盘与在内存中生效（见 §8.3）；若核心写盘失败，它返回 500，GUI 此时已关闭编辑器，会在主窗 `last_error` 显示“应用配置失败：…”。测试断言应依据这一流程，而不是设计稿里未实现的“等待 POST 成功才关”。

## 6. 编辑器（`src\gui\editor.rs`）

### 6.1 窗口形态

编辑器是一个**全屏工作区大小、逐像素半透明、置顶、不进任务栏**的分层窗口：`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW`，类名/标题“VeyraSub · 布局与样式”。窗口覆盖 `work_area`（主窗所在显示器的工作区，物理像素），用 Direct2D 在离屏位图上画好整幅画面后 `UpdateLayeredWindow(ULW_ALPHA)` 一次性提交，背景是半透明压暗（scrim）加被选中的区域外框，**不是**另一个截图窗口。

- `open(app_hwnd, cfg, work_area, dpi_scale, categories_locked)`：校验工作区尺寸、把 dpi_scale 限制在 0.25..=4；若已有未提交的编辑器则 no-op；把 `cfg` 作为 `draft`（工作副本），并记录 `categories_locked`（Starting/Running/Stopping 时为 true）。`selected` 默认 `talk`（或首项），`popover` 为空，无拖拽状态。
- `is_open()`、`focus()`、`close()`、`snapshot_json()`、`take_outcome()` 是跨模块 API。窗口的关闭按钮、`Esc`、底栏“取消”都发布 `EditorOutcome::Cancelled`（不写盘、不调核心）；“保存并关闭”发布 `Saved(cfg)` 后隐藏自己，由主窗决定保存结果并调用 `close()`。
- `EditorOutcome` 存在 `STATE` 的槽里，`take_outcome()` 取走即清空；主窗每次计时器轮询它。

### 6.2 坐标与 DPI

`Config` 的 `regions.*.x/y/width/height` 是 96-DPI 逻辑像素，原点在工作区左上角。编辑器把每个值乘 `dpi_scale` 换算成物理像素来画、来做命中测试；拖拽/缩放/吸附都在物理像素里算，写回工作副本时再除回逻辑值并夹到合法范围（`clamp_all_geometry` 在保存前还会做一遍）。`snapshot_json()` 的 `hits` 是**物理客户区像素**（测试和真实鼠标坐标都用它）。

打开时会把工作副本里越出当前工作区的区域夹回可视范围（避免从别处拷来的配置让区域在屏幕外）；这只是工作副本的修正，不保存就不影响磁盘。拖动和缩放时会约束最小尺寸（200×100 逻辑像素；工作区更小时以工作区为限）并在靠边时吸附到工作区边界；手柄是 8 个（四角、四边），光标按手柄方向切换（`IDC_SIZEWE/NS/NWSE/NESW/SIZEALL`）。区域之间不自动避让，重叠时按 z-order 后者盖前者。

### 6.3 区域预览与选中

四块区域（`talk`、`music`、`npc`、`police`，`RegionKey::ALL`）在编辑器里用与真实 overlay 相同的字号、文字色、背景色/不透明度、文字阴影绘制，内容是该区对应的**示例文案**（不是实时字幕）。`police` 区用暖红强调色和“警察”示例；预览与真实识别结果无关。区域上方各有一条工具条；点区域或工具条会把它设为 `selected`，其余区域变暗。工具条内控件：

- 区域名与字号步进器（− / +；范围 16–96，步进 2）；
- “延迟消失”步进器（− / +；范围 0–60000 ms，步进 100，显示一位小数的秒数；写 `regions.<key>.linger_ms`，对该区生效：普通字幕是有效期/clear 后的保留时长，音乐区是快照过期/清空后的额外宽限）；
- “背景”按钮：打开 `bgpop`，含 12 色调色板与不透明度步进（5%）；
- “文字”按钮：打开 `textpop`，含 12 色调色板；
- “阴影”开关 + “更多”按钮（打开 `shadowpop`，含开关、12 色、不透明度 ±0.05、模糊 ±1、X/Y 偏移 ±0.5，范围见 §7.2）；
- `popover` 同一时刻至多一个；点别处/再点按钮会收起或切换。

工具条与弹层的命中 id 由区域 key 生成，例如 `region.police.move`、`toolbar.police.linger.plus`、`toolbar.police.linger.minus`、`toolbar.police.font.plus`；底栏另有 `editor.restore_defaults`、`editor.cancel`、`editor.save`、`editor.opacity.*`、`editor.delay.*`。弹层和控件都登记 `Hit` 供内部命中与测试使用。颜色/数值改动立即反映到预览与工作副本；不修改 `ctx.config`。

### 6.4 底栏

编辑器底部是一条全局栏，第一行从左到右是：

| 控件 | 行为 |
|---|---|
| 识别类别（0.5.0） | 四个多选按钮“电台 / 音乐 / NPC / 警察”（`editor.category.radio/music/npc/police`），初值取 `draft.enabled_kinds`。未锁定时点击切换；最后一个已选类别不能再取消；`categories_locked` 时四个按钮禁用，并显示提示“识别运行中，停止识别后可修改类别”（`editor.categories.hint`）。只改工作副本的 `draft.enabled_kinds` |
| 字幕模式 | 四选一：双语 / 中文优先 / 仅中文 / 仅原文。点选即改 `draft.mode` |
| 整体不透明度 | 0.20–1.00，步进 0.05（界面显示 20%–100%），对应 `draft.opacity` |
| 延迟 | 0–2000 ms，步进 50，对应 `draft.delay_ms` |
| 恢复默认 | **只重置工作副本**：四区回到 0.5.0 内置默认几何/样式与 `linger_ms=1000`，模式/整体不透明度/延迟/显示开关回到默认；若类别处于锁定状态（运行中），保留当前 `enabled_kinds` 不重置，否则恢复四类全选。不落盘、不改当前字幕；用户仍需“保存并关闭” |
| 取消 | 丢弃工作副本并关闭（`Cancelled`） |
| 保存并关闭 | 见 §6.5 |

`delay_ms`（全局延迟）只作用于 `talk`、`npc` 与 0.5.0 的 `police` 普通字幕，不影响音乐区（音乐按上游时间轴）；每区 `linger_ms` 决定该区内容在有效期结束/收到 clear 后最多再停留多久（音乐区对应快照过期/清空后的最终宽限）。没有“保存中…”状态，也没有全局 Enter 保存、撤销/重做历史。

### 6.5 保存管线

编辑器自身**不写文件、不调 HTTP**。点“保存并关闭”时：对工作副本做 `clamp_all_geometry` 与 `config::sanitize()`，隐藏窗口，发布 `EditorOutcome::Saved(cfg)`。之后全部由主窗完成（§5.2）：

```
Esc / 取消 / 关编辑器 ──► EditorOutcome::Cancelled ──► close()（无写入、无 HTTP）
保存并关闭 ──► sanitize ──► EditorOutcome::Saved(cfg)
                               │
                     config::save(config.json, cfg)   ← 主窗，先写盘
                     ├─ 失败 → local_error="保存配置失败：…" → close() → 用同一 cfg 重开（保留工作副本）
                     └─ 成功 → ctx.config=cfg → Running? POST /api/config（异步） → close()
                                                                   ├─ 2xx：核心 sanitize + 写盘 + 立即生效
                                                                   └─ 失败：主窗 last_error="应用配置失败：…"
```

未运行时（`Idle`/`Error`）保存成功后只写盘并更新 `ctx.config`，下次启动核心阅读 `config.json` 生效；不向不存在的核心发 POST。运行中保存后核心立即按新配置重排字幕与 overlay，不重启核心。0.5.0 的类别控件在运行中锁定，因此运行中保存只会应用几何、样式、延迟、延迟消失、模式与不透明度；`enabled_kinds` 的变化（只能在未启动或启动失败时做出）等下次启动核心时由 `manifest::prepare_selected` 生效。

### 6.6 测试 API 与状态

`test_api.rs` 仅在环境变量 `VEYRASUB_GUI_TEST=1` 时启动：绑定 `127.0.0.1:0`，把端口写到 `<app_dir>\runtime\gui-test-port.txt`；HTTP `GET /api/gui-state`（以及 `/health`、`/api/health`）返回 JSON。`build_state` 合并：

- 主窗共享状态：`gui_pid`/`pid`、`dpi_scale`、`main_window_rect`、`main_window_client`、`main_window_hwnd`/`main_hwnd`、`window_rect`、`status`、`backend_url`、`backend_pid`、`devices`、`devices_loading`、`selected_device`、`selected_device_name`、`config`、`last_error`、`hits`、`resources_loaded`、`resources_total`、`packets_sent`、`worker`、`worker_detail`、`generation`、`updated_ms`；
- 编辑器（若有）的 `editor_open`、`editor_rect`、`editor_hwnd`、`draft`、以及带 `window:"editor"` 的 `hits`（`hits` 的每个元素含 `id`、`label`、`kind`、`rect`、可选 `color`、`on`、`disabled` 等）。


## 7. 配置数据模型（`src\config.rs`）

### 7.1 JSON 形状

`<app_dir>\config.json` 示例（完整默认值见 [README 的配置一节](../README.md#配置)）：

```json
{
  "opacity": 0.94,
  "mode": "bilingual",
  "delay_ms": 0,
  "visible": true,
  "regions": {
    "talk": {
      "x": 48, "y": 500, "width": 1270, "height": 200, "font_size": 32,
      "color": "#FFFFFF", "linger_ms": 1000, "lyric_lines": 3,
      "background_color": "#0B0E17", "background_opacity": 0.76,
      "shadow_enabled": true, "shadow_color": "#000000", "shadow_opacity": 0.86,
      "shadow_blur": 2.0, "shadow_offset_x": 1.5, "shadow_offset_y": 2.0
    },
    "music": { "...": "x 48, y 24, 1270×300, 字号 36, 文字色 #FFE4A3，lyric_lines 默认 3（1–7，仅本区生效），其余同上" },
    "npc":   { "...": "x 48, y 340, 820×145, 字号 30, 文字色 #DDF4FF，其余同上" },
    "police":{ "...": "x 888, y 340, 430×145, 字号 30, 文字色 #FFE4D6，其余同上" }
  },
  "resource_dir": "",
  "enabled_kinds": ["radio", "music", "npc", "police"]
}
```

- 四个区域固定为 `talk`、`music`、`npc`、`police`。`talk` 收 `radio`、`podcast`、含非警察通道的真正 `mixed`（标签“对话”），以及未知 `source_kind`（`RegionKey::from_source_kind` 的回退，标签“字幕”）；`police` 收 `police` 与全警察通道的 `mixed`（标签“警察”）；音乐只由 `music` 快照驱动；`npc` 只收 NPC 对话。
- `mode` 序列化为 `bilingual`、`zh_only`、`zh_priority`、`source_only` 之一。
- 0.6.1 每区 16 个字段 = 0.2.x 的 6 个（`x`、`y`、`width`、`height`、`font_size`、`color`）加 0.3.0 的 8 个样式字段（`background_color`、`background_opacity`、`shadow_enabled`、`shadow_color`、`shadow_opacity`、`shadow_blur`、`shadow_offset_x`、`shadow_offset_y`）加 0.5.0 的 `linger_ms`（延迟消失，整数毫秒）加 0.6.1 的 `lyric_lines`（音乐可见歌词条数，默认 3，1–7，仅 `music` 的值生效；其他三区虽然也写这个字段但不影响显示）。
- 顶层 `resource_dir` 是资源根目录（字符串，默认空），不是字幕样式字段，没有编辑控件；0.5.0 新增 `enabled_kinds`（识别类别，默认四类全选），由主窗口资源卡胶囊和编辑器底栏多选共同写入。

### 7.2 默认值、清洗与容错

| 字段 | 默认 | 有效范围/规则 |
|---|---|---|
| `opacity` | 0.94 | 0.20–1.00（非有限回 0.94）；0.3.0 下限由 0.25 降为 0.20 |
| `mode` | `bilingual` | 其余三个枚举值见上 |
| `delay_ms` | 0 | 夹到 −2000..5000（编辑器只提供 0–2000） |
| `visible` | `true` | bool |
| `resource_dir` | `""` | 字符串；`sanitize` 时 `trim()`，空表示未指定；非字符串在 `validate_wire` 阶段拒绝 |
| `enabled_kinds` | `["radio","music","npc","police"]` | 非空字符串数组，元素只能是四类；`validate_wire` 拒绝非数组、空数组、非字符串与未知类别；重复项允许并在 `sanitize` 去重，按 `radio`、`music`、`npc`、`police` 顺序输出；`sanitize` 丢弃未知项，若一个都不剩则回退四类全选 |
| `regions.*.x` / `y` | 见下 | x∈0..7680，y∈0..4320（再在打开编辑器时夹回当前工作区） |
| `width` / `height` | 见 README | 200..3840 / 100..2160 |
| `font_size` | talk 32 / music 36 / npc 30 / police 30 | 16..96 |
| `color` | talk `#FFFFFF`、music `#FFE4A3`、npc `#DDF4FF`、police `#FFE4D6` | 必须是 `#RRGGBB` 形式；非法回退各自默认 |
| `linger_ms` | `1000` | 非负整数（`u32`）；`validate_wire` 拒绝负数、小数、字符串、null、布尔；`sanitize` 将超过 60000 的值夹到 60000；0 合法 |
| `lyric_lines` | `3`（四区结构体默认值相同，仅 `music` 被消费） | 音乐区配置的可见歌词条数上限，按歌词条目计（一条歌词折成多行仍算 1 条）；区域高度足够时，配置的 N 条非空条目会经统一自适应字号完整显示在歌词视口内（区域较矮时按槽位角色名义单行高度统一缩小字号与间距，下限 34%；默认 N=1/3 不缩、N=5 约 0.925、N=7 约 0.693；高度 520 时 N=5/7 不缩）；极长折行仍可能超出可视区而被裁切；另有 1 条隐藏预载不计入。`validate_wire`：字段若存在必须是无符号整数且 ≤ `u32::MAX`（负数、小数、字符串、布尔、null 报“必须是非负整数”并令配置读取失败）；`sanitize`：0 回默认 3，其余夹到 1–7；`config::MIN_LYRIC_LINES=1`、`MAX_LYRIC_LINES=7`、`DEFAULT_LYRIC_LINES=3`。运行中保存后立即调用 `music.set_visible_lines` 重建队列，不重启 worker |
| `background_color` | `#0B0E17` | `#RRGGBB`；非法回退 `#0B0E17` |
| `background_opacity` | 0.76 | 0..1；非有限回默认 |
| `shadow_enabled` | `true` | bool |
| `shadow_color` | `#000000` | 非法回退 `#000000` |
| `shadow_opacity` | 0.86 | 0..1 |
| `shadow_blur` | 2.0 | 0..16 |
| `shadow_offset_x` | 1.5 | −8..8 |
| `shadow_offset_y` | 2.0 | −8..8 |

- **各区域默认几何**：`talk` 48,500,1270×200；`music` 48,24,1270×300；`npc` 48,340,820×145；`police` 888,340,430×145。背景色、背景不透明度（0.76）、阴影（开启、`#000000`、0.86、模糊 2.0、偏移 1.5/2.0）与 `linger_ms=1000` 四区相同。
- **旧配置兼容**：`RegionConfig` 的自定义反序列化对缺字段用该区默认值补全；`Config` 的未知字段被忽略；0.5.0 及更早的配置缺少 `police`、`linger_ms`、`enabled_kinds` 时分别取 `police` 默认几何/样式、`linger_ms=1000`、四类全选；0.6.0 及更早缺少 `lyric_lines` 时四区均取默认 3。旧版 0.2.x–0.6.0 的 `config.json` 都可直接用。反向不保证：0.6.0 及更早版本不认识 `lyric_lines`，打开后保存会丢掉该字段（下次用 0.6.1 读取时回到默认 3）。
- **严格类型**：`Config::deserialize` 先用 `validate_wire` 做 JSON 类型校验（如根必须是对象、`regions` 必须是对象、数值必须是数字、`resource_dir` 如果存在必须是字符串、`enabled_kinds` / `linger_ms` / `lyric_lines` 按上表校验）；结构或类型错误使整个读取失败。核心在 `main.rs` 捕获后写日志“加载配置失败，本次使用默认配置：…”并以内存默认运行，**不自动覆盖磁盘上的坏文件**；GUI 的状态查询也能看到核心仍在运行。HTTP `POST /api/config` 对同一校验失败返回 400，不写盘。
- **清洗**：`Config::sanitize()` 对整体和每区执行上表的 clamp/回退（`lyric_lines==0` 回 3，其余夹到 1–7）；所有 `f32` 值经 `finite_clamp`（NaN/Inf 回默认），颜色经规范化（接受大小写 hex）。保存前和核心收到 `POST /api/config` 后都会 sanitize，因此磁盘上不会写出 0、负数或大于 7 的 `lyric_lines`（负数/小数/错误类型在 `validate_wire` 阶段即拒绝）。手改 `lyric_lines` 为 8 不会报错，读取后按 7 生效但不自动回写；手改为 `-1` 或 `3.5` 会让整个配置读取失败并使用默认配置（详见 §8.1）。
- **写盘**：`config::save` 先写同目录临时文件再重命名，避免半截 JSON；读失败时不写。

### 7.3 设备记忆

`ui-state.json` 由 GUI 管理，与 `config.json` 分开：它记设备选择（`device_id`/`device_name`/`device_label`；没有显式选择时 `device_id: null`），据此填 `BackendSnapshot.selected_device` / `selected_device_name`。0.3.0 会**尽力迁移**旧 `launcher.json` 里的设备选择，但仅在 `ui-state.json` 不存在或不是合法 JSON 时读取；`ui-state.json` 一旦存在且合法就以它为准。旧 Tk 启动器的其他偏好（主题等）不会迁移到 0.3.0 的样式；旧的 `config.json` 本身仍可读。设备列表每次刷新来自核心的 `--list-devices`，不持久化。

## 8. 核心识别

同一查询时刻，各通道复用同一视图、窗口长度和密度下的声纹。频谱按视图和长度缓存，查询结束即释放。索引通过文件读取器访问，字幕数据库通过系统 SQLite 只读打开。
紧凑索引查询达到 4096 个命中且最低票数为 3 至 255 时，Rust 在排序前按录音和每 32 帧的偏移区间估算票数上限。一个候选的有效命中彼此最多相距两帧，因此每个区间首尾各两帧的命中全部保留。其余命中只有在区间总票数不足时才会被排除。当前跟踪录音的全部证据继续参与切换判断。
更多细节见 [引擎与回放](NATIVE_PROBE.md) 及 [性能记录](ENGINE_COMPARISON.md)。
