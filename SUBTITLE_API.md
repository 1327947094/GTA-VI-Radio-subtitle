# VeyraSub 本机字幕分享接口

本文对应 **VeyraSub 0.6.16**，接口版本为 `1`。接收端只需定时请求本机的 `GET /api/subtitles`，无需令牌、识别资源或音频采集权限。

## 1. 快速接入

1. 在 VeyraSub 中选择或导入识别资源，启用需要识别的资源类型。
2. 在主页面「识别资源」下方的「字幕分享」卡片勾选要分享的类型，打开分享开关。**无需点击「启动字幕」**。核心会自动启动，桌面不会显示字幕。
3. 点击接口地址右侧的复制图标。将下方示例地址替换为复制的完整地址，在终端运行以下命令。

```shell
curl "http://127.0.0.1:49152/api/subtitles"
```

如果返回以下内容，说明分享已开启，当前没有可分享的字幕。端口和 `rev` 仅为示例。

```json
{"version":1,"enabled":true,"rev":1,"items":[]}
```

### 两个开关如何配合

从 0.6.15 起，两项功能可以按任意顺序启动，共用一个识别核心。下表描述主窗口操作完成后的稳定状态。

| 桌面字幕 | 字幕分享 | 核心与接口 | 接收端处理 |
| --- | --- | --- | --- |
| 未启动 | 开启 | 核心后台识别，接口可用 | 正常读取字幕 |
| 已启动 | 开启 | 同时显示和分享，接口可用 | 正常读取字幕 |
| 已启动 | 关闭 | 核心继续运行，接口返回 `enabled=false` 和空数组 | 清屏，继续轮询原地址 |
| 未启动 | 关闭 | 核心退出，原地址失效 | 清屏，恢复分享后核对地址 |

只要核心没有退出，启动或停止桌面字幕都不会更换分享地址。临时隐藏悬浮窗也不会停止分享。若只开启了分享，关闭分享后连接可能直接断开，接收端不能依赖最后一次空响应来清屏。

### 资源选择

首次使用时分享默认关闭，四类分享类型默认全选。可在运行中多选或取消，关闭分享后保留类型选择。分享只输出同时满足以下条件的资源——已启用识别、已选中分享、当前有识别结果。选择分享类型不会自动启用对应识别。

| 界面 | resource | 内容 |
| --- | --- | --- |
| 电台 | radio | 电台和播客 |
| 音乐 | music | 歌名、歌手和当前歌词 |
| NPC | npc | NPC 对话 |
| 警察 | police_unified | 警频字幕，可能有多行 |

## 2. 在接收软件中填写地址

在主界面「字幕分享」卡片点击接口地址右侧的复制图标，将复制的完整地址直接粘贴到接收软件的 URL 输入框。地址已包含端口和 `/api/subtitles`，无需再拼接路径，也无需读取 VeyraSub 的任何文件。

核心重启后端口可能改变。如果原地址持续无法连接，请确认分享已开启，重新复制主界面显示的地址并更新接收软件。

## 3. 获取快照

对完整地址发起普通 GET 请求，无需令牌或自定义请求头。仅监听本机 127.0.0.1，Host 要带端口。字幕接口允许跨域读取，开启后，能访问此本机地址的软件和网页均可读取所选字幕。浏览器自身的本地网络权限限制仍可能生效。配置和控制接口继续独立鉴权。

```http
GET /api/subtitles HTTP/1.1
Host: 127.0.0.1:49152
Connection: close

```

成功时返回 HTTP 200 和 UTF-8 JSON。接口返回当前完整快照，不支持历史回放、长轮询或按类型传参筛选。需要部分类型时，可在接收端按 `resource` 过滤。

**分享关闭但桌面字幕仍在运行**

```json
{"version":1,"enabled":false,"rev":26,"items":[]}
```

**多个资源同时有字幕**

```json
{
  "version": 1,
  "enabled": true,
  "rev": 27,
  "items": [
    {"resource":"npc","source":"Hello!","translation":"你好！"},
    {"resource":"police_unified","source":"Unit 2, respond.","translation":"二号单位，请回答。"}
  ]
}
```

### 音乐首读与切歌

首次请求直接使用主界面复制的地址。首次读到音乐或换歌时，音乐项会附带整首 `lyrics`。每行包含索引、原文、译文和相对歌曲起点的秒数，时间区间包含开始、不包含结束。前奏也能取得整首歌词。纯音乐没有歌词时返回空数组。

```json
{"version":1,"enabled":true,"rev":28,"items":[{
  "resource":"music","track_id":"1234-28","audio_id":"demo","title":"Night","artist":"Demo","instrumental":false,
  "index":0,"start_seconds":1.5,"end_seconds":4.2,"source":"Stay here.","translation":"留在这里。",
  "lyrics":[
    {"index":0,"start_seconds":1.5,"end_seconds":4.2,"source":"Stay here.","translation":"留在这里。"},
    {"index":1,"start_seconds":4.2,"end_seconds":7.1,"source":"Until dawn.","translation":"直到黎明。"}
  ]
}]}
```

