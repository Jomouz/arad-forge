// SPDX-License-Identifier: GPL-3.0-only
//! Authoritative `arad-forge-pvf` Skill generator, on-disk materializer,
//! MCP client config snippets, and scenario-aware one-click AI assist prompt builder.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::core::catalog::dict::{CATEGORY_RULES, KNOWN_FILE_TYPE_EXTS, get_prase_dic};
use crate::core::catalog::{TagStore, normalize_tag};
use crate::core::text::{JsonValue, app_config_dir, to_json_pretty};

use super::super::session::WorkspaceSession;
use super::bridge::DEFAULT_MCP_PORT;
use super::catalog_media::{collect_tag_sample_snippets, resolve_one_tag};
use super::tools::{EditorCursorSnapshot, McpHostContext};

pub const SKILL_NAME: &str = "arad-forge-pvf";
pub const SKILL_RESOURCE_URI: &str = "skill://arad-forge-pvf/SKILL.md";

/// Preset prompt scenarios selectable in the `AI 协助` workbench dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromptScenario {
    #[default]
    General,
    ProofreadBookmarks,
    TranslateForeignNames,
    ReviewChanges,
}

impl PromptScenario {
    pub const SELECT_OPTIONS: [(usize, &str); 4] = [
        (0, "通用改包"),
        (1, "校订书签"),
        (2, "翻译外文名"),
        (3, "审阅改动"),
    ];

    pub const fn from_index(idx: usize) -> Self {
        match idx {
            1 => Self::ProofreadBookmarks,
            2 => Self::TranslateForeignNames,
            3 => Self::ReviewChanges,
            _ => Self::General,
        }
    }
}

fn fallback_tag_store() -> &'static TagStore {
    static STORE: OnceLock<TagStore> = OnceLock::new();
    STORE.get_or_init(TagStore::load)
}

