# PVF 自动化：CLI、JSONL 和 MCP

以下示例假设 `arad-forge` 已在 `PATH` 中；若在程序所在目录使用 PowerShell，请将命令开头的 `arad-forge` 换成 `.\arad-forge.exe`。也可在程序名后加 `cli`。GUI 和无头构建都提供这些入口。只改 PVF 不需要贴图库。以下路径是示例。用有权访问的封包检查当前路径、编码和原始值。请求参数、导出计划和会话记录可能含源码正文或本机路径，按本地资料保管。

## 启动后在等什么？

只查一次封包，用 `status Script.pvf`，完成后会回到命令行。`mcp` 和 `run --jsonl` 则会保持会话，等标准输入。两者接收的 JSON 不同。下面三条可在程序目录的 PowerShell 里分别测试，管道写完后会自动关闭输入：

```powershell
$exe = '.\arad-forge.exe'  # 改为实际文件名，保留引号
& $exe status Script.pvf
'{"jsonrpc":"2.0","id":1,"method":"ping"}' | & $exe mcp
'{"op":"status"}' | & $exe run Script.pvf --jsonl
```

- `mcp` 的 `ping` 不需要封包。收到 `{"jsonrpc":"2.0","id":1,"result":{}}` 只说明通信正常。要让客户端操作当前桌面工作区，请先打开封包；不启动桌面端则用 `mcp --pvf Script.pvf`。客户端配置中，程序路径填在 `command`，参数分开填在 `args`，例如 `["mcp","--pvf","Script.pvf"]`。相对路径按客户端启动进程时的工作目录解析。
- 手动运行 `& $exe mcp` 后，在会话里逐行输入 `help` 看示例、`ping` 测通信、`status` 看当前封包与保存方式、`exit` 退出。要看完整响应，直接粘贴 `help` 给出的整行 JSON，不加外层单引号或管道。要用 `ls`、`search` 等普通命令，先退出会话，回到 PowerShell。
- 手动运行 `& $exe run Script.pvf --jsonl` 后，输入 `help` 看示例，或输入 `{"op":"status"}` 开始。**`exit` 会取消会话，不另存**。要提交这一批，请在 Windows 的新行按 `Ctrl+Z` 再回车结束输入（EOF）；其他平台通常在新行按 `Ctrl+D`。仅启动时指定 `-o`、所有行成功且有生效的完整修改才会校验另存。`Ctrl+C` 是中断，不是提交。
- 快捷词仅在输入、输出和标准错误都连接终端且未指定 `--quiet` 时可用。管道里即使加了 `--progress`，也不能把 `help` 或 `exit` 当成协议请求。`edit --plan -` 和 `edit --from-file -` 则一直读到 EOF，分别接收一份完整计划或完整正文，**不要在正文末尾输入 `exit`**。
- 普通命令会根据结果提示下一步。例如 `ls` / `search` 命中后可复制第一条路径的读取命令；搜索还有下一页时按提示设置 `--offset`，正文未显示完时用 `--start-line` 续读。`edit` 预检后会提示如何另存，另存后给出针对新文件的 `verify` 命令。
- 进度只写标准错误。普通文本命令在终端显示当前阶段和总耗时，长阶段每 10 秒报告一次已用时间；等待输入时不重复刷屏。`--json` 查询、重定向结果的普通命令和通过管道输入的会话默认不显示进度。不要用 `2>&1` 把提示和协议响应合并。

### 脚本和 AI 客户端

- 直接用标准输入输出管道调用 `mcp` 或 `run --jsonl`，无需额外参数。手动提示不会加入协议响应。使用模拟终端（PTY）的工具可能被识别为人工终端，可加 `--quiet` 关闭引导；仍会保留实际结果和错误。
- `--help` 在终端展示完整操作示例，输出被捕获时默认精简。要在管道中查看完整示例，用 `mcp --help --progress` 等。普通命令加 `--progress` 会强制输出进度和提示，批处理一般不需要。
- `--quiet` 不裁剪业务结果。想减少返回的正文和搜索结果，用 `search --limit`、`read --max-lines` 或 `read --section`，按需续读；不需要完整诊断时省略 `--detail`。

## 先判断能改什么

```powershell
arad-forge status Script.pvf --json
arad-forge search Script.pvf path hardattack.skl --prefix skill/ --json
arad-forge read Script.pvf skill/swordman/hardattack.skl --section "[consume MP]" --json
```

`can_edit` 是封包级能力。`capabilities` 另列会话类型、增删、编号查询、另存、导出计划等能力。再看 `read` 的 `is_script_editable` / `is_text_editable`；不能仅根据扩展名判断可写性。`read` 和 MCP 可能分页或截断，**不要把预览片段当全文写回**。全文可用 `cat --raw-links`，NKPI 脚本用 `cat --tokens`。CLI 文件输入按 UTF-8 读取，输出按条目原编码回编。

