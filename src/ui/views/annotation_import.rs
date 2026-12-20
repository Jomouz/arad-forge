// SPDX-License-Identifier: GPL-3.0-only
//! Preview a parsed snapshot; confirmation must never reread a file changed on disk.
use crate::{
    core::catalog::{AnnotationProfile, ImportSummary},
    ui::shell::AradForgeApp,
};
use cpui::Ui;
use std::{collections::BTreeMap, path::Path};

const MODAL: &str = "preview-annotations";

pub(crate) struct Preview {
    before: AnnotationProfile,
    after: AnnotationProfile,
    summary: ImportSummary,
    replace: bool,
    changed: bool,
    rows: Vec<String>,
}

fn changes<K: Ord, V: Eq>(label: &str, before: &BTreeMap<K, V>, after: &BTreeMap<K, V>) -> String {
    let removed = before.keys().filter(|k| !after.contains_key(k)).count();
    let added = after.keys().filter(|k| !before.contains_key(k)).count();
    let updated = before
        .iter()
        .filter(|(k, v)| after.get(k).is_some_and(|other| other != *v))
        .count();
    format!("{label}　新增 {added} · 更新 {updated} · 移除 {removed}")
}

fn rules(p: &AnnotationProfile) -> BTreeMap<(&str, &str, Option<&str>), &str> {
    p.tag_bookmarks
        .iter()
        .map(|v| (v.key(), v.comment.as_str()))
        .collect()
}

impl Preview {
    fn load(path: &Path, before: &AnnotationProfile, replace: bool) -> Result<Self, String> {
        let input = std::fs::read_to_string(path).map_err(|e| format!("读取 JSON 失败：{e}"))?;
        let (after, summary) = before.imported_json(&input, replace)?;
        let mut rows = vec![
            changes("书签", &rules(before), &rules(&after)),
            changes("目录备注", &before.dir_notes, &after.dir_notes),
            changes("文件备注", &before.file_notes, &after.file_notes),
        ];
        if before.left.pinned_paths != after.left.pinned_paths {
            rows.push(format!(
                "置顶列表变更 · {} → {} 项",
                before.left.pinned_paths.len(),
                after.left.pinned_paths.len()
            ));
        }
        if before.left != after.left || before.right != after.right {
            let area = match (before.left != after.left, before.right != after.right) {
                (true, true) => "资源栏、编辑器与检查器",
                (true, false) => "资源栏",
                _ => "编辑器与检查器",
            };
            rows.push(format!("同步显示设置 · {area}"));
        }
        Ok(Self {
            before: before.clone(),
            changed: before != &after,
            after,
            replace,
            rows,
            summary,
        })
    }
}

impl AradForgeApp {
    pub(crate) fn preview_import(&mut self, ui: &mut Ui<'_>, path: &Path, replace: bool) {
        let window = self.dialogs.window(ui.window());
        match Preview::load(path, &self.session.annotations, replace) {
            Ok(preview) => {
                window.preview = Some(Box::new(preview));
                ui.open_dialog(MODAL);
            }
            Err(e) => {
                ui.toast(format!("导入 JSON 失败：{e}"));
            }
        }
    }
    pub(crate) fn render_import_preview(&mut self, ui: &mut Ui<'_>) {
        let window = self.dialogs.window(ui.window());
        let Some(p) = window.preview.as_ref() else {
            return;
        };
        let (cancel, apply) = ui
            .dialog(MODAL)
            .title(if p.replace {
                "覆盖导入预览"
            } else {
                "合并导入预览"
            })
            .children(|ui| {
                ui.column().w_fill().gap(10).children(|ui| {
                    for row in &p.rows {
                        ui.text(row).w_fill();
                    }
                    ui.text(if p.replace {
                        "将替换导入文件中包含的非空类别。未列出的旧条目可能被移除。"
                    } else {
                        "同名同范围的记录以导入内容为准，其余记录保留。"
                    })
                    .text_sm()
                    .muted()
                    .w_fill();
                    ui.row().w_fill().justify_end().gap(8).children(|ui| {
                        let cancel = ui.button("取消").outline().clicked();
                        let button = ui
                            .button(if p.replace {
                                "确认覆盖"
                            } else {
                                "确认合并"
                            })
                            .disabled(!p.changed);
                        let apply = if p.replace {
                            button.danger().clicked()
                        } else {
                            button.primary().clicked()
                        };
                        (cancel, apply)
                    })
                })
            })
            .unwrap_or_default();
        if apply || cancel || ui.dialog_dismissed(MODAL) {
            let p = window.preview.take().unwrap();
            ui.close_dialog(MODAL);
            if !apply {
                return;
            }
            if p.before != self.session.annotations {
                ui.toast("预览后本地设置已变化，请重新导入");
                return;
            }
            let result = self
                .session
                .install_annotations(p.after, p.summary, p.replace);
            self.diagnostics
                .outcome("annotations.import", result.is_ok(), []);
            match result {
                Ok((msg, doc)) => {
                    self.tag_filter_cache = None;
                    self.sync_convenience_to_ui();
                    self.sync_editor_document(doc);
                    ui.toast(msg);
                }
                Err(e) => {
                    ui.toast(format!("导入 JSON 失败：{e}"));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_settings_preserve_other_preferences_and_pins_in_both_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("notes.json");
        std::fs::write(&path, r#"{"convenience":{"right":{"word_wrap":false}}}"#).unwrap();
        let mut local = AnnotationProfile::default();
        local.left.show_dir_counts = false;
        local.left.pinned_paths.push("keep.str".into());
        local.right.show_minimap = false;
        for replace in [false, true] {
            let preview = Preview::load(&path, &local, replace).unwrap();
            assert_eq!(preview.after.left, local.left);
            assert!(!preview.after.right.show_minimap);
            assert!(!preview.after.right.word_wrap);
        }
    }

    #[test]
    fn explicit_empty_pins_only_clear_on_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("notes.json");
        std::fs::write(&path, r#"{"convenience":{"left":{"pinned_paths":[]}}}"#).unwrap();
        let mut local = AnnotationProfile::default();
        local.left.pinned_paths.push("keep.str".into());
        assert_eq!(Preview::load(&path, &local, false).unwrap().after, local);
        assert!(
            Preview::load(&path, &local, true)
                .unwrap()
                .after
                .left
                .pinned_paths
                .is_empty()
        );
    }
}
