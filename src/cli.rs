// SPDX-License-Identifier: GPL-3.0-only
//! Headless archive inspection, editing, verification and benchmarking commands.

use std::path::Path;
use std::time::Instant;

use arad_forge::core::archive::classic::compiler::{decompile_compat, verify_compat_roundtrip};
use arad_forge::core::archive::{DecompileMode, Rendered, SearchKind, SearchRequest, Source};
use arad_forge::core::catalog::{AnnotationProfile, ArchiveTagIndex, TagStore};
use arad_forge::core::text::{JsonValue, hex_line, hex_row_count, to_json_compact};
use arad_forge::service::diagnostics::Diagnostics;

mod args;
mod guide;
mod media;
mod workspace;

use args::Args;

pub fn run(argv: &[&str]) -> Result<(), String> {
    let emit_error = |err: &str, code: &str| {
        println!(
            "{}",
            to_json_compact(&JsonValue::obj(vec![
                ("ok", JsonValue::Bool(false)),
                ("error_code", JsonValue::String(code.into())),
                ("error", JsonValue::String(err.to_owned()))
            ]))
        );
    };
    let Some((command, mut args)) = args::parse(argv).map_err(|err| {
        if argv
            .iter()
            .take_while(|arg| **arg != "--")
            .any(|arg| *arg == "--json")
        {
            emit_error(&err, "invalid_arguments");
        }
        if arad_forge::service::cli_progress::show_guide(argv.iter().copied()) {
            args::explain_error(argv, err)
        } else {
            err
        }
    })?
    else {
        return Ok(());
    };
    let result = dispatch(command, &args).inspect(|()| guide::completed(command, &args));
    if let Err(err) = &result
        && args.flag("--json")
        && !args.printed_json.get()
    {
        emit_error(err, args.error_code.get());
    }
    let result = result.map_err(|err| {
        if args.progress.enabled() {
            guide::failure(command, &args, err)
        } else {
            err
        }
    });
    args.progress.finish(if result.is_ok() {
        "完成"
    } else if args.error_code.get() == "cancelled" {
        "已取消"
    } else {
        "失败"
    });
    result
}

fn dispatch(command: &str, args: &Args<'_>) -> Result<(), String> {
    if command == "diagnostics" {
        return export_diagnostics(args);
    }
    let diagnostics = Diagnostics::production();
    diagnostics.install_panic_hook();
    diagnostics.started("cli");
    let result = match command {
        "info" => cmd_info(args),
        "media" => media::run(args),
        "ls" => cmd_ls(args),
        "cat" => cmd_cat(args),
        "roundtrip" => cmd_roundtrip(args),
        "recompile" => cmd_recompile(args),
        "verify" => cmd_verify(args),
        "bench" => cmd_bench(args),
        "tags" => cmd_tags(args),
        "textcheck" => cmd_textcheck(args),
        _ => workspace::run(command, args),
    };
    diagnostics.finished(result.is_ok());
    result
}

fn export_diagnostics(args: &Args<'_>) -> Result<(), String> {
    args.progress.phase("正在导出诊断日志");
    let status = Diagnostics::export_saved(Path::new(args.pos[0])).map_err(|e| e.to_string())?;
    args.progress
        .note(format_args!("已导出 {} 条记录", status.records));
    if status.has_gaps {
        eprintln!("诊断报告已导出，部分记录可能缺失。详情见报告首行。");
    } else if status.records == 0 {
        eprintln!("诊断报告已导出，当前没有可用的运行记录。");
    }
    Ok(())
}

fn open_cli_source(args: &Args<'_>) -> Result<(Source, f64), String> {
    open_path(args, args.pos[0])
}

