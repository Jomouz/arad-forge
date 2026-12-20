// SPDX-License-Identifier: GPL-3.0-only
use std::collections::HashMap;
use std::ops::RangeInclusive;

use arad_forge::core::text::EncodingChoice;
use arad_forge::service::cli_progress::{
    EOF_KEYS, Mode, PROGRESS_HELP, Progress, QUIET_HELP, invocation, powershell_command, quote,
    show_guide,
};

pub(super) const READ_LINES: usize = 80;
pub(super) const READ_BODY_KIB: usize = 12;
pub(super) const PAGE_SIZE: usize = 20;

struct Command {
    name: &'static str,
    positionals: &'static str,
    count: RangeInclusive<usize>,
    description: &'static str,
    options: &'static [&'static str],
}

const COMMANDS: &[Command] = &[
    Command {
        name: "info",
        positionals: "<封包>",
        count: 1..=1,
        description: "查看格式、编码和条目数",
        options: &[JSON],
    },
    Command {
        name: "ls",
        positionals: "<封包> [前缀] [条数=50]",
        count: 1..=3,
        description: "列出内部路径",
        options: &[],
    },
    Command {
        name: "cat",
        positionals: "<封包> <条目>",
        count: 2..=2,
        description: "输出完整可渲染正文或十六进制预览",
        options: &[
            "--compat  使用兼容反编译",
            "--tokens  NKPI 脚本按可回编 Token 输出；与 --compat 互斥",
            "--raw-links  保留原始字符串引用，适合复制到编辑计划",
        ],
    },
    Command {
        name: "read",
        positionals: "<封包> <条目> [更多条目...]",
        count: 2..=16,
        description: "读取正文、标签注释、书签和字符串引用，最多 15 个条目",
        options: &[
            "--section <标签>  按标签取段，可重复，含空格的标签用引号包住",
            "--start-line <1..1000000>  起始行，从 1 计数，与 --section 二选一",
            "--max-lines <1..2000>  每个条目的行数上限",
            "--compat  使用兼容反编译",
            "--tokens  NKPI 脚本按可回编 Token 输出；与 --compat 互斥",
            "--resolve-links  展开字符串引用预览，编辑时保留默认原始写法",
            DETAIL,
            JSON,
        ],
    },
    Command {
        name: "search",
        positionals: "<封包> <string|number|name|path> <关键词>",
        count: 3..=3,
        description: "搜索并输出分页结果、登记编号和文件备注",
        options: &[
            "--prefix <前缀>  按封包内路径前缀过滤，如 skill/",
            "--ext <扩展名>  如 skl 或 .skl",
            "--limit <1..200>  每页条数",
            "--offset <偏移>  从 0 计数，续页用 next_offset",
            "--start-match  从名称或字符串开头匹配",
            "--like  对名称或字符串按 *（任意字符）、?（单字符）、#（数字）匹配",
            "--foreign-only  只保留有外文名称且尚无文件备注的条目",
            DETAIL,
            JSON,
        ],
    },
    Command {
        name: "status",
        positionals: "<封包>",
        count: 1..=1,
        description: "查看封包能力、脚本格式和编辑提示",
        options: &[DETAIL, JSON],
    },
    Command {
        name: "bookmarks",
        positionals: "<封包> [标签...]",
        count: 1..=201,
        description: "查询四层注释、目录备注、文件备注和置顶条目",
        options: &[
            "--file <条目>  按条目解析标签，展示其文件备注、上级目录备注和置顶状态",
            "--keyword <关键词>  按标签或注释搜索",
            "--limit <1..200>  每页条数，显式传入的标签全部查询",
            "--offset <偏移>  从 0 计数，续页用 next_offset 或 next_notes_offset",
            "--audit <needs_proofread|korean_only|missing|custom>  按待校对、仅韩文、缺注释或自定义筛选",
            "--after-tag <标签>  审计续页，使用 next_after_tag，续页时省略 --offset 和 --notes",
            "--samples  在审计中附带封包实际片段",
            "--notes  查询标签时也显示备注和置顶条目，裸查询会直接显示",
            DETAIL,
            JSON,
        ],
    },
    Command {
        name: "reference",
        positionals: "<主题或标签>",
        count: 1..=1,
        description: "查阅改包规范、标签字典和封包样例",
        options: &["--pvf <封包>  补充包内注释和实际片段", JSON],
    },
    Command {
        name: "resolve",
        positionals: "<封包> <引用路径>",
        count: 2..=2,
        description: "解析相对于源条目的封包内路径",
        options: &["--from <源条目>  引用所在的封包内路径", JSON],
    },
    Command {
        name: "edit",
        positionals: "<PVF> [条目]",
        count: 1..=2,
        description: "默认预检，指定 --output 时校验并另存。支持替换、全文和批量 JSON 计划。NKPI 和分段保护脚本先用 read --tokens 读取。增删、克隆能力见 status",
        options: &[
            "--old <原文>  与 --new 配对，默认要求原文唯一",
            "--new <新文>  删除命中内容时用 --new=",
            "--replace-all  替换原文的所有命中",
            "--from-file <文件>  读取 UTF-8 全文。传 - 读标准输入",
            "--plan <JSON文件>  批量计划。传 - 读标准输入",
            "--dry-run  仅预检，省略 -o 时默认启用",
            "--output <新PVF>  预检通过后另存并验证，路径须不存在。别名 -o",
            "--reason <原因>  记录修改意图",
            DETAIL,
            JSON,
        ],
    },
    Command {
        name: "verify",
        positionals: "<封包>",
        count: 1..=1,
        description: "执行封包完整性校验",
        options: &[JSON],
    },
    Command {
        name: "media",
        positionals: "<封包>",
        count: 1..=1,
        description: "检索 IMG 或检查 IMG/ANI 帧，可导出 PNG",
        options: &[
            "--image-packs <目录>  手动指定 ImagePacks2，优先于自动发现",
            "--search <关键词>  检索 IMG 路径",
            "--img <路径>  IMG 路径，与 --ani 二选一",
            "--ani <路径>  封包内 ANI 路径",
            "--frame <编号>  从 0 开始",
            "--strict-frame  请求帧不可用时失败，不使用替代帧",
            "--limit <1..200>  搜索结果上限",
            "--output <新PNG>  导出帧，不覆盖现有文件。别名 -o",
            JSON,
        ],
    },
    Command {
        name: "run",
        positionals: "<封包>",
        count: 1..=1,
        description: "标准输入每行一条 JSON 请求，逐行响应。",
        options: &[
            "--jsonl  必填。op: status/search/read/resolve/bookmarks/edit/rollback",
            "--output <新PVF>  -o，EOF 时校验另存，不覆盖",
        ],
    },
    Command {
        name: "roundtrip",
        positionals: "<经典 PVF> <输出 PVF>",
        count: 2..=2,
        description: "另存重开并逐条比对",
        options: &[],
    },
    Command {
        name: "recompile",
        positionals: "<经典 PVF> [条数=3000]",
        count: 1..=2,
        description: "抽样检查脚本反编译与重编译的一致性",
        options: &[],
    },
    Command {
        name: "textcheck",
        positionals: "<封包>",
        count: 1..=1,
        description: "检查纯文本编码往返",
        options: &[],
    },
    Command {
        name: "tags",
        positionals: "<封包> [条目]",
        count: 1..=2,
        description: "查看标签覆盖率或条目的标签注释",
        options: &[],
    },
    Command {
        name: "bench",
        positionals: "<封包>",
        count: 1..=1,
        description: "运行封包性能基准",
        options: &[],
    },
    Command {
        name: "diagnostics",
        positionals: "<输出.jsonl>",
        count: 1..=1,
        description: "导出本机诊断日志",
        options: &[],
    },
];

