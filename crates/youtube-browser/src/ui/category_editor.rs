//! 区分（大/中/小）を手で直すエディタ。別ウインドウで開く。

use std::collections::HashSet;

use eframe::egui::{self, RichText};

use crate::channel_sort;
use crate::model::ChannelSummary;
use crate::ui::thumbnails::ThumbnailCache;

/// (チャンネル ID, 区分) の並び。
pub type Changes = Vec<(String, String)>;

#[derive(Default)]
pub struct CategoryEditor {
    pub open: bool,
    /// None は「すべて」、Some("") は「未分類」。
    selected: Option<String>,
    search: String,
    checked: HashSet<String>,
    dest: [String; 3],
    new_name: String,
    /// 直前の操作の前の区分。
    undo: Changes,
}

impl CategoryEditor {
    /// ほかの方法で区分が変わったら、古い「元に戻す」は捨てる。
    pub fn forget_undo(&mut self) {
        self.undo.clear();
    }

    pub fn show(&mut self, thumbs: &mut ThumbnailCache, ctx: &egui::Context, channels: &[ChannelSummary], busy: bool) -> Changes {
        if !self.open {
            return Vec::new();
        }
        let id = egui::ViewportId::from_hash_of("category_editor");
        let builder = egui::ViewportBuilder::default()
            .with_title("分類エディタ")
            .with_inner_size([860.0, 620.0])
            .with_min_inner_size([620.0, 400.0]);
        ctx.show_viewport_immediate(id, builder, |ui, _class| {
            if ui.input(|i| i.viewport().close_requested()) {
                self.open = false;
            }
            self.ui(ui, thumbs, channels, busy)
        })
    }

    fn ui(&mut self, ui: &mut egui::Ui, thumbs: &mut ThumbnailCache, channels: &[ChannelSummary], busy: bool) -> Changes {
        // AI が区分を書き換えている間は触らない。古い「元に戻す」も捨てる。
        if busy {
            self.undo.clear();
        }
        let rows = channel_sort::flatten(&channel_sort::tree(
            channels.iter().map(|c| (c.category.as_str(), ())),
        ));
        // 選んでいた区分が無くなったら「すべて」に戻す。
        if let Some(sel) = &self.selected
            && !sel.is_empty()
            && !rows.iter().any(|r| &r.2 == sel)
        {
            self.selected = None;
        }
        let needle = self.search.trim().to_lowercase();
        let visible: Vec<&ChannelSummary> = channels
            .iter()
            .filter(|c| self.selected.as_deref().is_none_or(|s| channel_sort::matches(&c.category, s)))
            .filter(|c| needle.is_empty() || c.title.to_lowercase().contains(&needle))
            .collect();
        let mut moved: Changes = Vec::new();

        egui::Panel::left("cat_editor_tree")
            .resizable(true)
            .default_size(260.0)
            .min_size(180.0)
            .show(ui, |ui| self.tree_pane(ui, channels, &rows, &visible, busy, &mut moved));

        egui::Panel::bottom("cat_editor_move").show(ui, |ui| {
            self.move_bar(ui, channels, &rows, &visible, busy, &mut moved)
        });

        egui::CentralPanel::default().show(ui, |ui| self.channel_pane(ui, thumbs, &visible));

        if moved.is_empty() {
            return moved;
        }
        self.record(channels, &moved);
        moved
    }

    /// 元に戻せるよう、変わる前の区分を残す。
    fn record(&mut self, channels: &[ChannelSummary], changes: &Changes) {
        let ids: HashSet<&str> = changes.iter().map(|c| c.0.as_str()).collect();
        self.undo = channels
            .iter()
            .filter(|c| ids.contains(c.channel_id.as_str()))
            .map(|c| (c.channel_id.clone(), c.category.clone()))
            .collect();
    }

    /// 表示中でチェックの付いたもの。隠れているチェックは動かさない。
    fn chosen(&self, visible: &[&ChannelSummary]) -> Vec<String> {
        visible
            .iter()
            .filter(|c| self.checked.contains(&c.channel_id))
            .map(|c| c.channel_id.clone())
            .collect()
    }