/// Hybrid IDA-style `reference(query)`: searches curated PVF modding cards, canonical directory
/// categories, AND the live 4-tier `[tag]` dictionary (`user > korean_native > library > prase`)
/// plus real decompiled script `Examples:` snippets from the currently opened PVF archive.
pub fn lookup_pvf_reference_with_context(query: &str, ctx: Option<&McpHostContext<'_>>) -> String {
    struct RefCard {
        id: &'static str,
        keywords: &'static [&'static str],
        body: &'static str,
    }

    const CARDS: &[RefCard] = &[
        RefCard {
            id: "formats",
            keywords: &[
                "formats",
                "legacy",
                "nkpi",
                "nkpi_tokens",
                "channel",
                "save_as",
                "export_plan",
                "另存",
                "回放",
                "渠道",
                "频道",
            ],
            body: r#"## formats · 用可逆格式编辑并交付副本
- 先查 `pvf_workspace_status.capabilities` 是否允许新增、克隆、删除或查 `.lst` 编号。早期包按原编码编辑无损文本，频道文件须依次保留 `[dungeon]`、`[server]` 和 `[/server]`，无 NUL 字节且正文小于 1 MiB。
- NKPI 和分段保护脚本用 `pvf_read_file(path=..., decompile_mode="nkpi_tokens")` 读取。`is_script_editable=true` 时按 `#NKPI_Tokens` 原稿编辑，保留标头和制表符。`is_text_editable=true` 的正文按原编码编辑。
- `pvf_edit_file` 先用 `dry_run=true` 检查 `passed`，正式提交需要 `reason`，只改内存。`pvf_rollback_history(mode="last_transaction")` 撤回最后一笔，默认 `last_ai_batch` 会撤回末尾连续的 AI 步骤。
- GUI 由用户审核保存。独立模式退出前用 `pvf_export_plan()` 返回的 `plan` 交给 CLI `edit --plan -`；仅启动时授权 `--output-dir` 才能 `pvf_save_as(filename="patched.pvf")`。只有 `persistence=verified` 表示副本已写入。"#,
        },
        RefCard {
            id: "syntax",
            keywords: &[
                "syntax",
                "bytecode",
                "b0d0",
                "pvf_file",
                "tab",
                "float",
                "i32",
                "f32",
                "link",
                "str",
                "语法",
                "字节码",
                "浮点",
                "整数",
                "注释",
                "链接",
                "编译",
            ],
            body: r#"## syntax · 经典 PVF 二进制与纯文本脚本红线
1. **区分存储形态**：
   - **二进制脚本（`is_script_editable=true`）**：须保留 `#PVF_File`；Token 间**只能用 Tab (`\t`) 或换行**，严禁空格分隔标签与值（`[price] 50000` 报错，须写 `[price]\n\t50000`）；**严禁 `//` 或 `#` 注释**。
   - **纯文本脚本（`is_text_editable=true, is_script_editable=false`）**：按原文件编码无损回写，允许原样保留 `//` 注释；`pvf_read_file` 自动附带 `resolved_links` 解析 `<id::key>`；编辑 60US `.str` 文件时若行内含 `@GBK936@` 前缀须原样保留。
2. **整数 vs 浮点**：无小数点（`100`）编译为 `i32`，带小数点（`100.0`）为 `f32`；**严禁擅自增删 `.0`**。
3. **字符串、链接与编码一致**：字面量用反引号 `` `...` ``；`<14::name_xxx`预览`>` 编译时会剥离预览，**只改预览无效**，须改为内联 `` `新文本` `` 或改对应 `.str`。读写均保持默认 `raw_links=true`；写入游戏内文本须与封包 `encoding` 一致（如台服 `TW/Big5` 须用繁体中文）。
4. **结构与预检**：原样保留 `{3=...}`/`{6=`...`}`/`{8=`...`}`/`{11=`...`}` 与闭合标签 `[/...]`；不确定补丁时先传 `pvf_edit_file(..., dry_run=true)` 预编译校验。"#,
        },
        RefCard {
            id: "lst",
            keywords: &[
                "lst", "id", "code", "create", "clone", "register", "注册", "编号", "新建", "克隆",
                "索引",
            ],
            body: r#"## lst · 新建条目与 `.lst` 索引注册规范
1. **分配空闲编号**：先调 `pvf_resolve_reference(suggest_free_lst_code_for="equipment"|"skill/swordmanskill.lst"|...)` 获取空闲数字 ID。
2. **单步原子克隆 + 注册**：用 `pvf_edit_file(batch=[{path: 新路径, clone_from: 模板路径, edits: [...]}, {path: ".../*.lst", edits: [...]}], reason=...)` 一次事务提交（克隆新建与登记 `.lst` 同生共死，失败零写入）。
3. **路径相对基准（高频大坑）**：`<dir>/<name>.lst` 内登记的路径是**相对于 `<dir>/` 所在目录**，**严禁重复写顶层目录前缀**！
   - 例：在 `equipment/equipment.lst` 中注册 `equipment/character/swordman/weapon/new.equ` 时，须写 ``character/swordman/weapon/new.equ``（而不是 `equipment/character/...`）。
4. **核对格式**：改 `.lst` 前先用 `pvf_read_file` 看清末尾 3 行（确认是否带 `#PVF_File` 及 `ID\t`path`` 分隔格式）。"#,
        },
        RefCard {
            id: "skill",
            keywords: &[
                "skill", "skl", "nut", "sqr", "atk", "obj", "cool", "damage", "技能", "冷却",
                "倍率", "二觉",
            ],
            body: r#"## skill · 技能冷却 / 倍率 / 形态定位指南
- **索引路径**：`skill/` 下职业 `.lst`（如 `skill/swordmanskill.lst`）→ `skill/**/*.skl`。
- **核心标签**：`[cool time]`（常为毫秒，`6000`=`6.0秒`）、`[consume MP]`、`[static data]`、`[level info]`；注意区分 `[dungeon]` 与 `[pvp]` 区块。
- **关键核查**：
  1. 若 `pvf_profile.has_sqr_nut=true`，大量二觉/新技能或魔改逻辑可能由 `sqr/**/*.nut` 接管，仅改 `.skl` 可能不生效。
  2. 用 `pvf_resolve_reference(ref_path=...)` 跟进关联 `.atk`/`.obj`/`.ani`。
  3. `[static data]`/`[level info]` 列含义不明时，用 `pvf_read_file(paths=[...], sections=["[static data]", "[level info]"])` 横向对照同职业 1~2 个技能，严禁猜测。"#,
        },
        RefCard {
            id: "equipment",
            keywords: &[
                "equipment",
                "equ",
                "avatar",
                "set",
                "weapon",
                "armor",
                "装备",
                "时装",
                "套装",
                "词条",
            ],
            body: r#"## equipment · 装备 / 时装 / 套装定位指南
- **索引路径**：`equipment/equipment.lst` → `equipment/**/*.equ`（时装在 `equipment/character/*/avatar/`）。
- **核心标签**：四维/抗魔/攻击、`[if]`-`[then]` 触发条件、套装 `[set item]`、`[icon]`（可用 `pvf_inspect_media` 核对贴图）。
- **提示**：克隆新装备建议在 `pvf_edit_file(batch=[...])` 中同步注册到 `equipment/equipment.lst`（路径去掉 `equipment/` 前缀）。"#,
        },
        RefCard {
            id: "stackable",
            keywords: &[
                "stackable",
                "stk",
                "shop",
                "shp",
                "cashshop",
                "box",
                "消耗品",
                "礼盒",
                "商店",
                "道具",
            ],
            body: r#"## stackable · 消耗品 / 礼盒 / 商店定位指南
- **索引路径**：`stackable/stackable.lst` → `stackable/**/*.stk`；商店 `itemshop/*.shp`、`cashshop/`。
- **核心核查**：叠加上限 `[stack limit]`、礼盒抽取表、售价与兑换货币；涉及物品 ID 时用 `pvf_resolve_reference(lst_code=...)` 反查具体路径。"#,
        },
        RefCard {
            id: "monster",
            keywords: &[
                "monster", "mob", "dungeon", "dgn", "quest", "etc", "chr", "怪物", "副本", "任务",
                "全局",
            ],
            body: r#"## monster · 怪物 / 副本 / 任务与全局规则
- **索引路径**：`monster/*.lst` → `.mob`、`dungeon/*.lst` → `.dgn`、`etc/`、`character/*.chr`。
- **任务目录**：看 `pvf_profile.quest_dir` 区分 `n_quest/` 与旧版 `quest/`。
- **常见关注**：血量/防御/掉落表、强化概率、疲劳值与职业成长曲线。"#,
        },
        RefCard {
            id: "bookmarks",
            keywords: &[
                "bookmark",
                "note",
                "file_note",
                "dir_note",
                "proofread",
                "translate",
                "korean",
                "书签",
                "校订",
                "翻译",
                "外文",
                "韩文",
            ],
            body: r#"## bookmarks · 四层注释优先级与无损书签校订
1. **解读优先级**：`user_comment`（用户校准，最高） > `korean_comment`（PVF 韩文原厂注释，歧义时优先于中文库） > `library_comment`（内置中文库） > `prase_comment`（`PraseInfo`）。
2. **校订标签**：`pvf_query_bookmarks(audit_filter="needs_proofread", limit=30)` 获取缺注/外文注标签及用法样本 → `pvf_upsert_bookmark(operations=[...], reason="...")`。
3. **翻译外文名**：`pvf_search(only_foreign_or_unnoted=true, limit=50)` 筛选韩/日/英文名条目 → 批量 `pvf_read_file(paths=[...], sections=["[name]", "[explain]"])` → `pvf_upsert_bookmark(operations=[{kind:"file_note", path:..., comment:中文译名}])`。
4. **安全特性**：只读封包亦可校订书签，变更保存在本地配置中，支持一键撤回。"#,
        },
        RefCard {
            id: "media",
            keywords: &[
                "media",
                "img",
                "ani",
                "npk",
                "sprite",
                "icon",
                "png",
                "贴图",
                "图标",
                "动画",
                "动作帧",
            ],
            body: r#"## media · NPK / IMG 贴图与 ANI 动作帧核对
- 用 `pvf_inspect_media(search=...)` 检索贴图。返回 PNG 时需指定一个目标：`pvf_inspect_media(img_path=..., frame_index=0, render_png=true)`，或改用 `ani_path`。
- 需先确认 `pvf_workspace_status` 中 `image_packs_mounted=true`（或当前打开的是 `.npk`）。精确校验用 `strict_frame=true`，否则越界会回退，请比较 `requested_frame_index` 和 `actual_frame_index`。"#,
        },
    ];

    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() || matches!(q.as_str(), "overview" | "index" | "help" | "all") {
        return r#"# AradForge PVF 参考索引（按需查询 `pvf_reference(query)`）

可用主题：
- `formats`：早期文本、频道与 NKPI 的可逆写法、事务撤回、导出和另存
- `syntax`：经典 PVF 二进制编译红线（`#PVF_File`、Tab 分隔、`i32`/`f32` 小数点、`<id::key>`、禁 `//`）
- `lst`：单步原子克隆新建与 `.lst` 注册（含相对目录路径防重坑）
- `skill`：技能 `.skl` 冷却/倍率、`sqr/*.nut` 接管与 `.atk`/`.obj` 联动
- `equipment`：装备/时装/套装 `.equ` 路径与触发标签
- `stackable`：消耗品/礼盒 `.stk` 与商店 `.shp`
- `monster`：怪物 `.mob`、副本 `.dgn`、任务目录与 `etc/`
- `bookmarks`：四层注释优先级（用户 > 韩文原注 > 中文库 > PraseInfo）与无损外文译名校订
- `media`：`ImagePacks2` NPK/IMG/ANI 贴图与动画帧核对
- `categories`：38 项 DNF 经典顶层目录与 FileType 扩展名对照表
- **直接查标签**：传入任意 `[tag]` 名或关键字（如 `"[cool time]"`、`"attack info"`），直接返回四层释义、`PraseInfo` 列宽及当前封包真实片段范例。

汇报规范：修改写入必写简明中文 `reason`；完成后向用户交代「改了哪个对象」「[tag] 原值 → 新值（附单位换算）」「游戏内实际体感效果」。"#
            .to_owned();
    }

    if matches!(
        q.as_str(),
        "categories" | "dirs" | "filetypes" | "目录" | "分类"
    ) {
        let mut out =
            String::from("## categories · DNF 经典 PVF 目录与扩展名对照\n\n### 顶层目录\n");
        for &(prefix, note) in CATEGORY_RULES {
            let _ = writeln!(out, "- `{}`：{}", prefix.trim_end_matches('/'), note);
        }
        out.push_str("\n### 常见脚本扩展名\n");
        let exts: Vec<String> = KNOWN_FILE_TYPE_EXTS
            .iter()
            .filter(|&&(ext, _)| !ext.is_empty())
            .map(|&(ext, label)| format!("`.{ext}`({label})"))
            .collect();
        out.push_str(&exts.join(" · "));
        return out;
    }

    let tokens: Vec<&str> = q
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c <= '\u{7F}')
        .filter(|s| !s.is_empty())
        .collect();

    let mut scored_cards: Vec<(usize, &RefCard)> = CARDS
        .iter()
        .filter_map(|card| {
            let mut score = 0usize;
            if card.id == q {
                score += 100;
            }
            for &kw in card.keywords {
                if q == kw {
                    score += 50;
                } else if q.contains(kw) || kw.contains(q.as_str()) {
                    score += 15;
                } else if tokens.iter().any(|t| *t == kw || kw.contains(t)) {
                    score += 8;
                }
            }
            (score > 0).then_some((score, card))
        })
        .collect();
    scored_cards.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut sections: Vec<String> = Vec::new();
    let card_limit = if query.trim().starts_with('[') { 1 } else { 2 };
    for (_, card) in scored_cards.iter().take(card_limit) {
        sections.push(card.body.to_owned());
    }

    // Live 4-tier `[tag]` dictionary + real archive examples (modeled after ida-mcp's reference()).
    let tag_section = lookup_tag_reference_section(query, ctx);
    if !tag_section.is_empty() {
        sections.push(tag_section);
    }

    if sections.is_empty() {
        return format!(
            "未匹配到主题或标签 `{query}`。可用主题：`syntax`、`lst`、`skill`、`equipment`、`stackable`、`monster`、`bookmarks`、`media`、`categories`、`overview`，或直接输入 `[tag]` 名查询标签字典。"
        );
    }
    sections.join("\n\n")
}