| 格式 | 可以写回 | 不应这样做 |
| --- | --- | --- |
| 经典 PVF | 可回编脚本、无损文本、创建、克隆、删除 | 不手写 `stringtable.bin`；跨文件克隆与 `.lst` 登记放在同一个 `batch` |
| 早期文本包、固定目录包、频道配置 | 无损文本。`DNF_SCRIPT_PACK` 和固定目录包支持增删、克隆 | 频道须按顺序保留 `[dungeon]`、`[server]`、`[/server]`，无 NUL 字节且正文小于 1 MiB |
| 可编辑布局的 NKPI 与分段保护 PVF | Token 脚本、可无损编码文本（含 UTF-16LE）。增删、克隆能力见 `capabilities` | 用 `cat --tokens` 取得可回编原稿。打开分段保护包需要匹配的客户端程序和 `sk.dat` 位于同目录 |
| NPK、不可写布局 | 仅分析 | 通过 `can_edit` 确认可写性 |

需要对照目录恢复的经典包会显示 `uses_reference=true`。保留输入旁的 `.reference`，输出为独立单层经典包。MCP 支持在各类 PVF 中按目标路径查编号。对非经典 PVF，按编号反查必须指定 `category`，如 `monster` 或 `list/monster.lst`。分类名称覆盖对应的标准注册表路径，显式 `.lst` 路径只查询该文件。空闲编号建议采用相同范围。

## CLI：先预检，再明确另存

```powershell
arad-forge edit Script.pvf --plan edits.json --dry-run --json
arad-forge edit Script.pvf --plan edits.json -o edited.pvf --json
arad-forge verify edited.pvf --json
```

普通 `edits.json` 例子（按实际原文替换锚点，默认必须唯一）：

```json
{"reason":"修订说明","batch":[{"path":"etc/note.txt","old_text":"before","new_text":"after"}]}
```

同一批的路径不能重复；同一文件多次替换写在 `edits` 数组。补丁按顺序应用；当归一化换行后的预计增量超过 16 MiB 时会拒绝替换，请缩小范围。`--plan -` 从 stdin 读计划。省略 `-o` 只做预检。要求退出码为零，并检查 `passed` 或 `persistence=verified`。失败时 `--json` 仍返回机器可读信息，如 `error_code=open_failed/invalid_plan/preflight_failed/output_exists/source_mismatch`。`verify` 返回 `supported`、`ok_count`、`bad_count` 等，NKPI 计数按分组。校验不能代替客户端运行测试。

NKPI 例子：

```powershell
arad-forge read Script.pvf skill/swordman/hardattack.skl --tokens --json
arad-forge cat Script.pvf skill/swordman/hardattack.skl --tokens
arad-forge edit Script.pvf skill/swordman/hardattack.skl --from-file tokens.txt -o edited.pvf --json
```

`tokens.txt` 须是完整的 `#NKPI_Tokens` 原稿，保留头部和制表符。`--tokens` 不和 `--compat`、`--section` 混用。MCP / JSONL 对应 `decompile_mode: "nkpi_tokens"`；写入时会自动按可逆表示处理。

## JSONL：一份封包只打开一次

向 `arad-forge run Script.pvf --jsonl -o edited.pvf` 的标准输入逐行写 UTF-8 JSON，例如：

```jsonl
{"op":"status"}
{"op":"search","kind":"path","keyword":"note.txt","limit":5}
{"op":"read","path":"etc/note.txt"}
{"op":"edit","id":"change-1","batch":[{"path":"etc/note.txt","old_text":"before","new_text":"after"}]}
{"op":"read","path":"etc/note.txt"}
```

输入每行最多 16 MiB，一行一个响应，含 `line`、可选的 `id`、`ok`、`result` 或 `error`。还可用 `resolve`、`bookmarks`、`rollback`。`search` 必须有非空 `keyword`，`limit` 为 1～200 的整数。`read` 的 `path` 和 `paths` 只能选一个。`edit` 正常请求修改本会话，`dry_run:true` 只预检。后续请求能看到前面成功的修改。**任一行失败，整次不发布**，但仍会处理后续行以返回诊断。只有输入结束、所有请求成功、有生效的文件修改记录、批次完整且指定 `-o` 时才校验另存。检查进程退出码与 stderr 的最终结果，不能把前面某行的成功当作已经落盘。省略 `-o` 即纯内存会话。

### 分段读取与续读

- **按节读**：CLI `read --section` 会合并重叠区间。JSONL `read` 与 MCP `pvf_read_file` 的 `sections` 可能重复返回嵌套内容；截断时 `end_line` 可能是整个匹配区间的末行。正文超过 20,000 行时不建立节索引，CLI 会给出 `section_hint`，JSONL 和 MCP 则可能按普通行范围返回。先检查 `matched_sections`，不要仅凭有正文就认定命中了目标节。
- **按行续读**：去掉 `sections`，按 `start_line`（从 1 开始）和 `max_lines` 分页，并检查 `truncated`。不要从按节读取的 `end_line` 推算下一页。
- **区分磁盘和会话**：`cat --raw-links`（NKPI 脚本用 `cat --tokens`）读取磁盘封包，不包含 JSONL 或 MCP 会话中尚未另存的修改。要继续编辑，请在原会话中复读目标并做局部替换，避免用旧正文整篇覆盖。