fn open_path(args: &Args<'_>, path: &str) -> Result<(Source, f64), String> {
    args.progress.phase("正在打开封包");
    let t0 = Instant::now();
    let src = Source::open(Path::new(path), args.encoding()?)
        .inspect_err(|_| args.error_code.set("open_failed"))?;
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    args.progress.note(format_args!(
        "{} · {} 个条目 · {} · 打开 {elapsed_ms:.0} ms",
        src.kind_label(),
        src.file_count(),
        if src.can_edit() {
            "可编辑"
        } else {
            "只读"
        }
    ));
    Ok((src, elapsed_ms))
}

fn cmd_info(args: &Args<'_>) -> Result<(), String> {
    let (src, elapsed_ms) = open_cli_source(args)?;
    if args.flag("--json") {
        let payload = JsonValue::obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("format", JsonValue::String(src.kind_label().to_owned())),
            ("dialect", JsonValue::String(src.dialect().to_owned())),
            ("can_edit", JsonValue::Bool(src.can_edit())),
            ("file_count", JsonValue::Number(src.file_count() as f64)),
            ("open_ms", JsonValue::Number(elapsed_ms)),
            (
                "details",
                JsonValue::Object(
                    src.source_info()
                        .into_iter()
                        .map(|(k, v)| (k, JsonValue::String(v)))
                        .collect(),
                ),
            ),
        ]);
        println!("{}", to_json_compact(&payload));
        return Ok(());
    }
    println!("格式: {}", src.kind_label());
    println!("方言: {}", src.dialect());
    println!("文件数: {}", src.file_count());
    println!("打开耗时: {elapsed_ms:.0} ms");
    for (k, v) in src.source_info() {
        println!("  {k}: {v}");
    }
    Ok(())
}

fn cmd_ls(args: &Args<'_>) -> Result<(), String> {
    let limit = args.pos_number(2, 50)?;
    let (src, _) = open_cli_source(args)?;
    if limit == 0 {
        args.progress
            .note("条数设为了 0。去掉最后的 0，默认显示前 50 条。");
        return Ok(());
    }
    let pos = &args.pos;
    let prefix = pos
        .get(1)
        .map(|s| {
            let trailing_slash = s.trim_end().ends_with(['/', '\\']);
            let mut norm = arad_forge::core::catalog::normalize_rel_path(s);
            if trailing_slash && !norm.is_empty() {
                norm.push('/');
            }
            norm
        })
        .unwrap_or_default();
    args.progress.phase("正在筛选路径");
    let mut paths = src.paths();
    if !prefix.is_empty() {
        paths.retain(|path| path.starts_with(&prefix));
    }
    // Order only the requested page, not every entry in a large archive.
    let more = paths.len() > limit;
    if more {
        paths.select_nth_unstable(limit);
        paths.truncate(limit);
    }
    paths.sort_unstable();
    for p in &paths {
        println!("{p}");
    }
    if let Some(path) = paths.first() {
        args.progress
            .note(format_args!("列出 {} 条路径", paths.len()));
        guide::first_entry(args, path, matches!(src, Source::Npk(_)));
        if more {
            args.progress
                .note("还有更多路径。缩小前缀范围，或用 search 按路径关键词分页查找。");
        }
    } else if prefix.is_empty() {
        args.progress.note("封包中没有可列出的路径。");
    } else {
        args.progress
            .note("没有匹配的路径。ls 只匹配路径开头；请去掉前缀，或用 search 按路径片段搜索。");
    }
    Ok(())
}