fn lookup_tag_reference_section(query: &str, ctx: Option<&McpHostContext<'_>>) -> String {
    let norm_q = normalize_tag(query);
    if norm_q.len() < 2 {
        return String::new();
    }
    let comment_matcher = crate::core::text::KeywordMatcher::new(query.trim(), false, false);
    let sel_path = ctx.and_then(|c| c.session.selected_path.as_deref());
    let prase_dic = sel_path.and_then(get_prase_dic);

    let mut candidates: Vec<(usize, String)> = Vec::new();
    let mut seen = HashSet::new();

    let score_tag = |norm: &str, comment_hit: bool| -> usize {
        if norm == norm_q {
            100
        } else if norm.starts_with(&norm_q) {
            60
        } else if norm.contains(&norm_q) {
            35
        } else if comment_hit {
            20
        } else {
            0
        }
    };

    if let Some(c) = ctx {
        for r in &c.session.annotations.tag_bookmarks {
            let hit = comment_matcher.matches(&r.comment);
            let sc = score_tag(&r.tag, hit);
            if sc > 0 && seen.insert(r.tag.clone()) {
                candidates.push((sc + 10, r.tag.clone()));
            }
        }
        for (norm, cmts) in &c.session.tag_index.native_comments {
            if seen.contains(norm) {
                continue;
            }
            let hit = cmts.iter().any(|n| comment_matcher.matches(&n.text));
            let sc = score_tag(norm, hit);
            if sc > 0 && seen.insert(norm.clone()) {
                candidates.push((sc + 5, norm.clone()));
            }
        }
        for (norm, entries) in c.session.tag_store.library_entries() {
            if seen.contains(norm) {
                continue;
            }
            let hit = entries.iter().any(|e| comment_matcher.matches(&e.comment));
            let sc = score_tag(norm, hit);
            if sc > 0 && seen.insert(norm.clone()) {
                candidates.push((sc, norm.clone()));
            }
        }
    } else {
        for (norm, entries) in fallback_tag_store().library_entries() {
            let hit = entries.iter().any(|e| comment_matcher.matches(&e.comment));
            let sc = score_tag(norm, hit);
            if sc > 0 && seen.insert(norm.clone()) {
                candidates.push((sc, norm.clone()));
            }
        }
    }

    if candidates.is_empty() {
        return String::new();
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    candidates.truncate(12);

    let mut out = String::from("## Tag Dictionary (四层标签释义)\n");
    let mut wanted_brackets = Vec::new();
    for (_, norm) in &candidates {
        let resolved = if let Some(c) = ctx {
            resolve_one_tag(c, sel_path, norm)
        } else {
            fallback_tag_store().resolve_single_for_path(None, "", norm, Vec::new())
        };
        let group_len = prase_dic
            .and_then(|d| d.get(&resolved.tag))
            .map(|i| i.group_length)
            .unwrap_or(0);
        let src = resolved.primary_source(true);
        let primary = resolved.primary_comment().unwrap_or("(无注释)");
        let group_str = if group_len > 0 {
            format!(", group={group_len}")
        } else {
            String::new()
        };
        let kr_extra = match resolved.korean_comment() {
            Some(kr) if Some(kr) != resolved.primary_comment() => format!(" [韩: {kr}]"),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "- `{}` ({src}{group_str}): {primary}{kr_extra}",
            resolved.tag
        );
        wanted_brackets.push(resolved.tag);
    }

    if let Some(c) = ctx
        && c.session.is_open()
    {
        let sample_targets: Vec<String> = wanted_brackets.into_iter().take(6).collect();
        let samples = collect_tag_sample_snippets(c, &sample_targets);
        if !samples.is_empty() {
            out.push_str("\n### Examples (当前封包真实片段)\n");
            let mut shown = 0usize;
            for tag in &sample_targets {
                if let Some(snip) = samples.get(tag) {
                    let _ = writeln!(out, "- `{tag}` → `{snip}`");
                    shown += 1;
                    if shown >= 3 {
                        break;
                    }
                }
            }
        }
    }
    out.trim_end().to_owned()
}

/// Returns the balanced, action-first `SKILL.md` instructing AI Agents how to profile
/// the opened PVF, locate target files & comments (`User > Korean > Library`),
/// proofread bookmarks/foreign names, create/batch-edit safely, inspect sprites,
/// clearly explain in-game effects, and obey Classic PVF bytecode constraints.
pub fn render_pvf_skill_markdown() -> String {
    r#"---
name: arad-forge-pvf
description: >-
  Profile, inspect, annotate, proofread, and safely edit DNF/Arad PVF archives through
  AradForge's built-in 10-tool MCP server with on-demand hybrid pvf_reference lookup,
  User > Korean > Library comment priority, undoable bookmark/translation editing,
  Atomic in-memory multi-file edits, media inspection, and Classic PVF bytecode constraints.
---

# AradForge PVF 协助规范（MCP 操作与改包指南）

你正在通过 **AradForge 内置 MCP 服务器（10 个基础工具，独立模式按权限增加导出和另存）** 操作用户当前打开的 DNF / Arad PVF 编辑器。按需使用 `pvf_reference(query)` 查阅专项细则（`formats`/`syntax`/`lst`/`skill`/`equipment`/`bookmarks`/`media`/`categories`）或任意 `[tag]` 字典与当前封包范例。

## 一、先摸清当前 PVF 是什么底子（动手前必做）

开始前先调用 `pvf_workspace_status`，重点看清：
1. **格式与可编辑性**：先查 `can_edit` 和 `capabilities`，再看文件的 `is_script_editable` / `is_text_editable`。NKPI 和分段保护脚本先用 `decompile_mode="nkpi_tokens"` 读可逆原稿。详见 `pvf_reference("formats")`。书签也可在只读封包上校订。
2. **底包画像（`encoding`、`pvf_profile` 与 `editor_cursor`）**：
   - 关注 `has_sqr_nut`：若为 `true`，二觉/新技能或魔改逻辑可能在 `sqr/*.nut` 接管，仅改 `.skl` 可能不生效。
   - 关注 `lst_registries`、`top_directories` 与 `quest_dir`（`n_quest/` vs `quest/`）。
   - 若 `editor_cursor` 有当前行/选中代码，优先围绕该位置展开。

## 二、改哪里、查什么（高效工具组合与注释铁律）

先用 `pvf_search`（传 `keyword` 检索，省 `keyword` 按 `prefix`/`ext` 分页列文件）定位，再用 `pvf_read_file`（支持 `paths` 批量最多 15 个、`sections` 截 `[tag]` 段、`open_in_editor=true` 同步跳转）：

| 任务场景 | 核心路径与推荐工具组合 | 关联核查点 |
| --- | --- | --- |
| **装备 / 时装 / 套装** | `equipment/equipment.lst` → `.equ`（时装 `avatar/`） | 四维/抗魔/`[if]`-`[then]`/`[set item]` |
| **技能冷却 / 倍率 / 形态** | `skill/` 职业 `.lst` → `.skl`（`[cool time]`/`[static data]`/`[level info]`） | 区分 `[dungeon]`/`[pvp]`；用 `pvf_resolve_reference` 跟进 `.atk`/`.obj`/`sqr/*.nut` |
| **消耗品 / 礼盒 / 商店** | `stackable/stackable.lst` → `.stk`；`itemshop/*.shp`；`cashshop/` | 抽取表、叠加上限、售价与货币 |
| **怪物 / 副本 / 全局规则** | `monster/*.lst` → `.mob`、`dungeon/*.lst` → `.dgn`、`etc/`、`character/*.chr` | 血量/掉落/强化概率/职业成长 |
| **新建条目并注册 `.lst`** | `pvf_resolve_reference(suggest_free_lst_code_for=...)` + `pvf_edit_file(batch=[{path, clone_from, edits}, {path: "*.lst", edits}], reason=...)` | 单步原子事务同生共死；**`.lst` 内路径相对于该 `.lst` 所在目录，勿重复写顶层前缀**，追加前先读末尾 3 行 |
| **校订书签 / 翻译外文名** | `pvf_query_bookmarks(audit_filter="needs_proofread")` 或 `pvf_search(only_foreign_or_unnoted=true)` → `pvf_upsert_bookmark(operations=[...])` | 结合韩文原注与脚本上下文给出准确中文译注；不改封包字节且可一键撤回 |
| **核对图标 / 动作帧** | `pvf_inspect_media(search=...)` → `pvf_inspect_media(img_path=..., render_png=true, strict_frame=true)` | 核对动作帧时将 `img_path` 换为 `ani_path` |

**解读 `[tag]` 优先级（`pvf_read_file` 自动附带 `tag_annotations`）**：
1. **`user`（用户自定义注释，最高）** → 2. **`korean_native`（PVF 韩文原版注释，歧义时优先于中文库）** → 3. **`library`（内置中文库）** → 4. **`prase_info`**。
遇无注释或数组列含义不明时**严禁猜测**，用 `pvf_read_file(paths=[...])` 横向对照 1~2 个同类文件核对槽位与单位（时间多为毫秒如 `6000`=`6秒`）。

## 三、把“改了什么、有什么效果”讲清楚（审计与汇报规范）

1. **每次写入须写清简明中文 `reason`**（直接显示在历史卡片上）。
2. **改完后汇报三件事**：
   - **改动对象**：PVF 路径、`[name]`（及 `.lst` 编号）；书签校订列出条目数与代表性对照表；
   - **具体明细**：修改的 `[tag]` 与 **`原值 → 新值`**（附单位换算，如 `6000 → 3000` 即冷却 `6.0秒 → 3.0秒`）；
   - **实际效果与撤回提醒**：区分预期效果和实际验证。`last_transaction` 只退最近一笔；GUI 由用户确认保存。独立会话改动仅在内存中，退出前导出 `pvf_export_plan` 的 `plan`，或在已授权时用 `pvf_save_as` 另存。

## 四、经典 PVF 编译与安全红线（硬性约束）

1. **区分二进制与纯文本**：二进制脚本（`is_script_editable=true`）须保留 `#PVF_File`，Token 间**只能用 `Tab (\t)` 或换行**，严禁空格分隔标签与数值，且**禁写 `//` 或 `#` 注释**；纯文本脚本（`is_text_editable=true, is_script_editable=false`）按原编码回写，`pvf_read_file` 自动附带 `resolved_links` 解析 `<id::key>`，改 60US `.str` 须保留 `@GBK936@` 前缀。
2. **严守 `i32` / `f32` 类型**：无小数点（`100`）为 `i32`，带小数点（`100.0`）为 `f32`；**严禁擅自增删 `.0`**。
3. **字符串与 `<id::key`预览`>`**：字面量用反引号 `` `...` ``；`<14::name_xxx`预览`>` 编译会剥离预览，**只改预览无效**，须改为内联 `` `新文本` `` 或改 `.str`，并保持 `raw_links=true` 读写一致；台服 `TW/Big5` 封包写入文本须用繁体中文以防客户端乱码。
4. **结构、预检与事务**：原样保留 `{3=...}`/`{6=`...`}`/`{8=`...`}`/`{11=`...`}` 与闭合标签；不确定时先调 `pvf_edit_file(..., dry_run=true)` 预检；跨文件联改用 `batch` 事务提交；遇到 `dirty` 提示立即停手告知用户；出错用 `pvf_rollback_history` 精确回退。
"#
    .to_owned()
}

/// Ensures `%APPDATA%\arad-forge\skills\arad-forge-pvf\SKILL.md` exists and is up to date.
pub fn ensure_default_skill_file() -> Option<PathBuf> {
    let dir = app_config_dir()?.join("skills").join(SKILL_NAME);
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("SKILL.md");
    let content = render_pvf_skill_markdown();
    let needs_write = std::fs::read_to_string(&path).ok().as_deref() != Some(content.as_str());
    if needs_write {
        std::fs::write(&path, content.as_bytes()).ok()?;
    }
    Some(path)
}

/// Builds a Streamable HTTP MCP client config snippet pointing to the live AradForge GUI bridge.
pub fn build_mcp_http_config_json(port: u16) -> String {
    let url = format!("http://127.0.0.1:{port}/mcp");
    let root = JsonValue::obj(vec![(
        "mcpServers",
        JsonValue::obj(vec![(
            "arad-forge",
            JsonValue::obj(vec![
                ("type", JsonValue::String("http".into())),
                ("url", JsonValue::String(url)),
            ]),
        )]),
    )]);
    to_json_pretty(&root)
}

/// Builds a Stdio MCP client config snippet launching `arad-forge.exe mcp`.
pub fn build_mcp_stdio_config_json(exe_path: Option<&Path>) -> String {
    let cmd = exe_path
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "arad-forge.exe".to_owned());
    let root = JsonValue::obj(vec![(
        "mcpServers",
        JsonValue::obj(vec![(
            "arad-forge",
            JsonValue::obj(vec![
                ("command", JsonValue::String(cmd)),
                (
                    "args",
                    JsonValue::Array(vec![JsonValue::String("mcp".into())]),
                ),
            ]),
        )]),
    )]);
    to_json_pretty(&root)
}

