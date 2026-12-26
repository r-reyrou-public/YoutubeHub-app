//! マウスジェスチャー。右ボタンを押したまま動かした向きの並びで、操作を呼び出す。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// この距離を超えて動いたら、1つの向きとして数える。
const STEP: f32 = 30.0;
/// 覚える向きの数。これより長い並びは、どの操作にも当たらない。
const MAX_LEN: usize = 3;

/// 設定画面に並べる形（保存キー, 表示）。
pub const PATTERNS: [(&str, &str); 12] = [
    ("L", "←"),
    ("R", "→"),
    ("U", "↑"),
    ("D", "↓"),
    ("UD", "↑↓"),
    ("DU", "↓↑"),
    ("LR", "←→"),
    ("RL", "→←"),
    ("UL", "↑←"),
    ("UR", "↑→"),
    ("DL", "↓←"),
    ("DR", "↓→"),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum GestureAction {
    #[default]
    None,
    Back,
    Forward,
    Home,
    ToggleSidebar,
    ShowYouTubeTab,
    ShowMyListsTab,
    ShowTempTab,
    ToggleRelated,
    NewTab,
    CloseTab,
    ReopenTab,
    PrevTab,
    NextTab,
    Reload,
    ToggleTheater,
    ToggleFullscreen,
}

impl GestureAction {
    pub const ALL: [(GestureAction, &'static str); 17] = [
        (Self::None, "なし"),
        (Self::Back, "戻る"),
        (Self::Forward, "進む"),
        (Self::Home, "ホームに戻る"),
        (Self::ToggleSidebar, "左ペインを開閉"),
        (Self::ShowYouTubeTab, "左ペイン: YouTube"),
        (Self::ShowMyListsTab, "左ペイン: マイリスト"),
        (Self::ShowTempTab, "左ペイン: 一時保存"),
        (Self::ToggleRelated, "右ペイン（関連動画）を開閉"),
        (Self::NewTab, "新しいタブ"),
        (Self::CloseTab, "タブを閉じる"),
        (Self::ReopenTab, "閉じたタブを開き直す"),
        (Self::PrevTab, "左のタブへ"),
        (Self::NextTab, "右のタブへ"),
        (Self::Reload, "再読み込み"),
        (Self::ToggleTheater, "シアターモード切り替え"),
        (Self::ToggleFullscreen, "全画面切り替え"),
    ];

    pub fn label(self) -> &'static str {
        Self::ALL.iter().find(|(a, _)| *a == self).map_or("なし", |(_, l)| l)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GestureSettings {
    pub enabled: bool,
    pub actions: BTreeMap<String, GestureAction>,
}

impl Default for GestureSettings {
    fn default() -> Self {
        use GestureAction::*;
        Self {
            enabled: true,
            actions: [
                ("L", Back),
                ("R", Forward),
                ("U", Home),
                ("D", ToggleSidebar),
                ("UD", Reload),
                ("LR", NewTab),
                ("RL", ToggleRelated),
                ("UL", PrevTab),
                ("UR", NextTab),
                ("DL", ReopenTab),
                ("DR", CloseTab),
            ]
            .into_iter()
            .map(|(p, a)| (p.to_string(), a))
            .collect(),
        }
    }
}

impl GestureSettings {
    pub fn action(&self, pattern: &str) -> GestureAction {
        self.actions.get(pattern).copied().unwrap_or_default()
    }
}

/// 右ボタンを押している間の動き。
pub struct GestureStroke {
    anchor: (f32, f32),
    pattern: String,
}

impl GestureStroke {
    pub fn new(x: f32, y: f32) -> Self {
        Self { anchor: (x, y), pattern: String::new() }
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        let (dx, dy) = (x - self.anchor.0, y - self.anchor.1);
        if dx.abs().max(dy.abs()) < STEP {
            return;
        }
        let dir = if dx.abs() > dy.abs() {
            if dx < 0.0 { 'L' } else { 'R' }
        } else if dy < 0.0 {
            'U'
        } else {
            'D'
        };
        if !self.pattern.ends_with(dir) && self.pattern.len() < MAX_LEN {
            self.pattern.push(dir);
        }
        self.anchor = (x, y);
    }

    pub fn pattern(&self) -> &str {
        &self.pattern
    }
}

/// 入力を順に追う。右ボタンを離して形ができていれば、その並びを返す。
/// 1コマにまとめて届いても、取りこぼさない。
pub fn track(stroke: &mut Option<GestureStroke>, events: &[egui::Event]) -> Option<String> {
    let mut finished = None;
    for event in events {
        match *event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, .. } => {
                if pressed {
                    *stroke = Some(GestureStroke::new(pos.x, pos.y));
                } else if let Some(mut s) = stroke.take() {
                    s.move_to(pos.x, pos.y);
                    if !s.pattern.is_empty() {
                        finished = Some(s.pattern);
                    }
                }
            }
            egui::Event::PointerMoved(pos) => {
                if let Some(s) = stroke {
                    s.move_to(pos.x, pos.y);
                }
            }
            // 窓の切り替えなどで離す合図が来ないときは、取りやめる
            egui::Event::WindowFocused(false) => *stroke = None,
            _ => {}
        }
    }
    finished
}

/// 向きの並びを矢印で表す。
pub fn arrows(pattern: &str) -> String {
    pattern
        .chars()
        .map(|c| match c {
            'L' => '←',
            'R' => '→',
            'U' => '↑',
            _ => '↓',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(points: &[(f32, f32)]) -> String {
        let mut s = GestureStroke::new(0.0, 0.0);
        for &(x, y) in points {
            s.move_to(x, y);
        }
        s.pattern().to_string()
    }

    #[test]
    fn small_moves_are_not_a_gesture() {
        assert_eq!(draw(&[(10.0, 5.0), (-12.0, 20.0)]), "");
    }

    #[test]
    fn directions_are_collected_without_repeats() {
        assert_eq!(draw(&[(-40.0, 3.0), (-90.0, -2.0)]), "L");
        assert_eq!(draw(&[(0.0, 50.0), (50.0, 55.0)]), "DR");
        assert_eq!(draw(&[(0.0, -50.0), (0.0, 0.0)]), "UD");
    }

    #[test]
    fn too_long_a_stroke_matches_nothing() {
        let p = draw(&[(50.0, 0.0), (50.0, 50.0), (0.0, 50.0), (0.0, 0.0)]);
        assert_eq!(p.len(), 3);
        assert_eq!(GestureSettings::default().action(&p), GestureAction::None);
    }

    fn button(x: f32, y: f32, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: egui::pos2(x, y),
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: Default::default(),
        }
    }

    #[test]
    fn a_right_drag_in_one_frame_is_recognized() {
        let mut stroke = None;
        let events = [
            button(100.0, 100.0, true),
            egui::Event::PointerMoved(egui::pos2(100.0, 200.0)),
            button(100.0, 260.0, false),
        ];
        assert_eq!(track(&mut stroke, &events).as_deref(), Some("D"));
        assert!(stroke.is_none());
    }

    #[test]
    fn a_right_click_is_left_alone() {
        let mut stroke = None;
        assert_eq!(track(&mut stroke, &[button(5.0, 5.0, true), button(6.0, 5.0, false)]), None);
    }

    #[test]
    fn a_drag_across_frames_is_kept() {
        let mut stroke = None;
        track(&mut stroke, &[button(200.0, 100.0, true)]);
        track(&mut stroke, &[egui::Event::PointerMoved(egui::pos2(100.0, 100.0))]);
        assert_eq!(stroke.as_ref().map(|s| s.pattern()), Some("L"));
        assert_eq!(track(&mut stroke, &[button(100.0, 100.0, false)]).as_deref(), Some("L"));
    }

    #[test]
    fn defaults_cover_home_and_sidebar() {
        let g = GestureSettings::default();
        assert_eq!(g.action("U"), GestureAction::Home);
        assert_eq!(g.action("D"), GestureAction::ToggleSidebar);
        assert_eq!(g.action("RL"), GestureAction::ToggleRelated);
    }

    #[test]
    fn old_settings_without_gestures_get_the_defaults() {
        let s: crate::model::AppSettings = serde_json::from_str("{}").unwrap();
        assert!(s.gestures.enabled);
        assert_eq!(s.gestures.action("L"), GestureAction::Back);
    }
}
