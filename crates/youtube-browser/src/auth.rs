use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

use crate::dpapi;
use crate::win::{ChildJobObject, find_companion_file};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub http_only: bool,
    pub secure: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AuthSession {
    pub cookies: Vec<StoredCookie>,
    pub updated_at: String,
}

fn is_youtube_domain(domain: &str) -> bool {
    let d = domain.trim().trim_start_matches('.').to_ascii_lowercase();
    d == "youtube.com" || d.ends_with(".youtube.com")
}

impl AuthSession {
    fn find_yt_cookie(&self, name: &str) -> Option<&str> {
        self.cookies
            .iter()
            .find(|c| c.name == name && is_youtube_domain(&c.domain))
            .map(|c| c.value.as_str())
    }

    pub fn is_logged_in(&self) -> bool {
        self.sapisid().is_some()
            && (self.find_yt_cookie("SID").is_some()
                || self.find_yt_cookie("__Secure-3PSID").is_some())
    }

    pub fn sapisid(&self) -> Option<&str> {
        self.find_yt_cookie("SAPISID")
            .or_else(|| self.find_yt_cookie("__Secure-3PAPISID"))
    }

    pub fn sapisid_1p(&self) -> Option<&str> {
        self.find_yt_cookie("__Secure-1PAPISID")
    }

    pub fn sapisid_3p(&self) -> Option<&str> {
        self.find_yt_cookie("__Secure-3PAPISID")
    }

    /// YouTube InnerTube 認証ヘッダ（Authorization: SAPISIDHASH ...）を生成する
    pub fn authorization_header(&self, origin: &str) -> Option<String> {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();

        let mut parts = Vec::new();
        if let Some(s) = self.sapisid() {
            parts.push(format!("SAPISIDHASH {ts}_{}", sha1_sapisid(ts, s, origin)));
        }
        if let Some(s) = self.sapisid_1p() {
            parts.push(format!(
                "SAPISID1PHASH {ts}_{}",
                sha1_sapisid(ts, s, origin)
            ));
        }
        if let Some(s) = self.sapisid_3p() {
            parts.push(format!(
                "SAPISID3PHASH {ts}_{}",
                sha1_sapisid(ts, s, origin)
            ));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(" "))
        }
    }

    /// HTTP Cookie ヘッダ文字列を生成する（www.youtube.com 向けに youtube.com ドメインのみ送信）
    pub fn cookie_header(&self) -> String {
        let mut seen = std::collections::HashSet::new();
        let mut pairs = Vec::new();
        for c in &self.cookies {
            if is_youtube_domain(&c.domain) && seen.insert(c.name.clone()) {
                pairs.push(format!("{}={}", c.name, c.value));
            }
        }
        pairs.join("; ")
    }

    /// Netscape cookies.txt 形式を生成する（yt-dlp の一時利用向け・YouTube ドメインのみ）
    pub fn to_netscape_txt(&self) -> String {
        let mut out = String::from("# Netscape HTTP Cookie File\n");
        let exp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() + 86400 * 30)
            .unwrap_or(2_000_000_000);
        let has_ctl = |s: &str| s.bytes().any(|b| matches!(b, b'\t' | b'\r' | b'\n' | 0));
        for c in &self.cookies {
            if !is_youtube_domain(&c.domain) {
                continue;
            }
            let domain = c.domain.trim();
            let path = if c.path.is_empty() { "/" } else { c.path.trim() };
            if domain.is_empty()
                || has_ctl(domain)
                || has_ctl(path)
                || has_ctl(&c.name)
                || has_ctl(&c.value)
            {
                continue;
            }
            let include_subdomains = if domain.starts_with('.') {
                "TRUE"
            } else {
                "FALSE"
            };
            let secure = if c.secure { "TRUE" } else { "FALSE" };
            out.push_str(&format!(
                "{domain}\t{include_subdomains}\t{path}\t{secure}\t{exp}\t{}\t{}\n",
                c.name, c.value
            ));
        }
        out
    }
}

fn sha1_sapisid(ts: u64, sapisid: &str, origin: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{ts} {sapisid} {origin}").as_bytes());
    hex::encode(hasher.finalize())
}

pub fn session_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("session.dat")
}

pub fn load_session(data_dir: &Path) -> AuthSession {
    let path = session_file_path(data_dir);
    let Ok(encrypted) = std::fs::read(path) else {
        return AuthSession::default();
    };
    let Some(plain) = dpapi::unprotect(&encrypted) else {
        return AuthSession::default();
    };
    serde_json::from_slice(&plain).unwrap_or_default()
}

pub fn save_session(data_dir: &Path, session: &AuthSession) -> Result<(), String> {
    use std::io::Write;
    let path = session_file_path(data_dir);
    let tmp_path = data_dir.join(format!("session.dat.tmp.{}", std::process::id()));
    let json = serde_json::to_vec(session).map_err(|e| e.to_string())?;
    let encrypted = dpapi::protect(&json).ok_or_else(|| "DPAPI encrypt failed".to_string())?;
    let mut file = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
    file.write_all(&encrypted).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    std::fs::rename(&tmp_path, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        e.to_string()
    })
}

