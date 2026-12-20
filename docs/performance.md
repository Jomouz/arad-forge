# PVF 首屏与 NPK 索引性能

## 如何复测

默认构建包含 GUI。`npk_bench` 使用实际工作台的后台打开流程和 1280 × 800 CPUI 离屏画布。参数中的方括号表示可选项，执行时省略括号。测试输入可选用自己有权使用的封包与贴图库。运行时可能写本地索引缓存。

```text
cargo run --locked --release --example npk_bench -- --startup <archive.pvf> [ImagePacks2]
cargo run --locked --release --example npk_bench -- <archive.pvf> [ImagePacks2]
cargo run --locked --release --example npk_bench -- --library <ImagePacks2>
```

| 模式 | 测量范围 |
| --- | --- |
| `--startup` | 排队打开封包到首帧安装工作区。会尝试自动挂载相邻贴图库，无图库实验应核对 `mounted=0`。 |
| 默认 | 在首屏之上测量寻找可用动画预览的时间、稳定后的正文和动画帧，再测独立索引查询与抽样解码。 |
| `--library` | 只测贴图库挂载、首次完整索引、后续搜索、首次解码与重复取帧。 |

先核对格式、条目数、挂载数和探针的校验摘要，再比较耗时。固定工具链、构建参数和输入，交替测试需要比较的版本，逐组记录中位数及波动。磁盘索引冷、热实验使用明确的缓存目录和独立进程。重启进程会清除程序内存缓存，操作系统的文件页缓存需要另记。

Windows 还可使用原生窗口探针。它需要交互式桌面，并在完成计时后退出。

```text
cargo run --locked --release --example native_startup -- <archive.pvf> [ImagePacks2]
```

## 如何读数

- 离屏 `ready` 结束于安装封包的帧返回，包含解析、目录和标签索引、后台交接及 UI 安装。原生窗口探针分别记录 `first_ui`、`installed_ui`、`paint`、`submit_upper`、`dwm_return`。这些节点衡量不同阶段，屏幕出光时间需要独立测量。
- `preview` 测量开始选择到首个有内容的动画视图。稳定帧用 `script`、`ani` 和 `redraw`，每项预热 6 帧、取 31 帧中位数。
- `open` 和 `first` 分别测贴图库挂载和首次完整索引查询。复用状态看 `hits`、`misses`、`writes` 和 `errors`。单独测出的索引时间和 PVF 首屏应分别报告。
- 探针时间以微秒输出，诊断日志的耗时以毫秒输出。Windows 的 `_ws` 和 `_private` 为采样时的工作集和私有提交，`_peak_ws` 和 `_peak_commit` 是进程峰值。各阶段的峰值可能在不同时间出现，分别报告。

## 磁盘索引缓存

- **PVF 游戏数据**在 Windows 默认写入 `%LOCALAPPDATA%\AradForge\pvf-index`。工作台的 **工具 → 索引缓存设置…** 可关闭、改目录或清理现有索引。定向复测可用 `ARAD_FORGE_PVF_CACHE_DISABLE=1` 或 `ARAD_FORGE_PVF_CACHE_DIR` 指定独立目录。
- **NPK 贴图库**默认使用 `%LOCALAPPDATA%\AradForge\npk-index`。可用 `ARAD_FORGE_NPK_CACHE_DISABLE=1` 关闭，或用 `ARAD_FORGE_NPK_CACHE_DIR` 指定已授权的绝对路径。缓存保留目录条目及数据范围。读取时核对包头与目录表，按变化范围重建，帧像素按需解码。
- 关闭或清理后可以重新建立。不要把缓存放进资源目录或提交到仓库，索引可能包含路径与资源名称。

## 回归测试

`cargo test --locked --test integration 'ui_offscreen::'` 检查离屏打开、切换、预览和缓存设置。`cargo test --locked --lib 'index_cache'` 覆盖失效、并发写入和损坏恢复。使用真实资料复测时，公开记录保留格式、工具链、测量条件与匿名聚合结果，样本和原始日志留在本地。
