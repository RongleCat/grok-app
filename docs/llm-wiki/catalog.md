# Grok Build 对齐：模型 / 推理 / 权限 / 模式

源码：`src/lib/grokCatalog.ts`（静态兜底）、`src-tauri/src/models_catalog.rs`、`src-tauri/src/agent_prefs.rs`。

## 模型

输入框旁的模型菜单按官方目录和已配置的提供商分组，支持名称或 ID 搜索、上下键和回车。常规设置中的可用模型是折叠的官方目录。第三方模型保留手选和手填上下文，打开菜单、窗口激活和启动应用均不发送测试推理。

本地 Grok Build 2.x 通过独立的 ACP `initialize` 读取 `_meta.modelState.availableModels`。该进程使用终端的官方 home，省略模型参数，不创建对话。目录来自当前账号，原样保留顺序、模型 ID、默认值、可选窗口和推理档位。按可执行文件、版本、home 与登录代次缓存 60 秒，并发读取共享一次初始化。仅当探测失败才短暂使用 Auto 兜底。登录或退出会使缓存失效。WSL 和独立 ACP 服务器保留原有目录路径。

| 来源 | 说明 |
|------|------|
| `_meta.modelState` | 本机 2.x 账号目录 |
| `models_cache.json` | 1.x 官方目录 |
| 静态兜底 | `grok-4.7`（默认）+ `grok-4.7-build-fast` + `grok-4.6` + `grok-4.5` |

探测：`scripts/probe-models.sh`。Host：`models_list_available`。

1.x Host 同时读取当前会话数据模式的 `GROK_HOME/models_cache.json` 与终端 `~/.grok/models_cache.json`，按有效 RFC3339 `fetched_at` 选择最新的完整目录。有效时间优先于缺失或无效时间；时间相同或两者均未知时保留当前 home 优先。模型、来源和刷新时间来自同一份快照，不合并旧目录，也不重新补齐最新目录已隐藏或移除的模型。损坏、缺失、空 `models` 的缓存跳过；没有可用快照才用静态兜底。最新快照若所有条目都标为隐藏，结果保持空。读取不改写共享配置，不递归扫描历史 `agent-proc` 目录。

## 2.x 快速模式

Grok Build 2.0.31 的速度选项与推理强度独立。输入框的模型菜单在「高级」里仅为明确支持的官方模型显示开关。用户按会话、模型选择，默认关闭，切换模型后恢复标准速度。账号更换和退出应用会清除选择。保留 1.x 的 Fast 模型，不向 2.x 添加旧 ID。自定义通道、Auto 和 CLI 隐藏的条目不提供该开关。

以当前 ACP 进程初始化的 `_meta.modelState.availableModels` 为准。模型 `_meta.modelOptions` 中应有唯一的 `fast` 布尔选项并声明字符串值 `"true"` 和 `"false"`。桌面及镜像发送时，按会话 ID 和模型 ID 核对目标。通过 `session/set_config_option` 设置 `configId: "fast"`，同时核对返回的 `configOptions` 中 model 与 fast 的 currentValue。复用标准速度回执时，进程、会话和模型必须一致。后台任务和旧版客户端没有指定速度时，若当前官方模型支持快速模式，须确认已恢复标准速度。切换会话不打断正在确认的请求。旧版进程完全没有该能力时只允许标准速度。确认失败或期间停止发送，不写入用户消息，不提交推理。

## 上下文窗口

CLI `models_cache.json` 的 `info.context_window` 是目录默认值（Grok 4.7 / Fast / 4.6 / 4.5 当前为 **256000**）。可选长度在 `info.context_windows`（当前 `[256000, 500000]`）。静态兜底与此相同。`initialize` 的 live 覆盖只改默认值，不抹掉列表。

列表多于一项时，Composer 高级菜单列出这些长度。选中后对**当前 live 会话**发 `session/set_model`，只带 `_meta.contextWindow`（正整数 token 数），不带 `reasoningEffort`，CLI 因此保持当前推理档。不改已保存的模型偏好。

