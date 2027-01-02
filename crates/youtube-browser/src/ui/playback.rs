//! 再生まわりの判断。画面から切り離して試せるようにする。

/// 「最後まで再生した」に変わった瞬間だけ true。`keep-open` の mpv は終了の通知を出さず、
/// `eof-reached` が立つだけなので、その立ち上がりを終了とみなす。
pub fn eof_edge(last: &mut bool, now: bool) -> bool {
    let edge = now && !*last;
    *last = now;
    edge
}

/// タブに読み込んだ動画を、すぐ再生するか。裏のタブは、表示するまで待つ。
/// 再生中のタブの次の動画は、裏でも続けて再生する。
pub fn starts_now(tab_id: u64, active_tab_id: u64, playing_tab_id: Option<u64>) -> bool {
    tab_id == active_tab_id || playing_tab_id == Some(tab_id)
}

/// 表示したタブの動画の再生を始めるか。裏で待っていたタブと、別のタブがプレイヤーを
/// 使っているタブ。プレイヤーは1つなので、始めないと別の動画が映る。
/// 切り替えたときだけなので、停止ボタンで止めたあとに勝手には再開しない。
pub fn plays_on_show(tab_changed: bool, pending: bool, tab_id: u64, playing_tab_id: Option<u64>) -> bool {
    pending || (tab_changed && playing_tab_id != Some(tab_id))
}

/// 同時に再生できる動画の数は2つ。その1枠がいま何に使われているか。
#[derive(Default, Clone, Copy)]
pub struct SlotUse<'a> {
    pub tab: Option<u64>,
    pub video: Option<&'a str>,
    /// 最後まで再生して止まっている（次の動画に譲ってよい）。
    pub finished: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Slot {
    Front,
    Back,
    /// 2枠とも使っている。
    Full,
}

/// タブ `tab` の動画 `video` を、どの枠で再生するか。
pub fn choose_slot(tab: u64, video: &str, front: SlotUse, back: SlotUse) -> Slot {
    let slots = [(Slot::Front, front), (Slot::Back, back)];
    let tests: [&dyn Fn(&SlotUse) -> bool; 4] = [
        &|s| s.tab == Some(tab),
        &|s| s.video == Some(video),
        &|s| s.video.is_none(),
        &|s| s.finished,
    ];
    for test in tests {
        if let Some(i) = slots.iter().position(|(_, s)| test(s)) {
            return if i == 0 { Slot::Front } else { Slot::Back };
        }
    }
    Slot::Full
}

/// 再生位置を保存してよいか。次の動画の取得中は、前の動画の位置が残っている。
pub fn position_is_current(stream_ready: bool, loading: bool) -> bool {
    stream_ready && !loading
}

/// 別の動画に替えるとき、前の再生キューを引き継ぐか。
/// リストから選んだ・「次へ」で進んだときだけ引き継ぐ。
pub fn drops_queue(video_changed: bool, from_queue: bool) -> bool {
    video_changed && !from_queue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn end_is_reported_once() {
        let mut last = false;
        let seen: Vec<bool> = [false, true, true, false, true].map(|v| eof_edge(&mut last, v)).to_vec();
        assert_eq!(seen, [false, true, false, false, true]);
    }

    #[test]
    fn background_tab_waits_but_the_playing_tab_continues() {
        assert!(starts_now(1, 1, None));
        assert!(!starts_now(2, 1, None));
        assert!(!starts_now(2, 1, Some(1)));
        assert!(starts_now(2, 1, Some(2)));
    }

    #[test]
    fn showing_a_tab_brings_back_its_own_video() {
        // タブ2の動画を再生したあと、タブ1に戻る
        assert!(plays_on_show(true, false, 1, Some(2)));
        // 再生中のタブに戻る・同じタブのまま（停止後も）は、始め直さない
        assert!(!plays_on_show(true, false, 2, Some(2)));
        assert!(!plays_on_show(false, false, 1, None));
        // 裏で開いて待っていたタブ
        assert!(plays_on_show(true, true, 3, Some(2)));
    }

    #[test]
    fn a_third_video_has_no_slot() {
        let used = |tab, video| SlotUse { tab: Some(tab), video: Some(video), finished: false };
        let free = SlotUse::default();
        assert_eq!(choose_slot(1, "a", free, free), Slot::Front);
        assert_eq!(choose_slot(2, "b", used(1, "a"), free), Slot::Back);
        // 同じタブの次の動画、同じ動画の開き直しは、その枠で
        assert_eq!(choose_slot(2, "c", used(1, "a"), used(2, "b")), Slot::Back);
        assert_eq!(choose_slot(5, "a", used(1, "a"), used(2, "b")), Slot::Front);
        assert_eq!(choose_slot(3, "c", used(1, "a"), used(2, "b")), Slot::Full);
        let ended = SlotUse { finished: true, ..used(2, "b") };
        assert_eq!(choose_slot(3, "c", used(1, "a"), ended), Slot::Back);
    }

    #[test]
    fn position_is_not_saved_while_the_next_video_is_loading() {
        assert!(position_is_current(true, false));
        assert!(!position_is_current(false, true));
        assert!(!position_is_current(false, false));
    }

    #[test]
    fn picking_another_video_drops_the_old_queue() {
        assert!(drops_queue(true, false));
        assert!(!drops_queue(true, true));
        assert!(!drops_queue(false, false));
    }
}