const ENCODING: &str = "--enc <auto|TW|CN|KR|JP|UTF8|Unicode>  默认 auto";
const DETAIL: &str = "--detail  显示完整诊断或注释字段";
const JSON: &str = "--json  标准输出为单行 JSON";

impl Command {
    fn options(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.options
            .iter()
            .copied()
            .chain((!matches!(self.name, "diagnostics" | "reference")).then_some(ENCODING))
            .chain((self.name == "reference").then_some("--enc <编码>  与 --pvf 同用，默认 auto"))
            .chain([PROGRESS_HELP, QUIET_HELP])
    }

    fn help(&self, expanded: bool) {
        println!("用法: arad-forge {} {} [选项]", self.name, self.positionals);
        println!("{}", self.description);
        for option in self.options() {
            if !expanded && matches!(option, PROGRESS_HELP | QUIET_HELP) {
                continue;
            }
            println!("  {option}");
        }
        if !expanded {
            println!("  --progress | --quiet    -h, --help");
            match self.name {
                "read" => println!(
                    "默认 {READ_LINES} 行，共 {READ_BODY_KIB} KiB；按 next_start_line 续读，全文用 cat --raw-links。"
                ),
                "search" => {
                    println!("默认 {PAGE_SIZE} 条。NPK 仅支持 path，早期文本包不支持 number。")
                }
                "edit" => println!(
                    "例：edit Script.pvf --plan edits.json -o patched.pvf；不加 -o 只预检。"
                ),
                "run" => println!(r#"例：{{"op":"status"}}。Ctrl+C 不提交。"#),
                _ => {}
            }
            return;
        }
        println!("  -h, --help");
        match self.name {
            "info" => println!(
                "\n  arad-forge info Script.pvf\n查看编辑能力用 status；检查文件完整性用 verify。"
            ),
            "status" => println!(
                "\n  arad-forge status Script.pvf --json\n先看 can_edit 和 capabilities，再用 search 找条目、read 查正文和可编辑性。"
            ),
            "ls" => println!(
                "\n  arad-forge ls Script.pvf skill/ 20\n每行输出一条路径。按关键词查找用 search Script.pvf path 关键词。"
            ),
            "cat" => println!(
                "\n  arad-forge cat Script.pvf skill/swordman/hardattack.skl --raw-links\n标准输出只含正文或预览，说明走标准错误。分段阅读用 read --section。"
            ),
            "read" => {
                println!(
                    "\n默认每条 {READ_LINES} 行，所有正文合计最多 {READ_BODY_KIB} KiB。续页用 next_start_line。--detail 默认每条 400 行。"
                );
                println!(
                    "  arad-forge read Script.pvf skill/swordman/hardattack.skl --section \"[consume MP]\" --json"
                );
                println!("导出完整原稿用 cat --raw-links。标签用法用 reference \"[标签]\"。");
            }
            "search" => {
                println!(
                    "\nname 搜显示名，path 搜路径，string 搜正文字符串，number 搜整数。默认 {PAGE_SIZE} 条，--detail 默认 50 条。"
                );
                println!("NPK 仅支持 path。早期纯文本 PVF 支持 path、name、string。");
                println!(
                    "  arad-forge search Script.pvf path hardattack --prefix skill/ --limit 10 --json"
                );
            }
            "bookmarks" => {
                println!(
                    "\n默认每组 {PAGE_SIZE} 条，--detail 默认 50 条。--notes 包含目录、文件备注和置顶。"
                );
                println!(
                    "  arad-forge bookmarks Script.pvf \"[consume MP]\" --file skill/swordman/hardattack.skl"
                );
            }
            "reference" => {
                println!(
                    "\n主题可用 overview、syntax、lst、skill、equipment、bookmarks 等，也可直接查标签。"
                );
                println!("  arad-forge reference \"[consume MP]\" --pvf Script.pvf");
            }
            "resolve" => println!(
                "\n  arad-forge resolve Script.pvf swordman/hardattack.skl --from skill/swordmanskill.lst"
            ),
            "edit" => {
                println!(
                    "\n  arad-forge edit Script.pvf skill/swordman/hardattack.skl --old 15 --new 25"
                );
                println!(
                    "  arad-forge edit Script.pvf skill/swordman/hardattack.skl --old 15 --new 25 -o patched.pvf"
                );
                println!("  arad-forge edit Script.pvf --plan edits.json --dry-run --json");
                println!("  arad-forge verify patched.pvf");
                println!(
                    "预检通过不代表落盘。另存成功返回 persistence=verified。\n--plan - 和 --from-file - 会一直读到输入结束（EOF），手动输入时{EOF_KEYS}结束。"
                );
                println!(
                    r#"计划示例 {{"batch":[{{"path":"etc/demo.txt","old_text":"旧值","new_text":"新值"}}]}}"#
                );
                println!(
                    "操作支持 edit/create/delete。每项可按操作提供 content、clone_from 和 edits。详细规则见 reference syntax 和 reference lst。"
                );
            }
            "run" => {
                let exe = powershell_command();
                println!(
                    r#"
在程序目录用 PowerShell 单次测试（管道结束后自动退出）：
  '{{"op":"status"}}' | {exe} run Script.pvf --jsonl
手动运行 arad-forge run Script.pvf --jsonl 后，每行输入一个对象，例如：
  {{"op":"search","kind":"path","keyword":".skl","limit":5}}
  {{"op":"read","path":"skill/swordman/hardattack.skl"}}
每行最多 16 MiB。{EOF_KEYS}结束输入（EOF）；Ctrl+C 是中断，不是提交。
交互终端可以输入 help 重看示例，exit 取消且不另存。管道及 --quiet 模式只接受 JSONL。
省略 -o 只改内存。指定 -o 时，所有行成功且有生效的完整修改才校验另存。"#
                );
            }
            "media" => println!(
                "\n  arad-forge media Script.pvf --image-packs ./ImagePacks2 --search icon.img\n  arad-forge media Script.pvf --img sprite/icon.img --frame 0 --strict-frame -o icon.png\n请把示例路径换成实际搜索结果。"
            ),
            "verify" => println!(
                "\n  arad-forge verify patched.pvf --json\n检查 supported、ok_count 和 bad_count。不支持完整校验或发现异常时退出码非零。"
            ),
            "roundtrip" => println!(
                "\n  arad-forge roundtrip Script.pvf copy.pvf\n会实际写出副本并重开比对。请使用新的输出路径；不写文件用 verify。"
            ),
            "recompile" => println!(
                "\n  arad-forge recompile Script.pvf 100\n最多检查 100 个脚本，不保存修改。"
            ),
            "textcheck" => println!(
                "\n  arad-forge textcheck Script.pvf\n查看 roundtrip_fail 和混合编码统计，不写入封包。"
            ),
            "tags" => println!(
                "\n  arad-forge tags Script.pvf\n  arad-forge tags Script.pvf skill/swordman/hardattack.skl"
            ),
            "bench" => println!(
                "\n  arad-forge bench Script.pvf\n依次测量打开、目录索引、校验、反编译和搜索，耗时可能较长。"
            ),
            "diagnostics" => println!(
                "\n  arad-forge diagnostics report.jsonl\n导出已有诊断记录，不会启动持续监控。"
            ),
            _ => {}
        }
    }
}

pub(super) struct Args<'a> {
    pub progress: Progress,
    pub error_code: std::cell::Cell<&'static str>,
    pub printed_json: std::cell::Cell<bool>,
    pub pos: Vec<&'a str>,
    options: HashMap<&'static str, Vec<&'a str>>,
}