fn cmd_cat(args: &Args<'_>) -> Result<(), String> {
    let compat = args.flag("--compat");
    let raw_links = args.flag("--raw-links");
    let inner = arad_forge::core::catalog::normalize_rel_path(args.pos[1]);

    let (src, _) = open_cli_source(args)?;
    args.progress.phase("正在读取并渲染条目");
    let expected = src
        .entry_size(&inner)
        .ok_or_else(|| format!("条目不存在: {inner}"))?;
    let data = src.read_file(&inner);
    if data.len() != expected {
        return Err(format!(
            "条目读取不完整: {inner}（{} / {expected} 字节）",
            data.len()
        ));
    }
    let mode = if args.flag("--tokens") {
        if !matches!(src, Source::Nkpi(_) | Source::Protected(_)) {
            return Err("--tokens 仅适用于 NKPI / 分段保护型 PVF 封包".into());
        }
        DecompileMode::NkpiTokens
    } else if compat {
        DecompileMode::Compatible
    } else {
        DecompileMode::Structured
    };
    match src.render_bytes(&inner, &data, mode, !raw_links) {
        Rendered::Script { text, notes } => {
            print!("{text}");
            if !notes.is_empty() {
                eprintln!("[节注释 {} 条]", notes.len());
            }
        }
        Rendered::Text {
            text,
            lossless,
            note,
        } => {
            print!("{text}");
            match note {
                Some(n) => eprintln!("[文本] lossless={lossless} · {n}"),
                None => eprintln!("[文本] lossless={lossless}"),
            }
        }
        Rendered::Hex => {
            let rows = hex_row_count(data.len()).min(64);
            for r in 0..rows {
                println!("{}", hex_line(&data, r, 0));
            }
        }
        Rendered::TooLarge(msg) => return Err(format!("{inner}: {msg}")),
        Rendered::Empty => eprintln!("(空文件: {inner})"),
    }
    Ok(())
}

fn cmd_roundtrip(args: &Args<'_>) -> Result<(), String> {
    let (mut src, open_ms) = open_cli_source(args)?;
    if !matches!(src, Source::Classic(_)) {
        return Err("roundtrip 仅支持经典 PVF".into());
    }

    args.progress.phase("正在写入临时副本、重开并逐条比对");
    let start = Instant::now();
    // The verified writer holds the temporary path through comparison and
    // publishes without replacing a destination created during verification.
    src.save_verified_new(Path::new(args.pos[1]), &[])?;
    println!(
        "roundtrip 完成: files={}, open={open_ms:.0}ms, save+verify={}ms, mismatches=0",
        src.file_count(),
        start.elapsed().as_millis(),
    );
    Ok(())
}

fn cmd_recompile(args: &Args<'_>) -> Result<(), String> {
    let (src, _) = open_cli_source(args)?;
    let limit = args.pos_number(1, 3000)?;
    let Source::Classic(mut pack) = src else {
        return Err("recompile 仅支持经典 PVF".into());
    };

    args.progress.phase("正在抽样反编译并回编脚本");
    let mut tested = 0usize;
    let mut exact = 0usize;
    let mut compile_errs = 0usize;
    let mut mismatch_samples = 0usize;

    for i in 0..pack.files.len() {
        if tested >= limit {
            break;
        }
        if !pack.is_file_script(i) {
            continue;
        }
        let orig_bytes = pack.file_data(i).into_owned();
        let file_name = pack.files[i].normalized_key();
        let text = decompile_compat(
            &pack.strtable,
            &pack.strview,
            &orig_bytes,
            orig_bytes.len(),
            false,
        );
        tested += 1;
        match verify_compat_roundtrip(&mut pack.strtable, &orig_bytes, &text) {
            Ok(()) => exact += 1,
            Err(errs) => {
                compile_errs += 1;
                if mismatch_samples < 5 {
                    mismatch_samples += 1;
                    eprintln!(
                        "  [err]  {file_name}: {} errs, first={:?}",
                        errs.len(),
                        errs.first()
                    );
                }
            }
        }
    }

    let pct = if tested > 0 {
        (exact as f64) * 100.0 / (tested as f64)
    } else {
        0.0
    };
    println!(
        "recompile 完成: tested={tested}, exact={exact} ({pct:.2}%), compile_errs={compile_errs}"
    );
    if exact != tested || compile_errs != 0 {
        return Err(format!("重编译发现 {} 个文件不一致", tested - exact));
    }
    Ok(())
}

