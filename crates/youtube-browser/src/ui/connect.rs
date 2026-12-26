//! 設定画面のタブ。Google ログイン、API の取得手順、マイリストの接続を分けて描く。

use egui::{Color32, RichText};

use crate::model::WriteMethod;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    Login,
    ApiGuide,
    Connect,
    View,
    Gesture,
    Ai,
}

impl SettingsTab {
    pub const ALL: [(SettingsTab, &'static str); 6] = [
        (Self::Login, "Google ログイン"),
        (Self::ApiGuide, "API の取得"),
        (Self::Connect, "マイリストの接続"),
        (Self::View, "再生・表示"),
        (Self::Gesture, "マウス操作"),
        (Self::Ai, "AI 分類"),
    ];
}

#[derive(Default)]
pub struct ConnectState {
    pub client_id: String,
    pub client_secret: String,
}

/// 画面に出す現在の状態。
pub struct ConnectStatus {
    pub method: WriteMethod,
    pub configured: bool,
    pub embedded: bool,
    pub authorized: bool,
    pub dir: String,
    pub logged_in: bool,
    pub session_rejected: bool,
    pub busy: bool,
}

pub enum ConnectEvent {
    SetMethod(WriteMethod),
    ImportDownloaded,
    SaveCredentials,
    Test,
    ClearAuth,
    Login,
    Logout,
    ShowTab(SettingsTab),
}

const WARNING: Color32 = Color32::from_rgb(255, 190, 90);
const OK: Color32 = Color32::from_rgb(130, 200, 140);

/// (手順, 開くページの名前, URL)
const STEPS: [(&str, &str, &str); 4] = [
    (
        "1. Google Cloud Console でプロジェクトを作り、「YouTube Data API v3」を有効にする",
        "API の有効化ページを開く",
        "https://console.cloud.google.com/apis/library/youtube.googleapis.com",
    ),
    (
        "2. OAuth 同意画面を「外部」で作り、テストユーザーに自分の Google アカウントを追加する",
        "同意画面を開く",
        "https://console.cloud.google.com/auth/overview",
    ),
    (
        "3. 「認証情報を作成」→「OAuth クライアント ID」→ 種類は「デスクトップ アプリ」",
        "認証情報ページを開く",
        "https://console.cloud.google.com/apis/credentials",
    ),
    (
        "4. 作ったクライアントの JSON をダウンロードする（ダウンロード フォルダのままでかまいません）",
        "公式の手順書を開く",
        "https://developers.google.com/youtube/v3/getting-started",
    ),
];

fn state_line(ui: &mut egui::Ui, ok: bool, text: &str) {
    let (mark, color) = if ok { ("✔", OK) } else { ("✖", WARNING) };
    ui.label(RichText::new(format!("{mark} {text}")).color(color));
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).strong());
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).weak().size(11.5));
}

fn login_valid(status: &ConnectStatus) -> bool {
    status.logged_in && !status.session_rejected
}

fn login_line(ui: &mut egui::Ui, status: &ConnectStatus) {
    let text = if login_valid(status) {
        "Google ログイン: 有効"
    } else if status.session_rejected {
        "Google ログイン: 期限切れ"
    } else {
        "Google ログイン: まだ"
    };
    state_line(ui, login_valid(status), text);
}

/// 「Google ログイン」タブ。
pub fn login_tab(ui: &mut egui::Ui, status: &ConnectStatus) -> Option<ConnectEvent> {
    let mut event = None;
    ui.label("YouTube を見るためのログインです（おすすめ・登録チャンネル・履歴）。API の準備は要りません。");
    ui.add_space(4.0);
    login_line(ui, status);
    ui.horizontal(|ui| {
        let label = if status.session_rejected { "再ログイン" } else { "Googleログイン" };
        if !login_valid(status) && ui.button(label).clicked() {
            event = Some(ConnectEvent::Login);
        }
        if status.logged_in && ui.button("ログアウト").clicked() {
            event = Some(ConnectEvent::Logout);
        }
    });
    note(ui, "ログインは PC に残し、画面を出さずに定期的に更新します。ログアウトすると消えます。");
    note(ui, "マイリストの反映に使う「API の許可」とは別のものです。反映の方式は「マイリストの接続」タブで選びます。");
    event
}

/// 「API の取得」タブ。Google Cloud 側の作業だけを書く。
pub fn api_guide_tab(ui: &mut egui::Ui) -> Option<ConnectEvent> {
    ui.label("公式 API に必要な「クライアント情報（client_secret*.json）」を、Google Cloud で作る手順です。最初の1回だけ行います。");
    note(ui, "「API を使わない」方式にする場合、この作業は要りません。");
    ui.add_space(4.0);
    for (text, link, url) in STEPS {
        ui.label(text);
        ui.hyperlink_to(format!("　{link}"), url);
        ui.add_space(2.0);
    }
    note(ui, "同意画面が「テスト」のままだと、許可は7日で切れます（切れたら接続テストをやり直してください）。");
    ui.add_space(4.0);
    ui.button("次へ: 「マイリストの接続」で取り込む")
        .clicked()
        .then_some(ConnectEvent::ShowTab(SettingsTab::Connect))
}