/// ログインを残しておくブラウザ用のフォルダ。ログアウトで消す。
pub fn login_profile_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("login_profile")
}

/// 保存したログインを消す。ブラウザ用のフォルダが消せなければ false。
pub fn clear_session(data_dir: &Path) -> bool {
    let _ = std::fs::remove_file(session_file_path(data_dir));
    let profile = login_profile_dir(data_dir);
    for _ in 0..10 {
        if !profile.exists() || std::fs::remove_dir_all(&profile).is_ok() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// ログインを保つための更新の予定。
#[derive(Debug, Default)]
pub struct KeepAlive {
    last: Option<Instant>,
    logged_out: bool,
    /// この時刻までは、定期の更新を始めない。
    not_before: Option<Instant>,
}

const STARTUP_DELAY: Duration = Duration::from_secs(45);
const REFRESH_EVERY: Duration = Duration::from_secs(20 * 60);
/// YouTube に未ログインと言われたときは、早めに直す（繰り返しは避ける）。
const REFRESH_WHEN_REJECTED: Duration = Duration::from_secs(5 * 60);

impl KeepAlive {
    /// ログインした直後。次の更新は一定時間後でよい。
    pub fn just_logged_in(now: Instant) -> Self {
        Self { last: Some(now), ..Self::default() }
    }

    /// 起動した直後。画面を出さないブラウザは重いので、最初の更新は少し待つ。
    pub fn after_startup(now: Instant) -> Self {
        Self { not_before: Some(now + STARTUP_DELAY), ..Self::default() }
    }

    /// 更新しても直らない。次にログインするまで試さない。
    pub fn stop(&mut self) {
        self.logged_out = true;
    }

    pub fn started(&mut self, now: Instant) {
        self.last = Some(now);
    }

    pub fn due(&self, now: Instant, rejected: bool) -> bool {
        let wait = if rejected { REFRESH_WHEN_REJECTED } else { REFRESH_EVERY };
        // ログインが拒まれているときは、起動直後でも直しにいく。
        if !rejected && self.not_before.is_some_and(|t| now < t) {
            return false;
        }
        !self.logged_out && self.last.is_none_or(|last| now.duration_since(last) >= wait)
    }
}

/// ログインヘルパーを動かす。戻り値は終了コードと標準出力。
fn run_helper(
    job: Option<&ChildJobObject>,
    profile: &Path,
    refresh: bool,
    timeout: Duration,
) -> Result<(Option<i32>, String), String> {
    let helper_path = find_companion_file(&["youtube-auth-helper.exe", "youtube-auth-helper"])
        .ok_or_else(|| {
            "youtube-auth-helper.exe が見つかりませんでした。ビルドを確認してください。".to_string()
        })?;

    let mut command = Command::new(&helper_path);
    command.arg("--profile").arg(profile);
    if refresh {
        command.arg("--refresh");
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("ログインウィンドウの起動に失敗: {e}"))?;

    if let Some(j) = job {
        j.assign_child(&child);
    }

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "ログインヘルパーの標準出力を取得できませんでした。".to_string())?;
    let reader_handle = std::thread::spawn(move || -> Vec<u8> {
        use std::io::Read;
        let mut buf = Vec::new();
        let mut limited = stdout_pipe.take(2 * 1024 * 1024);
        let _ = limited.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("ログイン操作がタイムアウトしました。".to_string());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("ログインウィンドウ待機エラー: {e}")),
        }
    };

    let stdout_bytes = reader_handle.join().unwrap_or_default();
    Ok((status.code(), String::from_utf8_lossy(&stdout_bytes).into_owned()))
}

fn session_from_output(stdout: &str) -> Result<AuthSession, String> {
    let json_line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("AUTH_COOKIES_JSON:"))
        .ok_or_else(|| "ログインCookieを受信できませんでした。".to_string())?;

    let cookies: Vec<StoredCookie> =
        serde_json::from_str(json_line).map_err(|e| format!("Cookie解析失敗: {e}"))?;

    let session = AuthSession {
        cookies,
        updated_at: chrono::Local::now().to_rfc3339(),
    };
    if !session.is_logged_in() {
        return Err("必要な認証Cookie (SAPISID/SID) を取得できませんでした。".to_string());
    }
    Ok(session)
}

/// ログイン画面を出し、完了後の Cookie を回収する。ログインはプロファイルに残る。
pub fn run_login(job: Option<&ChildJobObject>, profile: &Path) -> Result<AuthSession, String> {
    let (code, stdout) = run_helper(job, profile, false, Duration::from_secs(15 * 60))?;
    if code != Some(0) {
        return Err("ログインがキャンセルされたか完了しませんでした。".to_string());
    }
    session_from_output(&stdout)
}

