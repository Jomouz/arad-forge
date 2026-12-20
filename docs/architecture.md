# AradForge 架构与关键路径

排查“改了却没生效”，先区分三个状态：**编辑器或表单里的草稿 → 当前会话已应用的条目 → 磁盘上的副本**。分别查草稿基线、`WorkspaceSession` 的历史、另存结果。下文描述现有实现；末节是扩展建议，不是已实现的保证。

## 入口与依赖

[main.rs](../src/main.rs) 在启用 `gui` 且无参数时进入 `desktop::run`；`mcp` 和 `cli mcp` 进入 stdio，普通命令走 `cli::run`。[lib.rs](../src/lib.rs) 始终导出 `core`、`service`，仅在 `gui` 下导出 `ui`。以下按 Rust 模块和符号定位，子模块拆分后也可从父模块查找。

| 入口 | 主要职责与依赖 |
| --- | --- |
| [core](../src/core.rs) | `archive::Source` 分派格式、读写和校验；`text` 处理编码，`script` 处理缓冲区、语法与编辑，`catalog` 处理标签与注释，`game_data`、`media` 解析业务数据和资源。无需 CPUI。 |
| [service](../src/service.rs) | 依赖 `core`。`session` 持有工作区，`history` 记录变更，`jobs` 交付后台结果；另有媒体预览、偏好、诊断与 MCP。 |
| [ui](../src/ui.rs) | `shell::AradForgeApp` 持有会话、任务和草稿；`views`、`widgets` 处理展示和输入。UI 也直接使用核心类型，部分视图有专用后台任务。 |
| [cli](../src/cli.rs) | 简单查包命令可直接用 `Source`；`cli::workspace` 复用会话和 `service::mcp::tools` 的结构化处理，不必启动 MCP 服务。 |

### 按症状找代码

| 问题 | 先看入口 | 再看状态或处理逻辑 |
| --- | --- | --- |
| 切包确认、另存后仍提示有修改 | [封包切换](../src/ui/shell/archives.rs) | [保存点与草稿保护](../src/ui/shell/session_guard.rs) |
| 标签页关闭、跳转或快捷键行为不对 | [桌面命令](../src/ui/shell/commands.rs) | [文档生命周期](../src/ui/shell/documents.rs) |
| 桌面与独立 MCP 表现不同 | [桌面桥接](../src/ui/shell/mcp_bridge.rs)、[独立 stdio](../src/service/mcp/stdio.rs) | [JSON-RPC 分发与宿主上下文](../src/service/mcp/tools.rs) |
| 文件结果不完整、搜索或翻页不符 | [工作区状态](../src/service/mcp/tools/status.rs)、[搜索](../src/service/mcp/tools/search.rs) | [正文范围与预览](../src/service/mcp/tools/read.rs)、[响应截断](../src/service/mcp/tools/output.rs) |
| 预检、回放或撤回结果不符 | [编辑入口](../src/service/mcp/tools/edit.rs)、[历史入口](../src/service/mcp/tools/history.rs) | [会话事务](../src/service/session/ai.rs)、[历史存储](../src/service/history.rs) |

## 打开与选择

1. 桌面从 `JobRunner::spawn_open` 进入 `Source::open_diagnosed`。[OpenedArchive::index](../src/service/jobs.rs) 构建 `TreeIndex` 与 `ArchiveTagIndex`，大包可并行构建。`approve_open` 复核换包确认后，`WorkspaceSession::install_opened` 安装新源和索引，清掉旧选择、历史与搜索结果。`for_cli` 不构建桌面树行，也不自动挂载媒体，按需建标签索引。
2. [navigation](../src/service/session/navigation.rs) 的 `refresh_selected_file` 读条目、保留 `selected_raw`，通过 `Source::render_bytes` 等路径生成 `Rendered`；`install_document` 决定编辑器是否只读。桌面正文须满足 `MAX_EDITOR_BYTES`，普通文本还须 `lossless`。能预览不等于能写回。
3. [Source::can_edit](../src/core/archive/source.rs) 判断封包能否保存编辑，`Source::can_edit_tree` 判断目录能否新增、克隆和删除。CLI、MCP 和桌面文件树共用这两个判断。NKPI 和分段保护类型 1 脚本可用 `NkpiTokens` 模式取得可逆输入。