`/context-window` 与 Grok Build pager 相同：接受 `256k` / `1m`（大小写不敏感）或原始 token 数；空参数给出用法和当前值；不在列表里则报未知。新对话还没有 `session/new` 时，选择会记在 composer 上并在第一次建会话的 `session/set_model` 里带上 `_meta.contextWindow`，菜单立刻显示新长度。只有一个或没有可选窗口时命令说明该模型不能选。缩到比当前用量更小的窗口时，自动压缩由 CLI 自己做。

自定义提供商仍在同一行手填 token，写入通道配置，不走这条 ACP。

`/context` 读取 live 会话的 `x.ai/session/info`（先 `_x.ai/session/info`）。用量菜单按 pager 拆成系统提示、消息、推理/开销、空闲，工具定义、技能、工作流、MCP 标成已经算进上面的行。自动压缩阈值和剩余 token 用快照里的 `autoCompactThresholdPercent`。没有活动会话时命令报错，不把这行发给模型。会话信息拿不到时，菜单仍用原来的角色估算。

Spawn 顺序（CLI 0.2.x）：

```text
grok --permission-mode <mode> agent --model <id> --reasoning-effort <e> [--always-approve] stdio
```

Flags **必须在** `stdio` 之前。连接后 `session/set_model` 再对齐一次。

## 推理强度（effort）

CLI `models_cache.json` 每模型可带 `info.reasoning_efforts: [{id,value,label,description,default}]`。Host 经 `AvailableModel.reasoningEfforts`（`isDefault`）下发。

2.x 的 `reasoningEfforts` 和 `contextWindows` 由模型声明。桌面和手机菜单可显示 `none`、`minimal`、`low`、`medium`、`high`、`xhigh` 和 `max`，只展示当前模型支持的值。Auto 和没有推理档位的模型隐藏强度控件，并在本地启动时省略强度参数。

旧目录的四档映射如下。
3 档模型（Grok 4.5）不展示「极高」；4 档官方模型（Grok 4.7、Grok 4.7 Fast、Grok 4.6）展示极高并 spawn `xhigh`。选中后映射为该模型真实 spawn / `reasoning_effort` 值。  
自定义通道若只配了部分 id（如 `low` / `high` / `max`，没有 `medium`）：**按 id 对号入座，缺档不展示**。不要当成 DeepSeek（DeepSeek 才把 `high` 映射到「中」）。同一 spawn id 不得同时勾选两档。

| UI 阶梯 | Grok 4.5 spawn | Grok 4.7 / Fast / 4.6 spawn | Grok 自定义(4档) | DeepSeek spawn |
|---------|----------------|----------------|------------------|----------------|
| 低 | `low` | `low` | `low` | `low` |
| 中 | `medium` | `medium` | `medium` | `high` |
| 高 | `high` | `high` | `high` | `xhigh` |
| 极高 | —（不展示） | `xhigh` | `max` | `max` |

解析顺序（真实可选值）：

1. **自定义通道 active** → 该提供商的 `efforts`（`app_efforts`）
2. 否则官方 catalog 的 `reasoningEfforts`（**以 CLI `models_cache` / `isDefault` 为准**）
3. 再回退：`grok-4.7` / `grok-4.7-build-fast` / `grok-4.6` → `GROK_4_6_EFFORTS`（`low` · `medium` · `high` · `xhigh`，默认 **xhigh**）；其余 → `GROK_BUILD_EFFORTS`（`low` · `medium` · `high`，默认 **high**）

自定义通道默认档（`GROK_CHANNEL_EFFORTS`，空白自定义点「恢复 Grok 默认」得到）：`low` · `medium` · `high` · `max`——4 档，`max` 映射极高 UI 槽（catalog kind `tier4`）。**Grok 中转预设**（Amux / 云驿 / AI98PRO）列出公开 API 的 `grok-4.7`、`grok-4.6`、`grok-4.5`（不含 Fast），思考档 `low` · `medium` · `high` · `xhigh`（默认 **xhigh**；显示名 Low / Medium / High / Extra high）。官方 `GROK_BUILD_EFFORTS` 仍为 3 档。