    /// ドラッグしたものを落とした先へ移す。チェック済みをドラッグしたら、まとめて移す。
    fn drop_on(
        &self,
        resp: &egui::Response,
        dest: &str,
        visible: &[&ChannelSummary],
        busy: bool,
        moved: &mut Changes,
    ) {
        if busy {
            return;
        }
        if resp.dnd_hover_payload::<String>().is_some() {
            resp.ctx.layer_painter(resp.layer_id).rect_stroke(
                resp.rect,
                3.0,
                resp.ctx.global_style().visuals.selection.stroke,
                egui::StrokeKind::Outside,
            );
        }
        if let Some(id) = resp.dnd_release_payload::<String>() {
            let ids = if self.checked.contains(id.as_str()) {
                self.chosen(visible)
            } else {
                vec![id.as_str().to_string()]
            };
            moved.extend(ids.into_iter().map(|i| (i, dest.to_string())));
        }
    }

    fn tree_pane(
        &mut self,
        ui: &mut egui::Ui,
        channels: &[ChannelSummary],
        rows: &[(usize, String, String, usize)],
        visible: &[&ChannelSummary],
        busy: bool,
        moved: &mut Changes,
    ) {
        ui.label(RichText::new("区分").strong());
        ui.label(RichText::new("チャンネルをドラッグして落とすと移せます。").weak().size(11.0));
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if ui
                .selectable_label(self.selected.is_none(), format!("すべて ({})", channels.len()))
                .clicked()
            {
                self.selected = None;
            }
            let uncategorized = channels.iter().filter(|c| c.category.trim().is_empty()).count();
            let resp = ui.selectable_label(
                self.selected.as_deref() == Some(""),
                format!("未分類 ({uncategorized})"),
            );
            self.drop_on(&resp, "", visible, busy, moved);
            if resp.clicked() {
                self.selected = Some(String::new());
            }
            for (depth, name, path, count) in rows {
                ui.horizontal(|ui| {
                    ui.add_space(*depth as f32 * 16.0);
                    let resp = ui.selectable_label(
                        self.selected.as_deref() == Some(path),
                        format!("📁 {name} ({count})"),
                    );
                    self.drop_on(&resp, path, visible, busy, moved);
                    if resp.clicked() {
                        self.selected = Some(path.clone());
                        self.new_name = path.clone();
                    }
                });
            }
        });
    }

    fn channel_pane(&mut self, ui: &mut egui::Ui, thumbs: &mut ThumbnailCache, visible: &[&ChannelSummary]) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("チャンネル名で絞込...")
                    .desired_width(220.0),
            );
            if ui.button("表示中をすべて選ぶ").clicked() {
                self.checked.extend(visible.iter().map(|c| c.channel_id.clone()));
            }
            if ui.button("選択を解除").clicked() {
                self.checked.clear();
            }
        });
        ui.separator();
        let height = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, height, visible.len(), |ui, range| {
            for ch in &visible[range] {
                ui.horizontal(|ui| {
                    let mut on = self.checked.contains(&ch.channel_id);
                    if ui.checkbox(&mut on, "").changed() {
                        if on {
                            self.checked.insert(ch.channel_id.clone());
                        } else {
                            self.checked.remove(&ch.channel_id);
                        }
                    }
                    thumbs.avatar(ui, &ch.avatar_url, height);
                    ui.dnd_drag_source(
                        egui::Id::new(("cat_drag", &ch.channel_id)),
                        ch.channel_id.clone(),
                        |ui| ui.label(&ch.title),
                    );
                    let category = ch.category.trim();
                    ui.label(
                        RichText::new(if category.is_empty() { "未分類" } else { category })
                            .weak()
                            .size(11.0),
                    );
                });
            }
        });
    }

    fn move_bar(
        &mut self,
        ui: &mut egui::Ui,
        channels: &[ChannelSummary],
        rows: &[(usize, String, String, usize)],
        visible: &[&ChannelSummary],
        busy: bool,
        moved: &mut Changes,
    ) {
        ui.add_space(4.0);
        if busy {
            ui.label("分類の実行中は変更できません。");
        }
        let chosen = self.chosen(visible);
        ui.add_enabled_ui(!busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("移動先:");
                for (part, hint) in self.dest.iter_mut().zip(["大分類", "中分類", "小分類"]) {
                    ui.add(egui::TextEdit::singleline(part).hint_text(hint).desired_width(110.0));
                }
                egui::ComboBox::from_id_salt("cat_editor_dest")
                    .selected_text("既存から選ぶ")
                    .show_ui(ui, |ui| {
                        for (depth, name, path, _) in rows {
                            let label = format!("{}{name}", "　".repeat(*depth));
                            if ui.selectable_label(false, label).clicked() {
                                let mut parts = path.split('/');
                                for d in &mut self.dest {
                                    *d = parts.next().unwrap_or("").to_string();
                                }
                            }
                        }
                    });
                let dest = channel_sort::join(self.dest.iter().map(String::as_str));
                let can = !chosen.is_empty() && !dest.is_empty();
                if ui
                    .add_enabled(can, egui::Button::new(format!("選んだ {} 件を移動", chosen.len())))
                    .clicked()
                {
                    moved.extend(chosen.iter().map(|i| (i.clone(), dest.clone())));
                }
                if ui.add_enabled(!chosen.is_empty(), egui::Button::new("未分類にする")).clicked() {
                    moved.extend(chosen.iter().map(|i| (i.clone(), String::new())));
                }
            });
            ui.horizontal_wrapped(|ui| {
                if let Some(from) = self.selected.clone().filter(|s| !s.is_empty()) {
                    ui.label(format!("「{from}」の名前を変更:"));
                    ui.add(egui::TextEdit::singleline(&mut self.new_name).desired_width(200.0));
                    let to = channel_sort::normalize(&self.new_name);
                    let fits = channel_sort::rename_fits(channels, &from, &to);
                    if !fits {
                        ui.label("4段以上になるため、この名前にはできません。");
                    }
                    if ui
                        .add_enabled(fits && !to.is_empty() && to != from, egui::Button::new("変更"))
                        .on_hover_text("下の区分も一緒に移ります。同じ名前があれば、まとまります。")
                        .clicked()
                    {
                        moved.extend(channel_sort::rename(channels, &from, &to));
                        self.selected = Some(to);
                    }
                }
                if ui.add_enabled(!self.undo.is_empty(), egui::Button::new("↶ 元に戻す")).clicked() {
                    moved.extend(self.undo.iter().cloned());
                }
            });
        });
        ui.add_space(4.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(id: &str, category: &str) -> ChannelSummary {
        ChannelSummary {
            channel_id: id.into(),
            title: id.into(),
            category: category.into(),
            ..Default::default()
        }
    }

    #[test]
    fn record_keeps_the_previous_categories() {
        let channels = [channel("a", "ゲーム"), channel("b", "音楽")];
        let mut editor = CategoryEditor::default();
        editor.record(&channels, &vec![("a".into(), "料理".into())]);
        assert_eq!(editor.undo, vec![("a".to_string(), "ゲーム".to_string())]);
    }

    #[test]
    fn undo_is_forgotten_after_an_outside_change() {
        let mut editor = CategoryEditor::default();
        editor.record(&[channel("a", "ゲーム")], &vec![("a".into(), "料理".into())]);
        editor.forget_undo();
        assert!(editor.undo.is_empty());
    }

    #[test]
    fn hidden_checks_are_not_moved() {
        let channels = [channel("a", ""), channel("b", "")];
        let mut editor = CategoryEditor::default();
        editor.checked = ["a".to_string(), "b".to_string()].into();
        assert_eq!(editor.chosen(&[&channels[1]]), vec!["b".to_string()]);
    }

    #[test]
    fn editor_draws() {
        let ctx = egui::Context::default();
        let channels = [channel("a", "ゲーム/RPG/実況"), channel("b", "")];
        let mut editor = CategoryEditor { open: true, ..Default::default() };
        let mut thumbs = ThumbnailCache::new(ctx.clone());
        let mut changes = Changes::new();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            changes = editor.ui(ui, &mut thumbs, &channels, false);
        });
        out.textures_delta.clear();
        assert!(!out.shapes.is_empty());
        assert!(changes.is_empty());
    }
}
