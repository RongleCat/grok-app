# Settings IA（设置页信息架构）

Agent / 贡献者维护设置 UI 时**必读**。目标：层次清晰、可搜可跳、加设置不腐烂。

## 架构

| 层 | 位置 | 职责 |
|----|------|------|
| Registry | `src/lib/settingsCatalog.ts` | 一级导航、页内 tab、可搜条目、hash 解析 |
| Shell | `src/components/SettingsPage.tsx` | 左栏 + 搜索命中列表 + 分 section 内容 |
| 路由 | `App.tsx` hash | `#/settings/{section}[/{tab}]` |

## 一级导航（10 项，禁止双登记）

个人：`general` · `appearance` · `account` · `archived` · `pet`（展示名「宠物」）  
系统：`extensions` · `runtime` · `remote_im`（展示名「远程控制」）· `shortcuts` · `about`

**不要**再往 `SETTINGS_NAV` 塞重复 `runtime`。

## 页内 Tab

| Section | Tabs |
|---------|------|
| general | `composer` · `permissions` · `agent`（含 experimental memory、memory browser、**memory embedding 0.2.117**） · `app` |
| appearance | `theme`（主题：浅深色 / 皮肤 / 背景 / 文字色与阴影）· `interface`（界面：聊天展示，含默认浏览器 / 打开链接前确认） |
| account | `official` · `providers` · `extras`（「拓展」：官方工具注入开关） |
| extensions | `plugins`（含 Discover **+** 本地路径安装 `settings-anchor-ext-plugins-install`）· `mcp` · `skills`（含 **探测 Claude/Cursor 技能** 开关，`#/settings/extensions/skills` → `settings-anchor-ext-skills-discover`）· `rules`（Cursor 式规则编辑，写 CLI 真实文件）· `commands`（斜杠命令 markdown）· `agents` · `hooks`（**无** `market` / `apps`；`#/settings/extensions/market` → `plugins` 可安装目录锚点） |
| runtime | `cli` · `connection` · `ssh` · `network` · `pool` · `tools` · `privacy` |
| remote_im（远程控制） | `im`（IM 通信）· `mirror`（手机镜像） |
| pet | `look`（外观设置：顶栏开关+尺寸，左侧预览，右侧形体/表情/颜色/眼睛）· `bubbles`（气泡设置：提示框、进度条、自动关闭、形状/背景） |
| 其余 | 无 tab（单页） |

默认 tab 见 `SETTINGS_NAV[].defaultTab`。

## 深链

```
#/settings/general                  → general/composer
#/settings/extensions/mcp           → 扩展 · MCP
#/settings/runtime/ssh              → CLI · SSH
#/settings/runtime/tools            → CLI · 诊断
#/settings/runtime/tools?pr=42      → 诊断 · PR hub（可选高亮 PR #42；ship 成功「在 PR 中心打开」）
#/settings/runtime/privacy          → CLI · 隐私中心
#/settings/account/providers        → 自定义提供商
#/settings/account/extras           → 拓展（官方工具注入 / 扩展 MCP）
#/settings/remote_im                → 远程控制 · IM 通信
#/settings/remote_im/mirror         → 远程控制 · 手机镜像
#/settings/appearance               → appearance/theme
#/settings/appearance/interface     → 外观 · 界面（聊天展示）
#/settings/pet                      → pet/look
#/settings/pet/look                 → 宠物 · 外观设置
#/settings/pet/bubbles              → 宠物 · 气泡设置
```

- 仅 section 的旧链**永远有效**（落到 default tab）。
- 未知 tab → default tab，不白屏。
- 构建：`buildSettingsHash`；解析：`parseSettingsHash`。

## 搜索与跳转

搜索框可用上下键选择、回车跳转、Esc 清空，输入法组合期间保留输入。常规页只保留一个权限选择器，原 CLI 权限锚点继续可用。可用模型和无头任务的后台等待默认折叠，搜索会展开对应项。CLI 更新的通道、指定版本和强制安装沿用原搜索项。

常规 → 对话偏好 → 可用模型沿用 `settings-anchor-availableModels`。搜索「隐藏模型」即可展开，列表较长时还可按名称或 ID 查找。每个开关控制聊天菜单中一个 Grok Build 模型的显示，至少保留一个，支持全部恢复。正在使用的模型在切换前仍可见。偏好按账号保存在本机，优先用用户 ID，缺失时用邮箱，存储键使用散列值。无法确认账号时只展示目录。此设置不改动 CLI、模型目录、计费方式、自定义提供商或已有会话的选择。