## 编辑、历史与校验另存

**应用到内存。** `CodeEditor` 的 `UndoStack` 只管草稿。桌面 `Ctrl+S` 走 `apply_script_edit` → [WorkspaceSession::apply_edit](../src/service/session/editing.rs)，先检查草稿基线，再在源锁内比较当前字节与 `selected_raw`。表单的 `apply_visual_document` 则比对 `Document::original`。基线过期就拒绝。

正文按类型走 `encode_editor_text`（文本）、`compile_edit`（Classic 脚本）或 `compile_tokens`（NKPI 脚本）。`syntax_check` 只试编码或试编译；应用写入变更后才记历史、清理相关名称缓存并刷新当前文档。

**批量编辑。** [session::ai](../src/service/session/ai.rs) 的 `prepare_ai_batch_edits` 规范化路径、排除重复、准备字节和诊断；Classic 试编译用 `without_changes` 取出字符串增量，不留下预检修改。`commit_ai_batch_edits` 写入前在同一把锁内复核源身份、历史修订号、编码、原条目和 Classic 字符串表检查点。通过后逐文件记步，`mark_transaction` 把这些步骤标为同一批；JSON-RPC 请求数组只是逐条分派，不提供跨请求回滚。

**会话历史。** [EditHistory](../src/service/history.rs) 的 `steps[..cursor]` 是生效前缀。文件步骤保存前后字节，用 `None` 表示创建前或删除后条目不存在；另有 Classic 载荷、删除记录及注释快照。异常退出恢复由桌面壳层保存源包指纹、有效编辑和草稿，重开原包时再匹配。`checkout_history` 恢复数据、处理已删除的标签页并刷新当前文档，最后移动游标。回退后再编辑会截断重做分支，所以判断是否过期不能只比较游标。注释可进入历史，但不写入 PVF。

**发布副本。** [write_verified_archive_copy](../src/core/archive.rs) 在目标目录写临时文件、同步、执行格式校验回调，再发布。另存不把当前会话切换到输出包。入口对应的发布方式可以从下表定位。

| 入口 | 检查与发布语义 |
| --- | --- |
| GUI：`start_save_copy` → `JobRunner::spawn_save_copy` | 路径确认后重新检查来源、变更和事务完整性。经确认保存草稿时，先将草稿应用到会话。`Publish::New` 发布到新路径。确认替换已有副本时使用 `Publish::BackUp`，先核对旧目标再存备份。当前源包始终受到保护。成功后按文件历史步骤 ID 记保存点，不清空历史。 |
| CLI／获授权的独立 MCP：`save_verified_copy` → `Source::save_verified_new` | 检查生效历史中无残缺事务，汇总仍生效的删除；校验临时包后以 `Publish::New` 发布，目标已存在则失败。 |

Classic 复开核对目录、CRC、查找索引和条目内容；Legacy、NKPI 按各自结构和改动条目校验，`Replace` 且无编辑时可直接复制而不复开。`Source::verify` 是独立的完整性检查，先看 `supported`；通过不代表客户端能加载或业务规则正确。

## 编码、路径与索引约束

