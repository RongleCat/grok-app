# 官方工具注入（仅自定义主模型）

## 原则

| 主路由 | 行为 |
|--------|------|
| **官方 Grok 订阅**（`active_source == official`） | **严禁** 注入 MCP `official-aux`、Host 识图预跑、侧信道 session rules。使用 Grok Build **默认原生** vision / `x_*` / `web_search`，避免双轨污染。 |
| **自定义 / 第三方**（DeepSeek、中转等） | 开关开启且官方凭证可用时，注入 **可调用** MCP `official-aux`；附图且主模型纯文本时 Host 识图预跑。通道勾了 **这个模型能看图**（或名称/模型 id 像 Grok / GPT-4o / Claude / Gemini）则主模型按多模态发像素，不剥 `@path`、不拦 `read_file` 读图。 |

X / web **不做 Host 关键词预跑**；由 agent 通过 tools 调用 `official-aux__x_*` / `web_search`。

## 产品入口

**设置 → 账户 → 拓展**：

| 控件 | 行为 |
|------|------|
| **注入官方工具能力** | `AppSettings.official_aux_inject`（默认 **开**，仅在 **custom 主路由** 可勾选） |
| **同时加载扩展 MCP** | `official_aux_with_user_mcp`（默认 **关**）；关时 session 只注入 `official-aux` |
| 官方 Grok 订阅主路由 | 注入开关 **置灰、显示为关**；不注入（原生 Imagine / X / vision） |
| 无官方凭证 | **置灰**不可用 |

深链：`#/settings/account/extras` · anchor `settings-anchor-official-aux-inject`。

## 官方侧信道（custom only）

主会话与官方能力**进程 + GROK_HOME 隔离**：

| 路径 | `GROK_HOME` | 用途 |
|------|-------------|------|
| ACP `agent stdio` + custom main | `agent-home`（无 auth.json） | 写码 / 主 tool loop |
| **Official aux** MCP / ACP | **`agent-home-official`** | 主模型经 MCP 调 `x_*` / `web_search` / `vision_describe`；识图 Host 预跑走 ACP |

**Host 预跑（仅 custom + 纯文本主模型）：**

| 时机 | 行为 | UI |
|------|------|-----|
| 附图 `@/path` | 剥离像素 → 官方 ACP 识图 → 文字注入主 prompt | 一条 tool 轨「识别图片内容」 |
| X / web | **不** Host 预跑；agent 调 MCP tools | 原生 tool 轨 |

**MCP `official-aux` 工具：**

| 工具名 | 侧信道 |
|--------|--------|
| `web_search` | 官方隔离凭证 |
| `x_keyword_search` | 同上（X/推特/x上 **首选**） |
| `x_semantic_search` | 同上 |
| `x_user_search` | 同上 |
| `x_thread_fetch` | 同上 |
| `vision_describe` | 同上（Host 已注入描述时勿再调） |
| `image_gen` | Imagine 文生图（画图 / 出图） |
| `image_edit` | Imagine 改图 / 修图（需本地参考路径） |
| `image_to_video` | 单图 → 短视频（图生视频） |
| `reference_to_video` | 多图参考 + 文案 → 视频 |

脚本：`scripts/official-aux-mcp.mjs`（`include_str!` 写入 `agent-home-official/official-aux-mcp.mjs`，打包 App 不依赖仓库路径）。Host：`src-tauri/src/official_aux.rs`。

ACP 连接和热更新以**当前会话实际使用的路由**为准。`should_inject_mcp_for_route` 只在自定义路由、注入开启且凭证可用时生效。官方会话不会继承其他通道的补充提示词、工具禁用列表或媒体钩子。

**Solo inject 与 Claude MCP：**  
默认 `official_aux_with_user_mcp=false` 时，spawn 设置 `GROK_CLAUDE_MCPS_ENABLED=false` / `GROK_CURSOR_MCPS_ENABLED=false`，避免把 `~/.claude.json` 里的 Playwright 等并进会话、拖慢 30s 才结束 connecting（官方-aux 本身约 10ms 即可就绪）。