/// 画面を出さずに、残してあるログインから新しい Cookie を取る。`Ok(None)` はログイン切れ。
pub fn refresh_login(
    job: Option<&ChildJobObject>,
    profile: &Path,
) -> Result<Option<AuthSession>, String> {
    let (code, stdout) = run_helper(job, profile, true, Duration::from_secs(60))?;
    match code {
        Some(0) => session_from_output(&stdout).map(Some),
        Some(2) => Ok(None),
        _ => Err("ログインの更新ができませんでした。".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sapisid_hash_format() {
        let session = AuthSession {
            cookies: vec![
                StoredCookie {
                    name: "SAPISID".into(),
                    value: "test_sapisid".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: false,
                    secure: true,
                },
                StoredCookie {
                    name: "SID".into(),
                    value: "test_sid".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: true,
                    secure: true,
                },
            ],
            updated_at: String::new(),
        };
        assert!(session.is_logged_in());
        let auth = session.authorization_header("https://www.youtube.com").unwrap();
        assert!(auth.starts_with("SAPISIDHASH "));
        assert_eq!(auth.split('_').nth(1).unwrap().len(), 40);
    }

    #[test]
    fn google_com_cookies_do_not_override_youtube_cookies() {
        let session = AuthSession {
            cookies: vec![
                StoredCookie {
                    name: "HSID".into(),
                    value: "google_hsid".into(),
                    domain: ".google.com".into(),
                    path: "/".into(),
                    http_only: true,
                    secure: false,
                },
                StoredCookie {
                    name: "SAPISID".into(),
                    value: "google_sapisid".into(),
                    domain: ".google.com".into(),
                    path: "/".into(),
                    http_only: false,
                    secure: true,
                },
                StoredCookie {
                    name: "HSID".into(),
                    value: "yt_hsid".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: true,
                    secure: false,
                },
                StoredCookie {
                    name: "SAPISID".into(),
                    value: "yt_sapisid".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: false,
                    secure: true,
                },
                StoredCookie {
                    name: "SID".into(),
                    value: "yt_sid".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: false,
                    secure: true,
                },
            ],
            updated_at: String::new(),
        };
        assert_eq!(session.sapisid(), Some("yt_sapisid"));
        let hdr = session.cookie_header();
        assert!(hdr.contains("HSID=yt_hsid"));
        assert!(!hdr.contains("google_hsid"));
        assert!(!hdr.contains("google_sapisid"));
    }

    #[test]
    fn netscape_txt_filters_non_youtube_and_control_chars() {
        let session = AuthSession {
            cookies: vec![
                StoredCookie {
                    name: "SID".into(),
                    value: "good_sid".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: true,
                    secure: true,
                },
                StoredCookie {
                    name: "EVIL".into(),
                    value: "steal_me".into(),
                    domain: ".evil.com".into(),
                    path: "/".into(),
                    http_only: false,
                    secure: true,
                },
                StoredCookie {
                    name: "INJECT".into(),
                    value: "bad\tline\nfake".into(),
                    domain: ".youtube.com".into(),
                    path: "/".into(),
                    http_only: false,
                    secure: true,
                },
            ],
            updated_at: String::new(),
        };
        let txt = session.to_netscape_txt();
        assert!(txt.contains("good_sid"));
        assert!(!txt.contains("evil.com"));
        assert!(!txt.contains("steal_me"));
        assert!(!txt.contains("INJECT"));
        assert!(!txt.contains("bad\tline"));
    }

    #[test]
    fn keep_alive_schedule() {
        let t = Instant::now();
        let mut keep = KeepAlive::default();
        assert!(keep.due(t, false), "起動直後は更新する");
        keep.started(t);
        assert!(!keep.due(t + Duration::from_secs(60), false));
        assert!(keep.due(t + REFRESH_EVERY, false));
        assert!(!keep.due(t + Duration::from_secs(60), true));
        assert!(keep.due(t + REFRESH_WHEN_REJECTED, true));
        keep.stop();
        assert!(!keep.due(t + REFRESH_EVERY * 2, true));
        assert!(!KeepAlive::just_logged_in(t).due(t, false));
    }

    #[test]
    fn logout_removes_the_login_profile() {
        let dir = std::env::temp_dir().join(format!("yh_auth_test_{}", std::process::id()));
        std::fs::create_dir_all(login_profile_dir(&dir).join("sub")).unwrap();
        std::fs::write(session_file_path(&dir), b"x").unwrap();
        assert!(clear_session(&dir));
        assert!(!login_profile_dir(&dir).exists() && !session_file_path(&dir).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn first_refresh_waits_after_startup_unless_rejected() {
        let now = Instant::now();
        let k = KeepAlive::after_startup(now);
        assert!(!k.due(now, false));
        assert!(k.due(now + STARTUP_DELAY, false));
        assert!(k.due(now, true));
    }
}