fn cmd_verify(args: &Args<'_>) -> Result<(), String> {
    let (src, _) = open_cli_source(args)?;
    args.progress.phase("正在校验封包完整性");
    let report = src.verify();
    if args.flag("--json") {
        args.printed_json.set(true);
        let mut fields = vec![
            (
                "ok",
                JsonValue::Bool(report.supported && report.bad_count == 0),
            ),
            ("supported", JsonValue::Bool(report.supported)),
            ("ok_count", JsonValue::Number(report.ok_count as f64)),
            ("bad_count", JsonValue::Number(report.bad_count as f64)),
            ("elapsed_ms", JsonValue::Number(report.elapsed_ms)),
            ("summary", JsonValue::String(report.summary)),
        ];
        if !report.supported || report.bad_count > 0 {
            fields.push((
                "error_code",
                JsonValue::String(
                    if report.supported {
                        "verify_failed"
                    } else {
                        "unsupported"
                    }
                    .into(),
                ),
            ));
        }
        let payload = JsonValue::obj(fields);
        println!("{}", to_json_compact(&payload));
    } else {
        println!("{}", report.summary);
    }
    if !report.supported {
        return Err("当前格式未执行全量校验".into());
    }
    if report.bad_count > 0 {
        return Err(format!("校验发现 {} 处异常", report.bad_count));
    }
    Ok(())
}

fn cmd_bench(args: &Args<'_>) -> Result<(), String> {
    let (src, open_ms) = open_cli_source(args)?;
    let pvf = args.pos[0];
    let ot = src.open_timings();

    args.progress.phase("正在构建目录索引");
    let t_tree = Instant::now();
    let tree = src.tree_index();
    let tree_ms = t_tree.elapsed().as_secs_f64() * 1000.0;

    args.progress.phase("正在校验封包完整性");
    let verify_rep = src.verify();
    args.progress.phase("正在测量全量反编译");
    let (dec_files, dec_bytes, dec_ms) = src.bench_decompile_all();
    args.progress.phase("正在测量字符串搜索");
    let search_res = src.search(&SearchRequest {
        kind: SearchKind::String,
        keyword: "swordman".into(),
        start_match: false,
        use_like: false,
        max: 200,
    });

    println!("=== BENCH {pvf} ===");
    println!(
        "  格式: {} | 文件数: {} | 目录数: {}",
        src.kind_label(),
        src.file_count(),
        tree.dir_count()
    );
    println!(
        "  打开总耗时: {open_ms:.1} ms (header={:.1}ms, tree={:.1}ms, names={:.1}ms, index/blocks={:.1}ms)",
        ot.header_ms, ot.tree_ms, ot.names_ms, ot.index_ms
    );
    if matches!(src, Source::Classic(_)) {
        println!(
            "  经典 PVF 表加载: encoding={:.1}ms, strings={:.1}ms, links={:.1}ms, lists={:.1}ms, comments={:.1}ms",
            ot.encoding_ms, ot.strings_ms, ot.links_ms, ot.lists_ms, ot.comments_ms
        );
    } else if matches!(src, Source::Legacy(_)) {
        println!(
            "  旧版 PVF 编码探测: encoding={:.1}ms, comments={:.1}ms（名称与路径索引计入 tree）",
            ot.encoding_ms, ot.comments_ms
        );
    }
    println!("  TreeIndex::build: {tree_ms:.1} ms");
    println!("  全量校验: {}", verify_rep.summary);
    println!(
        "  全量并行反编译: {dec_files} 文件, {:.2} MiB, {dec_ms:.1} ms ({:.1} MiB/s)",
        dec_bytes as f64 / 1_048_576.0,
        if dec_ms > 0.0 {
            (dec_bytes as f64 / 1_048_576.0) / (dec_ms / 1000.0)
        } else {
            0.0
        }
    );
    println!(
        "  字符串搜索 'swordman': hits={} (matched_str={}), {} ms",
        search_res.hits.len(),
        search_res.matched_strings,
        search_res.elapsed_ms
    );
    Ok(())
}