支持 Cookie 的客户端可保留服务返回的 `veyra_track`。其他客户端请缓存完整歌词后，在后续请求中附加 `?known_track=1234-28`，值取实际返回的 `track_id`。标识匹配时只返回当前行和歌曲基本信息。

```json
{"version":1,"enabled":true,"rev":29,"items":[{
  "resource":"music","track_id":"1234-28","audio_id":"demo","title":"Night","artist":"Demo","instrumental":false,
  "index":1,"start_seconds":4.2,"end_seconds":7.1,"source":"Until dawn.","translation":"直到黎明。"
}]}
```

换歌后旧标识自动失效，请替换本地缓存。若没有 Cookie 也没有回传标识，每次请求都会收到全量歌词。多个接收端应各自维护标识。显式参数优先于 Cookie，使用 `?known_track=` 可强制重新获取整首歌词。标识只用于缓存，无需鉴权。

### 字段说明

| 字段 | JSON 类型 | 含义 |
| --- | --- | --- |
| `version` | 整数 | 接口版本，当前为 `1` |
| `enabled` | 布尔值 | 当前能否输出分享数据。核心刚启动、应用配置期间也可能短暂为 `false` |
| `rev` | 整数 | 当前核心发布的分享状态或内容发生变化时递增，跨进程不可比较 |
| `items` | 数组 | 当前有效的字幕，每个资源类型至多一项 |
| `items[].resource` | 字符串 | 资源类型，见第 1 节 |
| `items[].source` | 字符串 | 原文，音乐没有当前歌词时为空字符串 |
| `items[].translation` | 字符串 | 译文，没有译文时为空字符串 |
| `items[].title`、`items[].artist` | 字符串 | 仅音乐返回，分别为歌名和歌手 |
| `items[].index` | 整数或 `null` | 仅音乐返回，表示当前歌词索引。前奏、间奏或纯音乐可能为 `null`，仍可显示歌曲信息 |
| `track_id`、`audio_id` | 字符串 | 本次歌曲缓存标识、音频资源标识 |
| `instrumental` | 布尔值 | 是否为纯音乐 |
| `start_seconds`、`end_seconds` | 数字或 `null` | 当前行起止秒数，无当前行时为空 |
| `lyrics` | 数组，可省略 | 首读或切歌返回的完整时间轴 |

### 轮询与清屏

- 用整份 `items` 替换上一帧，移除本次缺失的资源。按纯文本显示并保留换行。整首歌词请按 `track_id` 单独缓存，后续快照省略 `lyrics` 时保留缓存。
- `enabled=false` 或 `items=[]` 时立即清屏。配置切换时 `enabled` 可能改变而 `rev` 不变，同一地址下去重请同时比较 `enabled` 和 `rev`。断线或更换地址后重置缓存。
- 推荐每 100–200 毫秒请求一次，不并发堆积请求。快照无历史回放，短于轮询间隔的变化可能错过。
- 403 表示 Host 不符合要求，请使用复制的原始地址。连接失败、超时或 HTTP 错误时清屏，等待约 1 秒后重试原地址。不要将请求重定向到外部地址。

## 4. Python 3 接收示例

将以下代码保存为 `receiver.py`，运行 `python receiver.py`，然后粘贴从主界面复制的完整接口地址并按回车。示例只用标准库。按 Ctrl+C 退出，更换地址时重新运行即可。

```python
import http.client
import json
import re
import sys
import time

url = input("请粘贴主界面复制的字幕分享地址：").strip()
match = re.fullmatch(r"http://127\.0\.0\.1:([0-9]{1,5})/api/subtitles", url)
if not match or not 1 <= int(match[1]) <= 65535:
    sys.exit("地址无效，请从主界面重新复制完整的字幕分享地址。")
port = int(match[1])

def render(items):
    lines = []
    for row in items:
        source, translation = row["source"], row["translation"]
        text = translation or source or row.get("title", "")
        if translation and source and translation != source:
            text += "\n" + source
        lines.append(f"[{row['resource']}] {text}")
    print("\n".join(lines) if lines else "[清屏]", flush=True)

def fetch(track):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=1)
    try:
        conn.request("GET", "/api/subtitles?known_track=" + track)
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(response.status)
        return json.load(response)
    finally:
        conn.close()

track, lyrics = "", []
last = None
retrying = False
while True:
    try:
        data = fetch(track)
        if data["version"] != 1:
            raise ValueError("不支持的接口版本")
        song = next((r for r in data["items"] if r["resource"] == "music"), None)
        if not song:
            track, lyrics = "", []
        elif "lyrics" in song:
            track, lyrics = song["track_id"], song["lyrics"]
            print(song["title"], "已缓存歌词行数", len(lyrics), flush=True)
        key = (data["enabled"], data["rev"])
        retrying = False
        if key != last:
            render(data["items"] if data["enabled"] else [])
            last = key
        time.sleep(0.15)
    except (OSError, ValueError, KeyError, http.client.HTTPException):
        if not retrying:
            render([])
            print("读取失败，正在重试。若端口已变，请按 Ctrl+C 退出并重新粘贴地址。", flush=True)
            retrying = True
        track, lyrics = "", []
        last = None
        time.sleep(1)
```