impl<'a> Args<'a> {
    pub fn flag(&self, option: &str) -> bool {
        self.options.contains_key(option)
    }

    pub fn value(&self, option: &str) -> Option<&'a str> {
        self.values(option).first().copied()
    }

    pub fn values(&self, option: &str) -> &[&'a str] {
        self.options.get(option).map_or(&[], Vec::as_slice)
    }

    pub fn number(
        &self,
        option: &str,
        range: RangeInclusive<usize>,
    ) -> Result<Option<usize>, String> {
        self.value(option)
            .map(|raw| {
                raw.parse::<usize>()
                    .ok()
                    .filter(|n| range.contains(n))
                    .ok_or_else(|| {
                        format!(
                            "{option} 需要 {}..={} 内的整数，收到 {raw:?}",
                            range.start(),
                            range.end()
                        )
                    })
            })
            .transpose()
    }

    pub fn pos_number(&self, index: usize, default: usize) -> Result<usize, String> {
        self.pos.get(index).map_or(Ok(default), |raw| {
            raw.parse()
                .map_err(|_| format!("条数应为非负整数，收到 {raw:?}"))
        })
    }

    pub fn encoding(&self) -> Result<EncodingChoice, String> {
        let raw = self.value("--enc").unwrap_or("auto");
        EncodingChoice::try_from_name(raw)
    }
}