展示标签走 UI 阶梯 i18n（`effort.low|medium|high|xhigh`），不直接用上游 id 文案。

2.x 的后台服务会忽略启动参数里的推理档位。建会话、恢复、从预热进程接管和换模型时，按该进程 `initialize` 返回的模型和可选档位发送 `session/set_model` 的 `_meta.reasoningEffort`。新会话可同时指定 `contextWindow`。单独调整窗口时保持原推理档位。Auto 和未声明的档位不传。

1.x 和自定义通道保留 `--reasoning-effort <spawnId>`。Host **透传** catalog / 通道 id（含 `max` 等），不硬白名单仅 low/medium/high。切换通道时按阶梯对齐（极高在 3 档上钳到「高」）。中途修改：soft-disconnect agent → 下一条消息重连。无 `session/set_effort` RPC。

**1.x 产品默认（4.7）：** 官方冷启动与未设 prefs 时 model = **grok-4.7**、effort = **xhigh**。`grok-4.7-build-fast`（Grok 4.7 Fast）在官方菜单里可选，价格约为标准 4.7 的两倍，不进中转预设。CLI cache 可能同时把 `xhigh` 和 `high` 标成 default，Host/前端归一为 **xhigh**。用户可在 Composer 降为 high/medium/low 以缩短 TTFT。旧安装若全局 model 仍为历史产品默认 `grok-4.5`，先一次性抬到 `grok-4.6`；若 CLI `models_cache` 已列出 `grok-4.7`，再把空值或 `grok-4.6` 抬到 `grok-4.7`（显式 `grok-4.5`、Fast、自定义 id 不动；缓存还没有 4.7 时不抬，下次启动再试）。官方路由上旧 effort `high` 一次性抬到 `xhigh`（显式 low/medium/max 不动）。**存量会话 / 项目行**在 `official_effort_xhigh_rows_migrated` 下把 `effort: high` 且 model 为空或 `grok-4.6` 的行抬到 `xhigh`；`grok-4.5` 与自定义 id 不动。切到无 xhigh 的 catalog 时 resolve 层钳到该模型最高档。旧 effort `medium` 仍一次性抬到 high（3 档兜底）。

**Apply honesty（UI）**：纯 helper `src/lib/modelEffortApply.ts`。Composer 改模型 / 推理后 toast + 菜单 footer 说明生效路径：

| 控制 | 无 live Agent | Live Agent |
|------|---------------|------------|
| 模型 | `next_message`（下条消息 spawn） | `session/set_model` → `immediate_rpc`；不支持则 `soft_respawn` |
| 推理 | `next_message` | `soft_respawn`（无 set_effort） |

不得静默失败：prefs / set_model 错误经 `classifyModelEffortError` 分类 toast。

### 连接加速（Host）

| 手段 | 说明 |
|------|------|
| （非默认压 effort） | CLI 1.0 默认 **high**；要更快请用户在 Composer 选 medium/low，不要用产品默认偷偷降档 |
| `grok --no-auto-update agent … stdio` | 跳过启动时更新检查 |
| 进程复用 | 同 cwd + effort + YOLO 标志时，切会话只 `session/load\|new`，不 respawn CLI |
| 打开会话预热 | `openSession` 后台 `session_connect`，首发跳过冷启动 |

## 会话模式（mode）— 产品态

| App | 作用 |
|-----|------|
| `agent` | 默认编码 agent |
| `plan` | 计划模式（ACP `session/set_mode`） |
| `ask` | 询问 / 偏只读协作 |

实现：

1. 连接成功后 `session/set_mode`（尝试 `plan` / `ask` / `agent` 等候选 modeId）。  
2. 中途切换：优先 `set_mode`；失败则 soft-respawn。  
3. 按 `composerPrefsScope` 记忆。