fn cmd_tags(args: &Args<'_>) -> Result<(), String> {
    let (src, _) = open_cli_source(args)?;
    let pos = &args.pos;
    let inner = pos
        .get(1)
        .map(|path| arad_forge::core::catalog::normalize_rel_path(path));
    if let Some(key) = &inner
        && src.entry_size(key).is_none()
    {
        return Err(format!("条目不存在: {key}"));
    }
    let mut store = TagStore::load();
    let profile = AnnotationProfile::load_default(&store.export_user_rules());
    store.sync_user_rules(&profile.tag_bookmarks);

    if let Some(key) = inner {
        let version_key = src.version_key();
        let tags = src.tags_in_file(&key);
        let dominant_ft = store.vote_file_type(&tags);
        let idx = match &src {
            Source::Nkpi(_) | Source::Protected(_) | Source::Npk(_) => None,
            Source::Classic(_) | Source::Legacy(_) => Some(ArchiveTagIndex::build(&src)),
        };
        let resolved = store.resolve_for_file_with(&key, &version_key, &tags, |tag| {
            idx.as_ref()
                .map(|i| i.native_comments_for(Some(&key), tag))
                .unwrap_or_default()
        });
        println!(
            "文件: {key} | 标签数: {} | FileType 投票: {:?} | version_key={version_key}",
            resolved.len(),
            dominant_ft,
        );
        for r in resolved {
            let primary = r.primary_comment().unwrap_or("(无注释)");
            if r.native_comments.is_empty() {
                println!("  {:<28} {}", r.tag, primary);
            } else {
                let native: Vec<&str> = r.native_comments.iter().map(|c| c.text.as_str()).collect();
                println!("  {:<28} {} | 原生: {}", r.tag, primary, native.join(" ; "));
            }
        }
        return Ok(());
    }

    args.progress.phase("正在建立标签索引");
    let t0 = Instant::now();
    let idx = ArchiveTagIndex::build(&src);
    let harvest_ms = t0.elapsed().as_secs_f64() * 1000.0;

    {
        let covered = idx
            .present_tags
            .iter()
            .filter(|t| store.has_library_entry(t))
            .count();
        let pct = if idx.present_tags.is_empty() {
            0.0
        } else {
            (covered as f64) * 100.0 / (idx.present_tags.len() as f64)
        };
        println!("version_key: {}", idx.version_key);
        println!(
            "标签字典: present_tags={}, 注释库覆盖={covered} ({pct:.1}%), 原生注释标签数={}, 耗时={harvest_ms:.1} ms",
            idx.present_tags.len(),
            idx.native_comments.len()
        );
        for (tag, cmts) in idx.native_comments.iter().take(15) {
            if let Some(first) = cmts.first() {
                println!(
                    "  [{tag}] [{}] {} (x{})",
                    first.lang, first.text, first.count
                );
            }
        }
    }
    Ok(())
}

fn cmd_textcheck(args: &Args<'_>) -> Result<(), String> {
    let (src, _) = open_cli_source(args)?;
    if !matches!(src, Source::Classic(_) | Source::Legacy(_)) {
        return Err("textcheck 仅适用于经典纯文本 / 日服旧版 PVF".into());
    }
    args.progress.phase("正在检查纯文本编码往返");
    let rep = src.verify_text_roundtrip()?;
    println!(
        "textcheck 完成: files={}, roundtrip_fail={}, mixed_files={}, escaped_files={}, escaped_bytes={}, ms={:.1}",
        rep.total_files,
        rep.fail_count,
        rep.mixed_count,
        rep.escaped_files,
        rep.escaped_bytes,
        rep.elapsed_ms
    );
    for (p, sz) in &rep.sample_fails {
        println!("  FAIL: {p} ({sz} B)");
    }
    if rep.fail_count > 0 {
        return Err(format!(
            "textcheck 发现 {} 个文件往返不一致",
            rep.fail_count
        ));
    }
    Ok(())
}