fn root_help(expanded: bool) {
    println!("AradForge v{}", env!("CARGO_PKG_VERSION"));
    println!("用法: arad-forge [cli] <命令> [参数...]");
    #[cfg(feature = "gui")]
    println!("无参数打开桌面。带参数运行 CLI 或 Stdio MCP。");
    println!("\n  看封包   info / status      格式、条目数、编辑能力");
    println!("  找条目   ls / search        路径、名称、字符串、整数");
    println!("  读内容   read / cat         预览或全文");
    println!("  查规则   bookmarks / reference / resolve");
    println!("  改封包   edit               默认预检，-o 另存");
    println!("  检查     verify / roundtrip / recompile / textcheck / tags / bench");
    println!("  导出     media 贴图 / diagnostics 诊断日志");
    if expanded {
        println!("\n直接运行，完成后退出（请换成实际封包和条目路径）");
        let exe = invocation();
        println!("  {exe} status Script.pvf");
        println!("  {exe} search Script.pvf path hardattack --limit 5");
        println!("  {exe} read Script.pvf skill/swordman/hardattack.skl");
    } else {
        println!("  会话     run --jsonl / mcp  等待标准输入");
    }
    println!("首次修改   search → read → edit 预检 → edit -o 写入 → verify");
    if !expanded {
        println!("arad-forge <命令> --help；加 --progress 看示例");
        println!("--json / --detail（部分命令）  --quiet  -V, --version");
        return;
    }
    println!("\n等待标准输入的命令（关闭输入结束，Ctrl+C 中断）");
    println!("  run Script.pvf --jsonl   每行一个 JSON 操作，输入结束才结算");
    println!("  mcp                      等待客户端的 JSON-RPC，默认代理桌面端");
    println!("  mcp --pvf Script.pvf     独立服务，无需桌面端；手动测试见 mcp --help");
    println!("  edit 的 --plan - / --from-file - 会读到输入结束（EOF）");
    println!();
    println!("命令帮助   arad-forge <命令> --help");
    println!("输出选项   支持的命令用 --json 给脚本读取，用 --detail 展开细节");
    println!("进度提示   终端自动显示在标准错误；--progress 强制显示，--quiet 关闭");
    println!("-h, --help    -V, --version");
}