**Solo inject 与 GROK_HOME `config.toml` MCP：**  
ACP `mcpServers` 省略用户 MCP **不够**。Grok CLI 仍会从 agent `config.toml` 的 `[mcp_servers.*]` 自动拉起 ChatCut 等 HTTP 服务器（AuthRequired 也进 `search_tool`）。独立模式在启动时将该进程自己的配置副本里的这些 server 写成 `enabled = false`（`official-aux` 除外）。共享模式不改写 `~/.grok`。

**规则：** custom + inject 时 `--rules` 要求 **直接** `use_tool official-aux__x_keyword_search` / `official-aux__image_gen`，禁止先 `search_tool`（会命中 ChatCut）。预热进程也带同一套 `--rules`，避免 warm-reuse 丢掉指引。

**绝不**在 custom 主路由把官方 `auth.json` 写回主 `agent-home`。

**Imagine 凭证桥接（custom + inject）：**

1. **硬拦截原生 Imagine**（两道）：  
   - CLI `--disallowed-tools image_gen,image_edit,image_to_video,reference_to_video`（**仅 headless `grok -p` 生效**；ACP `agent stdio` 常忽略）。  
   - **PreToolUse hook** 只安装在本地自定义进程的 `agent-proc/<id>/hooks/` 中。Windows 由 CLI 以绝对路径调用应用本身，参数为 `--grok-app-native-media-hook`。该子进程在窗口和单实例检查前读取一条 JSON，随后退出。macOS 和 Linux 直接执行 Python 3 脚本。两种实现读取标准输入时都限制为 1 MiB 和 500 毫秒，收到完整事件即可处理。命中原生媒体调用时返回 `deny` 并指向 `official-aux__*`。仅纯文本主模型需要匹配文件读取。CLI 对钩子的超时上限为 2 秒，执行失败由 CLI 按无决策处理，原有工具权限仍有效。
2. 模型必须 `use_tool` → MCP `official-aux__image_*` / `image_to_video` / `reference_to_video`，侧信道 `GROK_HOME=agent-home-official`：  
   - 有 Settings 官方 API Key → 写入 `[model.grok-4.7] api_key`  
   - 仅 SuperGrok OIDC → 同步 `~/.grok/auth.json`，并 **去掉** 过期/错误 api_key，强制用订阅凭证  
3. **禁止** 在 API key 失败后改用 PIL/代码画图。  
4. **禁止** 对 `.png/.jpg/.webp…` 调用 `read_file` 做「验图」——纯文本主模型（DeepSeek 等）会因 tool result 里的 `image_url` 块 400 崩溃（`unknown variant image_url`）。Hook 同步拦截；成功后只回报绝对路径，UI 从路径挂附件。  
5. Host 从 MCP `rawOutput.output.OkayOutput` / markdown 反引号路径提取媒体路径 → `session://generated_image` / journal attachments。  
6. 官方订阅主路由：不 inject、不装 hook、不 disallowed 原生 Imagine（保持默认）。

## 开关与生效

- 改 `official_aux_inject` / `official_aux_with_user_mcp` → `settings_set` soft-respawn。  
- 改完后建议**重连会话**。  
- 切回官方订阅：自动不注入，无需手关（门闸看路由）。

升级后首次启动本地独立进程会清理旧版托管的 `.json` 和 `.sh`，保留其他钩子。若需排除应用钩子影响，在账户设置里关闭「注入官方工具能力」并重连。此操作不会关闭 Claude、Cursor 或项目自己的钩子。

运行 `python3 scripts/test-provider-acp.py` 可用临时项目验证 CLI 读写、用户拒绝和钩子超时。脚本只对接本机的模拟中转服务，不需要真实凭据。验证 Windows 路径时请传入 `--app <新构建的应用可执行文件>`，也可加 `--case pipe` 单独检查标准输入未关闭时的正常读取、媒体拒绝与超时退出。

## 相关

- 自定义提供商：`docs/llm-wiki/providers.md`  
- X 证据轨（产品）：`docs/features/x-search.md`  