/// Builds a one-line `claude mcp add` command for Claude Code CLI users.
pub fn build_claude_cli_add_cmd(port: u16) -> String {
    format!("claude mcp add --transport http arad-forge http://127.0.0.1:{port}/mcp")
}

/// Builds a scenario-aware, compact AI Assist prompt focused on live delta context
/// (omitting verbose MCP setup boilerplate when the local bridge is already running).
pub fn build_ai_assist_prompt_with(
    session: &WorkspaceSession,
    mcp_port: Option<u16>,
    skill_path: Option<&Path>,
    exe_path: Option<&Path>,
    cursor: Option<&EditorCursorSnapshot>,
    scenario: PromptScenario,
) -> String {
    let port = mcp_port.unwrap_or(DEFAULT_MCP_PORT);
    let mut out = String::with_capacity(640);

    let intro = match scenario {
        PromptScenario::General => "请通过 `arad-forge` MCP 协助分析并修改当前 PVF 封包。",
        PromptScenario::ProofreadBookmarks => {
            "请通过 `arad-forge` MCP 审计并校订当前 PVF 的标签书签注释（补全或修正为准确 DNF 中文术语）。"
        }
        PromptScenario::TranslateForeignNames => {
            "请通过 `arad-forge` MCP 排查当前 PVF 中韩/日/英文名称条目，批量写入中文 `file_note`（不改封包脚本）。"
        }
        PromptScenario::ReviewChanges => {
            "请通过 `arad-forge` MCP 审阅当前会话全部修改历史，核查语法安全与游戏内实际影响。"
        }
    };
    let _ = writeln!(out, "{intro}");

    if mcp_port.is_none() {
        let exe_str = exe_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "arad-forge.exe".to_owned());
        let _ = writeln!(out);
        let _ = writeln!(out, "【MCP 接入（请先在 AradForge 右下角开启）】");
        let _ = writeln!(out, "- HTTP：http://127.0.0.1:{port}/mcp");
        let _ = writeln!(out, "- Stdio：\"{exe_str}\" mcp");
        if let Some(sp) = skill_path {
            let _ = writeln!(out, "- Skill：{} / {SKILL_RESOURCE_URI}", sp.display());
        } else {
            let _ = writeln!(out, "- Skill：{SKILL_RESOURCE_URI}");
        }
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "【当前现场】");
    if session.is_open() {
        let enc_part = if session.detected_encoding_label.is_empty() {
            String::new()
        } else {
            format!(" · {}", session.detected_encoding_label)
        };
        let _ = writeln!(
            out,
            "- 封包：{}（{}{enc_part} · {}）",
            session.archive_display_name(),
            session.source_summary,
            if session.source_can_edit {
                "可编辑"
            } else {
                "只读"
            }
        );
        if let Some(ref sel) = session.selected_path {
            let resolved_name = session
                .annotations
                .custom_file_note(sel)
                .map(str::to_owned)
                .or_else(|| {
                    session
                        .file_name_cache
                        .get(sel)
                        .and_then(|v| v.clone())
                        .or_else(|| {
                            session.source.as_ref().and_then(|arc| {
                                let g = arc.read().unwrap_or_else(|e| e.into_inner());
                                g.script_name(sel)
                            })
                        })
                });
            let name_suffix = resolved_name
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(|n| format!(" [{n}]"))
                .unwrap_or_default();
            let lst_suffix = session
                .source
                .as_ref()
                .and_then(|arc| {
                    let g = arc.read().unwrap_or_else(|e| e.into_inner());
                    super::tools::lst_code_of(&g, sel).map(|c| format!(" (#{c})"))
                })
                .unwrap_or_default();
            let _ = writeln!(out, "- 当前文件：`{sel}`{name_suffix}{lst_suffix}");
            if let Some(cur) = cursor {
                let sec_str = cur
                    .active_section
                    .as_deref()
                    .map(|s| format!(" · {s}"))
                    .unwrap_or_default();
                let _ = writeln!(out, "- 光标：L{}{sec_str}", cur.line_1based);
                if let Some((l1, l2)) = cur.selected_lines
                    && let Some(ref text) = cur.selected_text
                    && !text.trim().is_empty()
                {
                    let _ = writeln!(out, "- 选区（L{l1}-L{l2}）：");
                    let _ = writeln!(out, "```text\n{}\n```", text.trim_end());
                }
            }
        }
        if session.history.cursor > 0 {
            let _ = writeln!(
                out,
                "- 历史：活动 {} 步（AI {} 步）",
                session.history.cursor,
                session.history.active_ai_steps()
            );
        }
    } else {
        let _ = writeln!(out, "- 尚未打开封包（我将在 AradForge 中打开后继续）");
    }

    let _ = writeln!(out);
    match scenario {
        PromptScenario::General => {
            out.push_str("需求：\n");
        }
        PromptScenario::ProofreadBookmarks => {
            out.push_str(
                "步骤：\n\
                 1. `pvf_query_bookmarks(audit_filter=\"needs_proofread\", limit=30)` 获取待校订标签与样本；\n\
                 2. 优先依据韩文原注与上下文整理中文术语；\n\
                 3. `pvf_upsert_bookmark(operations=[...], reason=\"...\")` 批量写入并输出对照表。\n",
            );
        }
        PromptScenario::TranslateForeignNames => {
            out.push_str(
                "步骤：\n\
                 1. `pvf_search(only_foreign_or_unnoted=true, limit=50)` 筛出外文名条目；\n\
                 2. 不确定的条目用 `pvf_read_file(paths=[...], sections=[\"[name]\", \"[explain]\"])` 核对；\n\
                 3. `pvf_upsert_bookmark(operations=[{kind:\"file_note\", path:..., comment:中文译名}])` 批量写入并输出对照表。\n",
            );
        }
        PromptScenario::ReviewChanges => {
            out.push_str(
                "步骤：\n\
                 1. `pvf_workspace_status(include_diff=true)` 查看全部修改历史与前后差异；\n\
                 2. 核查语法安全（Tab/i32 vs f32/关联 `.lst`/`.nut`）与游戏内平衡性影响；\n\
                 3. 给出简洁审阅结论与风险清单（如需回退标明步号）。\n",
            );
        }
    }
    out
}