## 后台等待（headless，CLI 0.2.117+）

首轮 agent turn 结束后，无头 `grok -p` 默认可等待后台 bash/monitor 与后台子代理完成。

| App 设置 | Spawn | 说明 |
|----------|-------|------|
| `backgroundWaitPolicy: "wait"`（默认） | 省略 flag | CLI 默认等待（自带超时） |
| `backgroundWaitPolicy: "no_wait"` | top-level `--no-wait-for-background` | 首轮结束即退出 |
| `backgroundWaitPolicy: "timeout"` + `backgroundWaitTimeoutSec` | top-level `--background-wait-timeout N` | N 钳制 **1–3600**（默认 600） |

- 纯 helper：`src/lib/backgroundWaitPolicy.ts`；Host：`acp_client::background_wait_spawn_flags*`。
- **Soft-fail**：CLI &lt; 0.2.117 或版本不可解析时省略非默认 flag（避免 clap 拒识导致 AGENT_CRASHED）。
- 生效路径：Remote IM headless、壁纸搜索 headless、ACP `agent stdio` 顶层（效果仍以 headless 语义为主；stdio 下 flag 可接受但主要无操作）。
- 更改后 soft-respawn（`settings_spawn`）。设置：Settings → General → Agent。
## 部分流式事件（headless，CLI 0.2.117+）

`--include-partial-messages` 仅在 `--output-format streaming-messages-json` 时生效，输出增量 `stream_event`（text/thinking delta）。

| App 设置 | Spawn | 说明 |
|----------|-------|------|
| `includePartialMessages: false`（默认） | 省略 flag；Remote IM 用 `streaming-json` | CLI 默认整消息 |
| `includePartialMessages: true` | `--output-format streaming-messages-json` + `--include-partial-messages` | 仅 CLI ≥ 0.2.117；更旧 soft-fail（保持 streaming-json、省略 flag） |

- 纯 helper：`src/lib/partialStream.ts`；Host：`acp_client::include_partial_messages_spawn_flags*` / `resolve_headless_stream_for_partial`。
- **Apply-path honesty**：`src/lib/partialStreamHonesty.ts` — `resolvePartialStreamApplyEffect` → `active` | `soft_omit` | `idle_off` | `host_only`；Settings 开关下按 CLI 版本显示 soft-omit / active 提示（应用内 ACP 聊天不发明 token 流）。
- **Soft-fail**：CLI &lt; 0.2.117 或版本不可解析时省略 flag，不切换 format。
- 生效路径：Remote IM headless（`grok -p`）；壁纸等仍用 `json` 时不会发 flag（纯 helper 按 format 门控）。
- 设置：Settings → Runtime → Pool。

## 内置工具 allowlist / denylist

| App 设置 | Spawn | 说明 |
|----------|-------|------|
| `disableWebSearch` | top-level `--disable-web-search` | 移除 `web_search` / `web_fetch` |
| `allowedTools: string[]` | top-level `--tools a,b` | 逗号分隔 tool id **allowlist**；空 = 省略（CLI 默认全部） |
| `disallowedTools: string[]` | top-level `--disallowed-tools a,b` | 逗号分隔 tool id **denylist** |

**并存规则：**

- 两者皆空 + 未关网页搜索 → CLI 默认（全部工具）。
- `allowedTools` 非空 → 仅允许列出的工具；`disallowedTools` 若也非空仍会从该集合中移除。
- 网页开关不写入 `disallowedTools` 数组，但 UI 把 web 工具视为已覆盖；纯 helper `effectiveDisallowedTools` 可合并展示。

常见芯片：`web_search` · `web_fetch` · `run_terminal_command`（caution）· `search_replace` · `write` · `Agent` · `spawn_subagent`；另支持 freeform 逗号列表。

