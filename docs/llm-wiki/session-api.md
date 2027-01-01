# Local session API（列表 + 续跑 + 新建 + 状态）

不同会话同时提交消息时，各自等待连接。快速切换聊天仍只保留最后一次导航。
请求超时且尚未取得连接锁时会退出队列，不影响正在连接的其他会话。
用户消息写入日志后，应用继续完成图片识别等准备工作，调用方可凭原请求键查询同一份回执。

#626 第一刀：给**同一台机器上的外部应用**列 Grok App 会话，再用 **App session id + 提示词**续跑**同一条**。

#1356 第二刀（核心）：在**已经存在且已信任**的项目里新建一条 App 会话并开第一轮，以及按 id 查询这一条的阶段。不是 Remote IM。不自动把文件夹加进项目，不绕过信任门。

#1356 第三刀：可选 `worktreePath` 把新会话的工作目录指到该项目仓库里**已经存在**的 git worktree（或项目根本身）。会话仍挂在原来的 `projectId` 上，侧栏分组不变。不创建 worktree，不把 worktree 注册成新项目。

## 范围（做了 / 不做）

| 做 | 不做 |
|----|------|
| 列出 App 会话（磁盘 `sessions_index`） | 打断正在进行的一轮 |
| `session id + prompt` 续跑同一条 | 无鉴权 / 监听非 loopback |
| `POST /v1/sessions` 在已信任项目里新建并开第一轮 | 项目不存在时自动 `add_project`，或绕过信任门 |
| `GET /v1/sessions/{id}` 返回阶段 + 末条助手预览；有 worktree 时带回 `worktreePath` | 调用 `git worktree add` 或任何会创建 checkout 的命令 |
| `worktreePath`：cwd 用该仓库已有 worktree，`projectId` 仍是原项目 | 任意目录、符号链接逃逸、`..`、不存在的路径、SSH 项目上的 `worktreePath` |
| `source` 写入会话记录（≤32 个 `[a-z0-9_-]`） | `source` 的侧栏 / Kanban badge 与过滤 |
| 回环 HTTP + 同路径 CLI（含 `--session-new`） | 应用退出后排队落盘再补发 |
| 发送需要 App 或托盘在跑 | 把会话 `mode` 当成 mock 传给 `connect` |
| 该会话正在跑一轮（绘画 / 工具 / 流式）→ **入跟进队列**，GUI 队列条同步 | 新造 token / cost 统计（Host 没有现成的会话级持久聚合，响应里不带） |

## 身份

- **session id** = Grok App session id（侧栏「复制会话 ID」）。默认**不是** CLI agent session id。见 [session-continuity.md](./session-continuity.md)。
- 列表字段：`id` · `title` · `projectId` · `projectName` · `updatedAt` · `archived` · `pinned`。

## HTTP（仅 127.0.0.1，token 门）

App 启动后 Host 绑定 `127.0.0.1:0`，把 `{url, token, pid}` 写到：

`{app_data}/session-api.json`（unix `0600`）

启动时先在同目录的私有临时文件中写完连接信息，关闭后再原子替换。客户端在启动过程中读取时，可以得到上一版或当前版的完整内容。需要连接指定进程时仍要核对 PID。

| 方法 | 路径 | 说明 |
|------|------|------|
| GET | `/v1/health` | 探活。JSON：`{ ok, connectLockBusy }`。`connectLockBusy: true` 表示会话通道卡住，App 仍在跑 |
| GET | `/v1/sessions?include_archived=` | 列表 |
| POST | `/v1/sessions` | 新建并开第一轮。body：`{ "projectPath" \| "projectId", "title"?, "prompt", "idempotencyKey"?, "source"?, "worktreePath"? }`。成功：`{ sessionId, status: "turn_started", ok: true }`（与续跑同一 `TurnResult` 形状） |
| GET | `/v1/sessions/{id}` | 单条状态。见下表 |
| POST | `/v1/sessions/{id}/turns` | 续跑。body：`{ "prompt", "idempotencyKey"? }` |

鉴权：`Authorization: Bearer <token>` 或 `x-grok-token`。设置页**永不展示 token**，只给「打开令牌文件位置」。

续跑结果 `status`：

| status | HTTP | 含义 |
|--------|------|------|
| `turn_started` | 200 | 已 `connect` + `send_message`，同一条 App session |
| `queued` | 202 | 该会话正在跑一轮（绘画 / 工具 / 流式）。提示词**落盘**并由 Host 在本轮结束后 drain；主窗口若在则发 `session://send_queue` 给队列条展示。**不打断**当前轮 |
| `busy` | 409 | 保留：无法入队时的冲突（正常路径走 `queued`） |
| `not_found` | 404 | 没有这条 App session |
| `app_not_running` | 503 | **CLI 侧**：连不上 loopback（没有在跑的 Host）。HTTP 超时 / 5xx **不是**这个状态 |
| `retry_later` | 503 | 连接超过 15 秒、达到代理进程上限（`PROCESS_LIMIT`），或队列已满、无法保存（`queue unavailable`）。稍后重试时沿用原幂等键 |
| `error` | 400 | 空 prompt、项目未信任或连接失败等。目标会话断开时，`message` 保留 `AUTH_FAILED` 等错误码，不写入提供商原始错误。CLI 也把 HTTP 超时映射成 `error` |