- **文本与坐标**：[text::mixed](../src/core/text/mixed.rs) 区分正文与注释编码。回写用 `encode_editor_text`，保留原字节作为依据，不能从显示文本统一转 UTF-8；注意 BOM、换行、不可解码字节占位符及同文异码。NKPI 类型 3 单独保留 UTF-16LE 的 BOM 和末尾空字符。`TextBuffer` 的 `Pos.col` 是行内 UTF-8 字节偏移，必须落在字符边界；`line0` 与对外的一基行号在边界转换。
- **脚本字符串**：[classic::compiler::compile_edit](../src/core/archive/classic/compiler.rs) 用原字节和原显示文本匹配 token，保留同文不同 ID，无法消歧时拒绝。`stringtable.bin` 由编译器维护，待写增量参与另存。GUI 允许交错手工编辑，字符串 ID 保持追加；非 GUI 批次另记字符串增量供回退、重做。不要把撤回文件等同于整包逐字节还原。
- **目录与查找**：外部输入用 `normalize_rel_path`；Classic 已有目录行的 `archive_lookup_key` 只统一斜杠和 ASCII 大小写，不能再裁剪或重编码原名。新名须经 `encode_filename_lossless` 做 CP949 往返。重名键可能遮蔽其他行；`entry_size` 的 `None` 和 `Some(0)` 含义不同，不能用 `read_file` 返回空判断不存在。
- **派生索引**：Classic 批量提交和历史回放在增删时更新目录树，涉及 `.lst` 时重载 `ListFileTable`。字符串链接变化可能影响多份脚本名，见 `affects_script_names` 与 `invalidate_file_names`。开包时的 `ArchiveTagIndex` 不是每次编辑后全量重建；游戏数据视图另按历史变化尝试 `GameIndex::refresh_entry`，不适用时重新建索引。

## 并发与会话归属

- **桌面**：[WorkspaceSession](../src/service/session.rs) 通过 `Arc<Mutex<Source>>` 共享源包，并不共享整份 UI 状态。`JobRunner::poll` 返回 `AppEvent`，由壳层和会话处理。不同任务可能争用源锁。搜索结果带弱引用，`apply_event` 按源身份拒收旧包结果；这不检测同包内的每次编辑。媒体布局还要匹配挂载和 `media_revision`。
- **桥接 MCP**：stdio 代理把请求转给桌面本地桥，`process_mcp_requests` 借用当前会话，传入活动和后台标签的正文草稿路径，处理 `McpUiEffect`。MCP 文件编辑会避开这些路径，但可视化表单草稿不在其中；表单应用时另查原始字节，拒绝过期修改。副本由桌面用户保存，保存期间工具调用返回忙，不排队补写。
- **独立 MCP**：`mcp --pvf` 自建会话；仅启动时授予 `--output-dir` 且封包可编辑，才开放 `pvf_save_as`，只接受新的 `.pvf` 文件名。导出计划不是写包，CLI 回放会校对源指纹和各批次结果。
- **CLI**：普通 `edit` 不给输出时只预检；`run --jsonl` 在多行间复用会话，指定输出、全部请求成功且有生效的完整修改时才在 EOF 另存。详见 [自动化指南](automation.md)。

## 扩展建议

| 任务 | 从哪里改 | 最小回归 |
| --- | --- | --- |
| 新格式或编码 | 从 `Source` 的打开、渲染、能力判断到验证与保存逐项接入；尚不能可靠回写时保持只读 | 合成样本覆盖未改往返、修改重开、坏输入和失败不发布 |
| 新可视化字段 | `core::game_data` 解析并保留原字段位置，走 `session::editing` 应用，最后接 `ui::views::game_data` | 只改目标字段、拒绝旧表单、回退后刷新 |
| 新 CLI／MCP 操作 | 先在会话层实现；CLI 查 `args` 与 `workspace`，MCP 查 `build_tool_schemas`、`is_known_tool`、`workspace_tool_payload` 及宿主权限 | 桥接与独立模式、参数错误、草稿冲突、标准输出协议 |
| 新后台任务 | 明确谁持有数据、何时作废、在哪收结果；不要只凭同一路径或长度认领结果 | 切到同名条目、撤回后另开分支、任务失败后可重试 |

测试筛选、Windows 双配置检查和样本隔离见 [开发指南](../CONTRIBUTING.md)。