// Suggest only unambiguous, single-edit ASCII typos. Never execute a correction.
fn correction<'a>(raw: &str, choices: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    if !raw.is_ascii() || raw.len() < 2 {
        return None;
    }
    let raw = raw.to_ascii_lowercase();
    let mut candidates = choices.filter(|name| {
        let (a, b) = (raw.as_bytes(), name.as_bytes());
        let i = a.iter().zip(b).take_while(|(l, r)| l == r).count();
        match (&a[i..], &b[i..]) {
            ([], []) => true,
            ([_, rest @ ..], other) if rest == other => true,
            (other, [_, rest @ ..]) if rest == other => true,
            ([_, l @ ..], [_, r @ ..]) if l == r => true,
            ([x, y, l @ ..], [v, w, r @ ..]) => x == w && y == v && l == r,
            _ => false,
        }
    });
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

pub(super) fn explain_error(argv: &[&str], err: String) -> String {
    let name = match argv {
        ["help", name] => *name,
        [name, ..] => *name,
        [] => return err,
    };
    let exe = invocation();
    let Some(cmd) = COMMANDS.iter().find(|cmd| cmd.name == name) else {
        if [".pvf", ".npk"]
            .iter()
            .any(|ext| name.to_ascii_lowercase().ends_with(ext))
        {
            return format!(
                "封包路径前需要命令。先查看封包：\n  {exe} status {}",
                quote(name)
            );
        }
        if let Some(near) = correction(
            name,
            COMMANDS.iter().map(|cmd| cmd.name).chain(["mcp", "help"]),
        ) {
            if near == "help" {
                return format!("未知命令 {name:?}。查看命令列表：{exe} --help");
            }
            return format!("未知命令 {name:?}。你是不是想用 {near}？\n  {exe} {near} --help");
        }
        return format!(
            "未知命令 {name:?}。列出命令：{exe} --help\n只想查看封包？试试：{exe} status Script.pvf"
        );
    };
    let sample = match cmd.name {
        "read" | "cat" => "Script.pvf skill/swordman/hardattack.skl",
        "search" => "Script.pvf path hardattack --limit 5",
        "edit" => "Script.pvf etc/note.txt --old before --new after --dry-run",
        "resolve" => "Script.pvf swordman/hardattack.skl --from skill/swordmanskill.lst",
        "reference" => "overview",
        "media" => "Script.pvf --image-packs ./ImagePacks2 --search icon.img",
        "run" => "Script.pvf --jsonl",
        "roundtrip" => "Script.pvf new-copy.pvf",
        "diagnostics" => "report.jsonl",
        _ => "Script.pvf",
    };
    format!("{err}\n示例（替换为实际路径）：{exe} {name} {sample}\n详细参数：{exe} {name} --help")
}

