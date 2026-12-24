#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::{WebContext, WebViewBuilder};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ExtractedCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    http_only: bool,
    secure: bool,
}

#[derive(Debug, Clone)]
enum UserEvent {
    Tick,
    /// ページが答えた YouTube のログイン状態。
    LoggedIn(bool),
}

/// ログインは切れている（更新では直せない）。
const EXIT_LOGGED_OUT: i32 = 2;
/// 画面を出さない更新で、ページが Cookie を入れ替えるのを待つ時間。
const SETTLE: Duration = Duration::from_secs(5);
/// 未ログインの答えがこの時間続いたら、切れたとみなす。
const LOGGED_OUT_AFTER: Duration = Duration::from_secs(5);
const REFRESH_TIMEOUT: Duration = Duration::from_secs(45);

const LOGGED_IN_SCRIPT: &str =
    "(()=>{try{return window.ytcfg.get('LOGGED_IN')===true}catch(e){return null}})()";

#[derive(Debug, PartialEq)]
struct Options {
    profile: PathBuf,
    refresh: bool,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Option<Options> {
    let mut args = args.into_iter();
    let (mut profile, mut refresh) = (None, false);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => profile = args.next().map(PathBuf::from),
            "--refresh" => refresh = true,
            _ => return None,
        }
    }
    Some(Options { profile: profile?, refresh })
}

/// 以前の版が作った一時プロファイルが残っていれば消す。
fn cleanup_stale_profile_dirs() {
    let temp = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&temp) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("yb_auth_webview_") {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if modified.elapsed().unwrap_or_default() > Duration::from_secs(2 * 3600) {
                    let _ = std::fs::remove_dir_all(path);
                }
            }
        }
    }
}

fn is_youtube_domain_str(domain: &str) -> bool {
    let d = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    d == "youtube.com" || d.ends_with(".youtube.com")
}

fn is_youtube_https_url(raw_url: &str) -> bool {
    let Some(rest) = raw_url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = authority.split(':').next().unwrap_or("");
    is_youtube_domain_str(host)
}

fn collect_youtube_cookies(webview: &wry::WebView) -> Option<Vec<ExtractedCookie>> {
    let mut by_key: HashMap<(String, String, String), ExtractedCookie> = HashMap::new();
    for url in ["https://www.youtube.com", "https://m.youtube.com"] {
        if let Ok(cookies) = webview.cookies_for_url(url) {
            for c in cookies {
                let Some(raw_domain) = c.domain() else {
                    continue;
                };
                if !is_youtube_domain_str(raw_domain) {
                    continue;
                }
                let domain = raw_domain.to_string();
                let path = c.path().unwrap_or("/").to_string();
                let item = ExtractedCookie {
                    name: c.name().to_string(),
                    value: c.value().to_string(),
                    domain: domain.clone(),
                    path: path.clone(),
                    http_only: c.http_only().unwrap_or(false),
                    secure: c.secure().unwrap_or(true),
                };
                by_key.insert((item.name.clone(), domain, path), item);
            }
        }
    }

    let has_sapisid = by_key.values().any(|c| {
        is_youtube_domain_str(&c.domain)
            && (c.name == "SAPISID" || c.name == "__Secure-3PAPISID")
    });
    let has_sid = by_key.values().any(|c| {
        is_youtube_domain_str(&c.domain) && (c.name == "SID" || c.name == "__Secure-3PSID")
    });

    if has_sapisid && has_sid {
        let mut list: Vec<ExtractedCookie> = by_key.into_values().collect();
        list.sort_by(|a, b| {
            (&a.domain, &a.name, &a.path).cmp(&(&b.domain, &b.name, &b.path))
        });
        Some(list)
    } else {
        None
    }
}

fn main() {
    let Some(options) = parse_args(std::env::args().skip(1)) else {
        eprintln!("usage: youtube-auth-helper --profile <dir> [--refresh]");
        std::process::exit(1);
    };
    cleanup_stale_profile_dirs();
    let refresh = options.refresh;
    // プロファイルは残す。ここにあるログインを、後で画面を出さずに更新する。
    if let Err(e) = std::fs::create_dir_all(&options.profile) {
        eprintln!("failed to create profile dir: {e}");
        std::process::exit(1);
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy_timer = event_loop.create_proxy();
    let proxy_state = event_loop.create_proxy();

    let window = match WindowBuilder::new()
        .with_title("Google ログイン - YoutubeHub（ログイン完了で自動的に閉じます）")
        .with_inner_size(tao::dpi::LogicalSize::new(520.0, 740.0))
        .with_visible(!refresh)
        .with_focused(!refresh)
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            eprintln!("failed to create login window: {e}");
            std::process::exit(1);
        }
    };

    let mut web_context = Some(WebContext::new(Some(options.profile.clone())));

    let url = if refresh {
        "https://www.youtube.com/"
    } else {
        "https://accounts.google.com/ServiceLogin?service=youtube&continue=https://www.youtube.com/"
    };
    let webview = match WebViewBuilder::with_web_context(
        web_context.as_mut().expect("web_context initialized"),
    )
    .with_url(url)
    .with_focused(!refresh)
    .build(&window)
    {
        Ok(wv) => Some(wv),
        Err(e) => {
            eprintln!("failed to create webview: {e}");
            std::process::exit(1);
        }
    };

    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(750));
            if proxy_timer.send_event(UserEvent::Tick).is_err() {
                break;
            }
        }
    });

    let started = Instant::now();
    let mut logged_in_since: Option<Instant> = None;
    let mut logged_out_since: Option<Instant> = None;
    let mut exit_code = 1;
    let mut webview = webview;
    let mut web_context = web_context;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Tick) => {
                if refresh && started.elapsed() > REFRESH_TIMEOUT {
                    *control_flow = ControlFlow::Exit;
                } else if let Some(wv) = webview.as_ref()
                    && wv.url().is_ok_and(|url| is_youtube_https_url(&url))
                {
                    let proxy = proxy_state.clone();
                    let _ = wv.evaluate_script_with_callback(LOGGED_IN_SCRIPT, move |answer| {
                        if let Ok(logged_in) = answer.trim().parse::<bool>() {
                            let _ = proxy.send_event(UserEvent::LoggedIn(logged_in));
                        }
                    });
                }
            }
            Event::UserEvent(UserEvent::LoggedIn(true)) => {
                logged_out_since = None;
                let since = *logged_in_since.get_or_insert_with(Instant::now);
                if exit_code != 0
                    && (!refresh || since.elapsed() >= SETTLE)
                    && let Some(cookies) = webview.as_ref().and_then(collect_youtube_cookies)
                    && let Ok(json) = serde_json::to_string(&cookies)
                {
                    println!("AUTH_COOKIES_JSON:{json}");
                    let _ = std::io::stdout().flush();
                    exit_code = 0;
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::LoggedIn(false)) => {
                logged_in_since = None;
                let since = *logged_out_since.get_or_insert_with(Instant::now);
                if refresh && since.elapsed() >= LOGGED_OUT_AFTER {
                    exit_code = EXIT_LOGGED_OUT;
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::LoopDestroyed => {
                drop(webview.take());
                drop(web_context.take());
                std::process::exit(exit_code);
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_is_required() {
        let args = |list: &[&str]| parse_args(list.iter().map(|s| s.to_string()));
        assert_eq!(args(&[]), None);
        assert_eq!(args(&["--refresh"]), None);
        assert_eq!(args(&["--profile", "p", "--refresh"]), Some(Options { profile: "p".into(), refresh: true }));
        assert_eq!(args(&["--profile", "p"]), Some(Options { profile: "p".into(), refresh: false }));
    }
}