/// 「マイリストの接続」タブ。
pub fn connect_tab(ui: &mut egui::Ui, state: &mut ConnectState, status: &ConnectStatus) -> Option<ConnectEvent> {
    let mut event = None;
    ui.label("マイリストの取得と反映に使う方式を選びます。");
    let mut method = status.method;
    ui.radio_value(&mut method, WriteMethod::Api, "公式 API（推奨）。準備が必要で、1日 10,000 ユニットまで（書き込み1件 50）");
    ui.radio_value(&mut method, WriteMethod::Web, "API を使わない（Google ログインを使う・非公式）");
    if method != status.method {
        event = Some(ConnectEvent::SetMethod(method));
    }

    match status.method {
        WriteMethod::Api => {
            heading(ui, "1. クライアント情報を取り込む");
            state_line(ui, status.configured, if status.embedded { "内蔵のクライアントを使います" } else if status.configured { "クライアント情報: 取り込み済み" } else { "クライアント情報: 未設定" });
            if ui.button("ダウンロードした client_secret*.json を取り込む").clicked() {
                event = Some(ConnectEvent::ImportDownloaded);
            }
            ui.collapsing("ID とシークレットを直接入力する", |ui| {
                ui.add(egui::TextEdit::singleline(&mut state.client_id).hint_text("クライアント ID").desired_width(400.0));
                ui.add(
                    egui::TextEdit::singleline(&mut state.client_secret)
                        .password(true)
                        .hint_text("クライアント シークレット")
                        .desired_width(400.0),
                );
                if ui.button("この内容で保存").clicked() {
                    event = Some(ConnectEvent::SaveCredentials);
                }
            });
            if ui.link("まだ持っていない場合は「API の取得」へ").clicked() {
                event = Some(ConnectEvent::ShowTab(SettingsTab::ApiGuide));
            }

            heading(ui, "2. アプリに許可を与える");
            state_line(ui, status.authorized, if status.authorized { "API の許可: 済み" } else { "API の許可: まだ" });
            note(ui, "ボタンを押すとブラウザが開きます。マイリストを操作するアカウントで承認してください。");
            ui.horizontal(|ui| {
                if ui.add_enabled(status.configured && !status.busy, egui::Button::new("接続テスト（許可）")).clicked() {
                    event = Some(ConnectEvent::Test);
                }
                ui.menu_button("許可を解除…", |ui| {
                    if ui.button("保存した許可（token.json）を消す").clicked() {
                        event = Some(ConnectEvent::ClearAuth);
                        ui.close();
                    }
                });
                if status.busy {
                    ui.spinner();
                }
            });
            ui.add_space(4.0);
            note(ui, &format!("保存先: {}", status.dir));
        }
        WriteMethod::Web => {
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "注意: YouTube が公開していない通信を使います。利用規約に反するおそれがあり、アカウントが制限される可能性や、\
                     YouTube 側の変更で動かなくなる可能性があります。実際のアカウントでの書き込みは、まだ確認していません。\
                     はじめは、失ってもよい再生リストで試してください。",
                )
                .color(WARNING),
            );
            login_line(ui, status);
            ui.horizontal(|ui| {
                if !login_valid(status) && ui.button("「Google ログイン」タブへ").clicked() {
                    event = Some(ConnectEvent::ShowTab(SettingsTab::Login));
                }
                if ui.add_enabled(login_valid(status) && !status.busy, egui::Button::new("接続テスト（読み取りのみ）")).clicked() {
                    event = Some(ConnectEvent::Test);
                }
                if status.busy {
                    ui.spinner();
                }
            });
        }
    }
    event
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 両方の方式の画面が描けることと、要点の文が出ることを確かめる。
    #[test]
    fn both_methods_draw_their_guide() {
        for (method, want) in [(WriteMethod::Api, "接続テスト（許可）"), (WriteMethod::Web, "接続テスト（読み取りのみ）")] {
            let ctx = egui::Context::default();
            let status = ConnectStatus {
                method,
                configured: true,
                embedded: false,
                authorized: false,
                dir: String::new(),
                logged_in: true,
                session_rejected: false,
                busy: false,
            };
            let mut out = ctx.run_ui(Default::default(), |ui| {
                connect_tab(ui, &mut ConnectState::default(), &status);
            });
            out.textures_delta.clear();
            let found = out.shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Text(t) if t.galley.text() == want));
            assert!(found, "{want}");
        }
    }

    /// ログインと API の取得手順が、別のタブに分かれていること。
    #[test]
    fn login_and_api_guide_are_separate_tabs() {
        let status = ConnectStatus {
            method: WriteMethod::Api,
            configured: false,
            embedded: false,
            authorized: false,
            dir: String::new(),
            logged_in: false,
            session_rejected: false,
            busy: false,
        };
        let drawn = |login: bool| {
            let ctx = egui::Context::default();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                if login {
                    login_tab(ui, &status);
                } else {
                    api_guide_tab(ui);
                }
            });
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t) => Some(t.galley.text().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let (login, guide) = (drawn(true), drawn(false));
        assert!(login.contains("Googleログイン") && !login.contains("Cloud Console"));
        assert!(guide.contains("Cloud Console") && !guide.contains("Googleログイン"));
    }
}