队列最多接受 200 条等待消息。达到上限后保留已接受的消息，新的请求返回 `retry_later`。只有队列成功写入后才返回 `queued`。

已经接受的消息在排队和派发交接期间保持 `running`，实际审批和错误优先。Grok Build 首个 `initialize` 回复最多等待 60 秒。超时归为 `CONNECT_FAILED`，HTTP 的 15 秒等待上限不变。

已入队的消息遇到 `AUTH_FAILED` 时，Host 保留该会话的队首、顺序和回执，并停止反复启动 CLI。恢复认证后重新连接该会话，连接就绪时自动续发。其他会话仍可发送，临时连接失败和 `retry_later` 不触发认证暂停。

`idempotencyKey` 命中则回放上次结果（磁盘 cap 200，续跑与新建共用同一个文件）。续跑按会话 ID 和 key 去重，兼容本会话的旧记录。同一会话并发提交相同 key 只派发一次。重复请求会返回原回执，即使原先返回 `queued` 也不会重新插入队列或通知界面。续跑的 `retry_later` 可以用原 key 重试。新建的 key 使用独立的 `session-new:` 前缀。校验失败（空 prompt、`source` 非法、项目找不到 / 未信任 / 路径缺失、`worktreePath` 不合法）**不写入**幂等记录，修好后可以用同一个 key 再试。会话行一旦写进 `sessions_index`，结果就会记住（含第一轮 `retry_later` 或连接失败），同 key 再请求不会再开第二条。

新建走和侧栏第一条消息相同的 Host 函数：`store::create_session` + `bind_default_workspace_if_unbound`，然后 `prepare_send` + `dispatch_turn`（`connect` 的 `mock_mode` 仍是 `None`，不把会话 `mode` 当 mock）。带了合法 `worktreePath` 时，行落盘后调用 `set_session_worktree`（与侧栏 `session_set_worktree` 同一存储）：`project_id` 不变，`worktree_path` 写成 canonicalize 之后的目录。`prepare_send` 已优先用这个路径当 cwd，所以第一轮和之后的续跑都在该 worktree 里。`bind_default_workspace_if_unbound` 仍只继承原项目的附加根，不把 worktree 写成新项目，也不绕过信任门。`source` 写在会话索引行上。HTTP 列表不带它；`GET /v1/sessions/{id}` 带 `source`，并在有 worktree 时带 `worktreePath`。界面本刀不展示 badge。

`worktreePath` 省略或空白 = 不绑定，cwd 仍是项目目录。非空时必须同时满足，否则 400，且不建会话：

| 条件 | 失败文案 |
|------|----------|
| 绝对路径 | `worktreePath must be an absolute path` |
| 路径里没有 `..` | `worktreePath must not contain ..` |
| 存在，且 canonicalize 之后是目录（跟随符号链接） | `worktreePath does not exist` / `worktreePath is not a directory` |
| 不是 SSH 项目 | `worktreePath is not supported for SSH projects` |
| canonicalize 之后等于该项目根，或等于 `git -C <项目> worktree list --porcelain` 里某一条（比较的是两边 canonicalize 之后的路径） | `worktreePath is not a worktree of this project` |

只跑 `worktree list --porcelain`。不跑 `worktree add` / `remove`。符号链接如果指到仓库外，canonicalize 之后对不上列表，同样 400。

`GET /v1/sessions/{id}` 成功体：

| 字段 | 含义 |
|------|------|
| `id` `title` `projectId` `projectName` `updatedAt` | 索引行 |
| `source` | 有则返回 |
| `worktreePath` | 有绑定的 worktree 时返回 canonicalize 之后的绝对路径。没有则省略 |
| `status` | `running`（连接中 / 流式 / 工具仍开 / 已入队等待派发）· `needs_input`（权限、提问、计划门；优先于 running）· `error`（Host `last_error`，或空闲时最后一条助手是错误）· `idle`（含「幽灵 Streaming」：FSM 停在 Streaming 但没有 prompt / 工具 / 门） |
| `errorCode` | 可选。仅在 `status=error` 且原因已知时返回 Host 的固定错误码，如 `NETWORK_PROVIDER`。等待重新登录的队列返回 `AUTH_FAILED`。历史消息可能没有错误码。此字段不含原始错误文本。 |
| `lastAssistantMessage` | 最后一条非 marker 助手正文，最多 2000 个字符，超出末尾加 `…` |

没有这条会话 → 404 `not_found`。

长会话查询会先读取 `messages.json` 的文件头和末尾，合计最多 256 KiB。仅当文件末尾能按 App 的紧凑格式解析出完整消息，且能确定最后一条有效助手回复或错误时，才用这段数据生成预览。空错误仍会参与状态判断。超长末条、边界不清或旧格式会沿用完整读取。每次查询都重新打开文件，能看到同长度改写和撤销。快速读取不校验跳过的旧正文。