pub(super) fn parse<'a>(argv: &[&'a str]) -> Result<Option<(&'static str, Args<'a>)>, String> {
    let (name, tail) = match argv {
        []
        | ["-h" | "--help" | "help"]
        | ["-h" | "--help", "--progress" | "--quiet"]
        | ["--progress" | "--quiet", "-h" | "--help"] => {
            root_help(show_guide(argv.iter().copied()));
            return Ok(None);
        }
        ["-V" | "--version"] => {
            println!("arad-forge {}", env!("CARGO_PKG_VERSION"));
            return Ok(None);
        }
        ["help", name] => (*name, &["--help"][..]),
        [name, tail @ ..] => (*name, tail),
    };
    let command = COMMANDS
        .iter()
        .find(|command| command.name == name)
        .ok_or_else(|| format!("未知命令 {name:?}。使用 arad-forge --help 查看命令。"))?;
    let mut args = Args {
        progress: Progress::default(),
        error_code: std::cell::Cell::new("command_failed"),
        printed_json: std::cell::Cell::new(false),
        pos: Vec::new(),
        options: HashMap::new(),
    };
    let mut tokens = tail.iter().copied().peekable();
    while let Some(token) = tokens.next() {
        if matches!(token, "-h" | "--help") {
            command.help(show_guide(argv.iter().copied()));
            return Ok(None);
        }
        if token == "--" {
            args.pos.extend(tokens);
            break;
        }
        if token == "-"
            || !token.starts_with('-')
            || (name == "search" && args.pos.len() == 2 && token.parse::<f64>().is_ok())
        {
            args.pos.push(token);
            continue;
        }
        let (key, inline) = token
            .split_once('=')
            .map_or((token, None), |(key, val)| (key, Some(val)));
        let key = if key == "-o" { "--output" } else { key };
        let (key, takes_value) = command
            .options()
            .find_map(|spec| {
                let mut parts = spec.split_ascii_whitespace();
                let prefix = parts.next()?;
                (prefix == key).then(|| {
                    (
                        prefix,
                        parts.next().is_some_and(|part| part.starts_with('<')),
                    )
                })
            })
            .ok_or_else(|| {
                if !show_guide(argv.iter().copied()) {
                    return format!(
                        "{name} 不支持参数 {key:?}。使用 arad-forge {name} --help 查看参数。"
                    );
                }
                let hint = correction(
                    key,
                    command
                        .options()
                        .filter_map(|s| s.split_ascii_whitespace().next()),
                )
                .map(|opt| format!("你是不是想用 {opt}？"))
                .unwrap_or_default();
                format!("{name} 不支持参数 {key:?}。{hint}")
            })?;
        if key != "--section" && args.flag(key) {
            return Err(format!("参数 {key} 重复"));
        }
        let entry = args.options.entry(key).or_default();
        if takes_value {
            let value = inline
                .or_else(|| tokens.next_if(|t| *t == "-" || !t.starts_with('-')))
                .ok_or_else(|| format!("{key} 缺少参数值。以 - 开头的值请使用 {key}=值。"))?;
            entry.push(value);
        } else if inline.is_some() {
            return Err(format!("{key} 不接收参数值"));
        }
    }
    if !command.count.contains(&args.pos.len()) {
        if !show_guide(argv.iter().copied()) {
            return Err(format!(
                "用法: arad-forge {} {} [选项]。使用 --help 查看详细参数。",
                command.name, command.positionals
            ));
        }
        let reason = match (name, args.pos.len()) {
            (_, n) if n > *command.count.end() => {
                "位置参数过多。带空格的路径或搜索词请用引号包住。"
            }
            ("read" | "cat", 1) => {
                "缺少封包内条目。先用 ls 或 search 查到完整路径，再接在封包名后。"
            }
            ("search", 1 | 2) => "封包名后需要搜索类型和关键词。搜路径用 path，搜显示名用 name。",
            _ => "缺少必填参数。",
        };
        return Err(format!(
            "{reason}用法: arad-forge {} {} [选项]。",
            command.name, command.positionals
        ));
    }
    if args.flag("--tokens") && (args.flag("--compat") || args.flag("--section")) {
        return Err("--tokens 不能与 --compat 或 --section 同用".into());
    }
    args.encoding()?;
    let setting = match (args.flag("--progress"), args.flag("--quiet")) {
        (true, true) => return Err("--progress 与 --quiet 不能同时指定".into()),
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    };
    let mode = if name == "run"
        || args.value("--plan") == Some("-")
        || args.value("--from-file") == Some("-")
    {
        Mode::Stdin
    } else if args.flag("--json") {
        Mode::Json
    } else {
        Mode::Command
    };
    args.progress = Progress::new(command.name, mode, setting);
    Ok(Some((command.name, args)))
}