更改后 soft-respawn（`settings_spawn`）。源码：`src/lib/allowedTools.ts`、`src/lib/disallowedTools.ts`、Host `AppSettings.allowed_tools` / `disallowed_tools`、`acp_client::allowed_tools_spawn_flags` / `disallowed_tools_spawn_flags`。

## 权限（含 YOLO）与 CLI `--permission-mode`

CLI enum（`grok --help`）：`default | acceptEdits | auto | dontAsk | bypassPermissions | plan`。

纯映射：`src/lib/permissionModeMap.ts`（前端）与 `src-tauri/src/acp_client.rs`（`cli_permission_mode` / `resolve_cli_permission_mode`）。

| App ID | CLI `--permission-mode` | Agent 配置 `[ui] permission_mode` | Claude `defaultMode` | 额外 Spawn |
|--------|-------------------------|-----------------------------------|----------------------|------------|
| `ask` | `default` | `default` | `default` | `--permission-mode default` |
| `accept_edits` | `acceptEdits` | `acceptEdits` | `acceptEdits` | `--permission-mode acceptEdits` |
| `allow_for_session` | `default`（Host 会话缓存；「会话内允许」按**工具族**记住，不是单条命令） | `default` | `default` | `--permission-mode default` |
| `auto` | `auto` | `auto` | `auto` | `--permission-mode auto` |
| `dont_ask` | `dontAsk` | `dontAsk` | `dontAsk` | `--permission-mode dontAsk` |
| `always_approve` | `bypassPermissions` | `always-approve` + `yolo=true` | `bypassPermissions` | `--permission-mode bypassPermissions` + `--always-approve` |
| （产品 mode=`plan`） | `plan`（YOLO 优先） | 不变 | 不变 | `--permission-mode plan` |

**优先级**：YOLO / `always_approve` → `bypassPermissions`；否则产品会话 mode=`plan` → `plan`；否则策略表。

权限按会话、项目、全局的顺序读取。未信任项目始终请求批准。修改权限后，
每个运行中或暂存的会话都按自己的项目和显式选择重新计算，只有权限改变的
会话需要换进程。等待审批或子代理还在运行时推迟更换。保存主题等其他设置
要保留当前权限，不能用表单里过期的值覆盖。

选择器显示主机返回的生效值。新会话还没有 ID 时，单会话权限先留在当前
草稿，首次发送通过 `session_create` 的 `permissionPolicy` 写入新会话。
取消草稿或切换工作区后丢弃。高级设置关闭 YOLO 时也必须退出绕过审批模式。

设置页的默认权限读取 `scopePermissionPolicy`，只改当前记忆范围。比如在有
单独审批要求的聊天里修改全局默认值，输入框仍显示该聊天的实际权限。
记忆范围由 `composer_prefs_scope_set` 单独保存。输入框和设置页提交权限时
都带上 `expectedScope`，范围过期时停止保存并提醒用户重新选择。
持久化修改后，主窗口和分离窗口收到 `session://permission-policy-changed`，
各自重新读取当前会话和项目权限，同一草稿已选的权限继续保留。

### Workflow 实时日志 + Goal 会话指示（1.0 GUI）

| 面 | 行为 |
|----|------|
| Workflows Settings smoke/run | Host 边跑边 emit `workflows://run-progress` → **live** log + 已用时；若仅有最终 blob → 诚实标 **batch log**（不假 live）；空日志 / CLI 缺失 / shared 不改写 `~/.grok` 有 soft-fail 说明；可复制日志 |
| Goal 会话 chip | 有 `goal_updated` 时显示阶段/进度/摘要；Composer `/goal` 已开但无事件 → **waiting** 虚线 chip（不发明进度） |

### CLI 版本芯片与 binary skew（1.0）


| 项 | 说明 |
|----|------|
| 硬门槛 | `≥ 0.2.112`（`versionSupported`）；更旧 → setup/Doctor fail |
| 推荐线 | **`≥ 1.0.0`**（`meetsRecommended`）；更旧仍可用，Runtime · CLI 软提示升级 |
| 探测 | Host `probe_cli` → `CliProbeResult`（含 `recommendedVersion` / `agentBinarySkew`） |
| `agent` sidecar | App **只 spawn `grok`**；若 `~/.grok/bin/agent` 版本与 grok 不一致 → Doctor warn + Settings「将 agent 对齐到 grok」（`cli_repair_agent_sidecar`） |