## CLI（不抢焦点）

必须在 `tauri::Builder` **之前**拦截，避免 `single-instance` 把主窗口拉到前台。

```text
grok-app --sessions
grok-app --sessions --include-archived
grok-app --session-send <session-id> --prompt "…"
grok-app --session-send <session-id> --prompt-file ./note.md
grok-app --session-send <session-id> --prompt "…" --idempotency-key k1
grok-app --session-new --project <path> --title "…" --prompt-file ./job.md
grok-app --session-new --project <path> --prompt-file ./job.md --idempotency-key k1 --source grok-bot
grok-app --session-new --project <path> --worktree <path> --prompt-file ./job.md
```

- `--sessions`：优先打回环；没有 App 则读磁盘索引。
- `--session-send` / `--session-new`：必须有正在跑的 App（或托盘）。**连不上端口** → `app_not_running`，exit 2。**HTTP 超时 / 5xx** → `error`（带原始信息），exit 1；不要把它当成 App 没开。正在跑一轮时回 `queued`（exit 0），不抢窗口、不打断。`--session-new` 只接受已信任项目的路径（`--project`）；HTTP 另外可以用 `projectId`。`--worktree` 可选，规则与 HTTP `worktreePath` 相同。
- 二进制名随安装变化（macOS `.app` 内可执行文件 / Windows exe）。设置 → 运行时 → 连接 可把用户级命令装到 `~/.local/bin/grok-app`（指向当前正在跑的二进制）。

## Host 路径

`src-tauri/src/session_api.rs`

1. `prepare_send`：会话必须已在索引里；绑定项目须 `trusted` + `path_ok`；cwd 优先 `worktree_path`。
2. `dispatch_turn`：若 `session_turn_busy`（含绘画 / 工具 / `prompt_in_flight`）→ `enqueue_while_busy`（落盘 + 可选 GUI 事件），**不** `connect` 抢槽。空闲才 `connect` + `send_message`。HTTP 层 **15s** 超时回 `retry_later`。
3. 发送竞态仍 `still running` / `task_already_running` → 同样入队，不回硬 `busy`。
4. 主窗口 `useSendQueue(acceptExternal)` 把事件 merge 进现有跟进队列（`source: external`，**只展示**；Host drain 真正发送）。副窗口不听，避免双发。

## Settings

**运行时 → 连接** · `runtime.sessionApi` · 锚点 `settings-anchor-sessionApi`。

只读状态 + 令牌文件路径 + 打开位置。**安装终端命令**写到 `~/.local/bin/grok-app`（Unix symlink；Windows 为带标记的 `.cmd` shim），目标是 `current_exe`。不 sudo、不改 `~/.zshrc`。已有非本应用文件则拒绝覆盖。新终端仍需自行保证 `~/.local/bin` 在 `PATH`。

新条目必须进 `settingsCatalog`。

## 故障排查

### `app_not_running` 的真实含义

| 现象 | 含义 | 怎么处理 |
|------|------|----------|
| 没有 `session-api.json` / 连不上 127.0.0.1 端口 | App 确实没在跑（或托盘已退出） | 启动 App 或留在托盘 |
| CLI 报 `app_not_running` 但探活其实 200 | **旧 CLI 把任何 HTTP 错误（含超时）都映射成这个报文** | 升级 App；看 JSON `status` 字段，不要只看这句话 |
| `POST /turns` 超时 / `retry_later` | Host 正在 connect，或 `connect_lock` 被卡住的握手占住 | 等 ≤90s 或看 `/v1/health` 的 `connectLockBusy`；不要立刻连发重试（会堆僵尸 `grok.exe`） |
| `/v1/health` 的 `connectLockBusy: true` | App 活着，会话通道卡住 | 等 wall-clock abort 放锁；一直 busy 则重启 App |
| `/v1/health` 自己也超时 | 多半是调用方超时（CLI 默认 8s）或 runtime 被阻塞 IO 卡死 | 先确认 token；若 lockBusy 探活都 >1s，属于另一类 bug |

### Windows 代理

Grok App **启动时**读系统代理，子进程继承 App 环境。命令行派活的 CLI **自身**不读系统代理设置。若子进程连不上上游（握手 wedge）：

1. 把 `HTTPS_PROXY` / `HTTP_PROXY` 设成**用户级/系统级环境变量**
2. **彻底退出再启动** Grok App（托盘右键退出，不是关窗口）

### 派活建议

- 串行：上一轮 `turn_started` 且本轮结束后再发下一条
- 收到超时不要立刻重试轰炸

## 后续（本切片不做）

- 侧栏 / Kanban 的 `source` badge 与过滤
- 由本接口创建 git worktree（只接受仓库里已经有的）
- headless `grok` 导入、sub-agent 分组
- interrupt 模式
- 回执 / 完整 transcript 拉取
- token / cost 的新聚合