## MCP：区分修改、导出和已保存

```powershell
# 代理当前 GUI，由用户审核保存
arad-forge mcp
# 独立会话，可编辑和导出计划，默认不写 PVF
arad-forge mcp --pvf Script.pvf
# 输出目录须事先存在；不授权任意文件路径
arad-forge mcp --pvf Script.pvf --output-dir ./out --image-packs ./ImagePacks2
```

`--port` 代理和 `--pvf` 独立模式互斥。MCP 的标准输入与 `run --jsonl` 共用 16 MiB 单行上限（不计 LF / CRLF）；超限记录整行丢弃并返回错误，下一行仍可继续处理。

普通工具的 `content[].text` 超过 2,000 行或 50 KiB 时可能被截断，并附上临时文件位置或缩小查询范围的提示。外层响应成功并不保证其中的文本仍是完整 JSON。解析失败时请缩小查询，不要直接回写片段。

1. 用 `pvf_workspace_status` 和 `pvf_read_file` 确认能力，`pvf_reference(query="formats")` 可随时查规则。`pvf_edit_file` 先以 `dry_run:true` 预检，看 `passed` 和逐条诊断。正式提交须有 `reason`。返回 `transaction_id`、`history_before/after` 及 `persistence=in_memory`。
   - 写入参数严格区分省略、类型错误和重复键。`dry_run` 必须传布尔值，不是字符串。不要在 `batch` 外再传单文件操作，删除只传 `path` 和 `op:"delete"`。
2. `pvf_rollback_history` 的 `mode="last_transaction"` 只撤最近一次提交（可含多个文件）。为保持兼容，默认 `last_ai_batch` 会退回末尾连续的 AI 修改；`last_step` 只退一步，可能拆开批次。`to_step` 需传 `target_step`。
   - 如果 `history.transactions_complete=false`，当前历史包含半个批次，无法导出计划、通过 MCP 另存或在 JSONL 结束时发布。可退回该批次之前，或在未产生新分支时重做到该批次末尾。部分撤回后另起分支，不能补齐原批次。
   - 在独立 MCP 和 JSONL 中，撤回经典脚本也会撤回该步追加的字符串编号；已另存的副本保持不变。
3. 独立会话调用 `pvf_export_plan`，参数 `{}`，把返回对象中的 **`plan` 字段**保存为 UTF-8 JSON，或直接交给 `edit --plan -`。`persistence=exported` 不是已写出 PVF。导出仅覆盖当前生效的完整文件事务，不包括书签；无改动、停在半个批次或工具结果的紧凑 JSON 超过 16 MiB 会报错。这里计算的是结果对象，不包括外层 JSON-RPC 封装和字符串转义。计划可能含完整脚本，请妥善保管。
4. 回放使用与导出时相同的输入和 `--enc` 设置。保留导出的 `raw_links` 布尔值及 `checks`。计划按原事务顺序重新编译，允许跨事务多次修改同一路径。先对照源包、编码和必要的恢复目录，再检查各步修改前后的条目摘要。经典脚本如果追加了字符串，还会核对起始编号、各条长度和编码后的原始字节。任一步不符均拒绝发布。长度和 CRC32 用于发现意外变更，**不是签名**，不要执行来源不明的计划。
5. 只有显式授权输出目录的独立可写会话才提供 `pvf_save_as`。参数形如 `{"filename":"edited.pvf"}`，只接受新的 `.pvf` 文件名，不接受目录、设备名或现有文件。`persistence=verified` 才表示已校验另存。会话仍绑定原包，历史和已生成的副本彼此独立。

## 贴图与动画

```powershell
arad-forge media Script.pvf --image-packs ./ImagePacks2 --search skillicon.img --json
arad-forge media Script.pvf --img Character/Swordman/Effect/SkillIcon.img --frame 10 --strict-frame -o icon.png --json
arad-forge media Script.pvf --ani character/swordman/animation/stay.ani --frame 0 --strict-frame -o stay.png --json
```

可显式指定贴图库，也可自动查找相邻目录；直接打开 NPK 时，当前包的同名 IMG 优先于自动发现的贴图库；显式配置的贴图库优先。MCP 可同时查询 IMG 和 ANI 元数据，但 `render_png=true` 每次只能选一个目标。帧从 0 开始。默认兼容越界请求并报告 `requested_frame_index`、`actual_frame_index`、`fallback`；做核验时用 `--strict-frame`，MCP 对应 `pvf_inspect_media(strict_frame=true, render_png=true, ...)`。未挂载不等于检索零命中。PNG 只写新文件，CLI JSON 不嵌入图像字节。
