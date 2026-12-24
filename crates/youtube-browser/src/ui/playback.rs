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