常规 → Agent 中的配置文件和 Agents JSON 编辑器分别折叠。摘要仅显示文件名、子代理数量或编辑状态。搜索 `--agent-profile` 或 `--agents` 会展开对应编辑器，搜索高亮消失后仍可继续编辑。键盘聚焦标题后按回车或空格切换。路径编辑在失焦时提交，JSON 须点击「应用」并通过校验，折叠时保留草稿。

子代理、实验记忆、自动唤醒、两遍压缩和代码索引各自在常规 → Agent 保留一个入口。代码索引面板对自定义过滤条件保持只读。高级配置编辑器沿用 `settings-anchor-configTomlEdit`，保留脱敏预览和工作流跳转，仅提交用户改动的权限、YOLO、LSP 工具和远程获取选项。共享模式下高级配置只读。

工作流保留在运行时 → 诊断的 `settings-anchor-workflows`。共享模式显示 Grok Build 的配置来源，独立模式可更改开关。两种模式都可发现、检查和运行工作流。搜索旧字段名（如 `workflows_enabled`、`auto_wake`、`two_pass_compaction_enabled`）会直接跳到对应设置。

Grok Build 2.x 或未知版本默认创建 [JavaScript 工作流](https://docs.grok.com/build/features/workflows)。只扫描受信任项目和当前生效的 `GROK_HOME`。工作区是仓库子目录时，仓库根目录也要在信任范围内。项目优先，同目录优先显示同名的 `.js`。旧版 0.x 和 1.x 保留 Rhai 的创建和运行方式。

「检查文件头」只读模块声明。它不加载脚本、不启动模型，也不保证脚本可以运行。点击「放入会话」只填写 `/workflow <name>`，已有草稿时可复制命令。用户发送后，任务和审批归当前会话。旧版运行记录仅列出从设置页启动的任务。

Grok Build 2.0.31 会忽略符号链接形式的工作流目录。独立模式和自定义渠道会在每个进程的私有目录里准备用户工作流副本。发送单行工作流命令前，应用会从独立配置目录重新读取对应文件。项目工作流仍由 CLI 从受信任的仓库读取。默认工作区没有自动获得项目执行权限。

JS 工作流的进度来自当前会话的 `workflow_updated` 事件。后台任务按运行编号显示最新状态，保留最多 64 条记录，优先保留进行中的任务。结束记录在内存中保留两小时，重启后清除。旧版的 `state.json` 仍可读取。

1. 用户输入 → `searchSettingsEntries` 同时匹配当前语言和英文。完整名称或 ID、完整别名、名称片段、关键字或 ID 片段、说明文字依次排序，同一档保留登记顺序。比如输入“子代理”回车跳到开关，输入“子代理定义”回车打开 JSON 编辑器。
2. 左栏筛 section + 展示命中列表（路径：`扩展 · MCP`）。
3. 点击命中 → `section + tab` + `scrollIntoView(anchorId)` + 短暂 `is-search-hit`。

## 管理面 vs 诊断面

| 面 | 放哪 | 说明 |
|----|------|------|
| 管理 Skills/MCP/Plugins/Hooks/Agents + 插件页内目录 | **扩展** | 可写开关、安装、移除；无独立市场 Tab |
| 只读 project inspect 摘要 | **运行时 · 诊断** | 保留；文案链到扩展 |
| CLI 路径 / ACP / 进程池 / Doctor / Managed setup / Privacy center | **运行时** | 不进扩展 |
| 本机会话列表 + 按 id 续跑（#626 第一刀） | **运行时 · 连接** | `runtime.sessionApi`；见 [session-api.md](./session-api.md) |

## 新增设置 — 强制清单

每次加用户可见设置项：

1. **UI** 落在正确 section/tab，控件带稳定 `id={anchorId}`。  
2. **`SETTINGS_ENTRIES` 登记**：`id` · `section` · `tab?` · `anchorId` · `labelKey` · `descKeys?` · `keywords?`。  
3. **i18n**：`messages.ts` en + zh，以及 `zh-tw.ts` 同步。  
4. **禁止**只改 UI 不登记（搜索会漏）。  
5. **慎加一级菜单**：跨产品域才加；否则优先页内 tab。  
6. **不改坏读写**：只动展示/导航时勿改 `settings_get/set` 字段语义与扩展 API 行为。  
7. 跑 `settingsCatalog.test.ts`（invariants + 搜索样例）。

## 相关

- 计划：`docs/plans/2026-07-26-settings-ia-reorg.md`
- i18n：`docs/llm-wiki/i18n.md`
- 账户分栏：`docs/llm-wiki/account.md`
- 插件市场：`docs/llm-wiki/plugins-marketplace.md`