Spawn（CLI **1.0** / 兼容 0.2.112+）示例：

```text
grok --no-auto-update --permission-mode <mode> agent [--model <id>] [--reasoning-effort <e>] [--always-approve] … stdio
```

`--permission-mode` 为 **top-level**；`--always-approve` 为 **agent** option。

**Shared 模式**（默认）：使用 `~/.grok` 作为 `GROK_HOME`，与终端 Grok Build 同一会话/配置树；App **不**改写用户 `~/.grok/config.toml`；Host 策略 + spawn flags（含 `--permission-mode` / YOLO 时的 `--always-approve`）。

**Independent 模式**：写入 `~/.grok-app/agent-home/config.toml` 与 `agent-home/.claude/settings.json`，agent 进程侧真正按策略执行；与 CLI `~/.grok` 隔离。

中途改权限：同步配置 + soft-respawn（含 YOLO 降级）。**回合进行中**不会立刻杀进程（CLI 仍带 spawn 时的 `--always-approve`）；Host 记下待 respawn，本轮结束后或下次 connect 时再重生。Host 在收到 `session/request_permission` 时仍按 live policy 自动放行/拒绝。

Host 收到权限请求时，`accept_edits` 仅自动批准已识别的本地编辑工具，且请求中须有明确的项目内文件路径。标题文字、缺失路径和名称相似的外部工具不适用这条规则。用户已授权的会话范围和 `always_approve` 仍按各自策略处理。

**会话内允许（permission bar）**：按钮始终展示。write / image 的 CLI 档是 `allow-always`（不是反序的 `always-allow`）；空列表时 Host 按工具族回退。若列表里**没有** session 档，wire 用已发布的 `allow-once`（Host 仍缓存 scope）。发送列表里没有的 id 会被 CLI 当成 `unknown permission option` 并取消回合。策略为 `allow_for_session` 或 `auto` 时，点「会话内允许」会缓存 `tool:*`（同工具其它命令不再弹）；`ask` 仍按单条 scope。Shell 的 Execute 标题里的 Windows `\` 路径**不是** outside-project 判定（#1241）。

注意：读工具与部分只读 shell 在 agent 内建白名单下仍可能不弹窗（Grok Build 设计）。

**下载默认放行（Host）**：`curl -o/-O`、`wget`、`aria2c` 等把资源写到**项目目录内**的 shell，Host 在非 `dont_ask`/`deny` 策略下自动批准，避免生图后 `curl` 落盘卡在权限弹窗直至 600s 超时。项目外路径仍须审批（仅 `always_approve` 例外）。

## 偏好记忆范围

`composerPrefsScope` = `global` | `project` | `session`。

覆盖 model / effort / mode / permission。切换 chip → `composer_prefs_set` / `session_set_policy` / `session_set_model`。

## 服务商

自定义提供商 = 渠道路由。Composer **模型菜单**会聚合：

1. **官方**分组：catalog 模型（`availableModels`）
2. **每个已配置提供商**一组：列出该提供商 catalog 中的全部请求模型（`models[]`，每项含 **展示名称** + model id），**不**在菜单里拉远程 `/v1/models`

选择一条模型只写入这条对话（`composer_prefs_set` 的 `provider_id` / `modelId`）。不调用 `providers_activate`，也不改全局 `[models].default`。Settings → **Use** 才是全局路由，会回收所有 warm agent。

芯片文案：官方用 catalog label；自定义路由用 **当前选中模型的展示名称**（`models[].name`，空则回退 model id）。

Settings 提供商表单：去掉「设为默认」；支持添加多个模型（手动输入 id + 展示名称，或从「拉取模型」列表点选）。
