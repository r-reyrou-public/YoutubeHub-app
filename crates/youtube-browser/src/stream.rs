use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::auth::AuthSession;
use crate::innertube::InnerTubeClient;
use crate::win::{ChildJobObject, find_companion_file};

#[derive(Debug, Clone)]
pub struct QualityOption {
    pub height: u32,
    pub label: String,
    pub video_url: String,
    pub audio_url: Option<String>,
    pub is_muxed: bool,
}

#[derive(Debug, Clone)]
pub struct SubtitleTrack {
    pub lang: String,
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub video_id: String,
    pub title: String,
    pub duration_secs: u64,
    pub is_live: bool,
    pub qualities: Vec<QualityOption>,
    pub subtitles: Vec<SubtitleTrack>,
}

impl ResolvedStream {
    pub fn pick_quality(&self, preferred_height: u32) -> Option<&QualityOption> {
        // preferred_height 以下で最大の解像度を優先。無ければ最小解像度。
        self.qualities
            .iter()
            .filter(|q| q.height <= preferred_height)
            .max_by_key(|q| q.height)
            .or_else(|| self.qualities.iter().min_by_key(|q| q.height))
    }
}

struct TempCookieGuard(Option<PathBuf>);

impl Drop for TempCookieGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[derive(Debug, Deserialize)]
struct YtDlpJson {
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    is_live: Option<bool>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    formats: Vec<YtDlpFormat>,
    #[serde(default)]
    subtitles: BTreeMap<String, Vec<YtDlpSub>>,
    #[serde(default)]
    automatic_captions: BTreeMap<String, Vec<YtDlpSub>>,
}

#[derive(Debug, Deserialize)]
struct YtDlpFormat {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    ext: Option<String>,
    #[serde(default)]
    vcodec: Option<String>,
    #[serde(default)]
    acodec: Option<String>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    fps: Option<f64>,
    #[serde(default)]
    abr: Option<f64>,
    #[serde(default)]
    tbr: Option<f64>,
    #[serde(default)]
    protocol: Option<String>,
    #[serde(default)]
    format_note: Option<String>,
    #[serde(default)]
    format_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct YtDlpSub {
    #[serde(default)]
    ext: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

const EJS_WORKER_SCRIPT: &str = r#"
const fs = require('fs');
const vm = require('vm');
const readline = require('readline');
const libCode = fs.readFileSync(process.argv[1], 'utf8');
const coreCode = fs.readFileSync(process.argv[2], 'utf8');
vm.runInThisContext(libCode);
vm.runInThisContext('const { meriyah, astring } = lib;');
vm.runInThisContext(coreCode);
const players = new Map();
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on('line', (line) => {
  if (!line) return;
  try {
    const req = JSON.parse(line);
    if (req.cmd === 'has') {
      process.stdout.write(JSON.stringify({ ok: true, has: players.has(req.player_id) }) + '\n');
    } else if (req.cmd === 'load_preprocessed') {
      const fn = { n: null, sig: null };
      Function('_result', req.code)(fn);
      players.set(req.player_id, fn);
      process.stdout.write(JSON.stringify({ ok: true }) + '\n');
    } else if (req.cmd === 'preprocess') {
      const out = jsc({ type: 'player', player: req.player_js, output_preprocessed: true, requests: [] });
      if (!out || !out.preprocessed_player) throw new Error('missing preprocessed_player');
      const fn = { n: null, sig: null };
      Function('_result', out.preprocessed_player)(fn);
      players.set(req.player_id, fn);
      process.stdout.write(JSON.stringify({ ok: true, code: out.preprocessed_player }) + '\n');
    } else if (req.cmd === 'solve') {
      const fn = players.get(req.player_id);
      if (!fn) throw new Error('player not loaded: ' + req.player_id);
      const nOut = {};
      if (Array.isArray(req.n) && req.n.length > 0) {
        if (!fn.n) throw new Error('missing n solver');
        for (const x of req.n) nOut[x] = fn.n(x);
      }
      const sigOut = {};
      if (Array.isArray(req.sig) && req.sig.length > 0) {
        if (!fn.sig) throw new Error('missing sig solver');
        for (const x of req.sig) sigOut[x] = fn.sig(x);
      }
      process.stdout.write(JSON.stringify({ ok: true, n: nOut, sig: sigOut }) + '\n');
    } else {
      process.stdout.write(JSON.stringify({ ok: false, error: 'unknown cmd' }) + '\n');
    }
  } catch (e) {
    process.stdout.write(JSON.stringify({ ok: false, error: String(e && e.message ? e.message : e) }) + '\n');
  }
});
"#;

struct EjsWorkerProcess {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Result<String, String>>,
}

impl Drop for EjsWorkerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl EjsWorkerProcess {
    fn spawn(job: Option<&ChildJobObject>) -> Result<Self, String> {
        let node_exe = find_node_executable()
            .ok_or_else(|| "node.exe が見つかりません".to_string())?;
        let lib_js = find_companion_file(&[
            "yt-dlp/_internal/yt_dlp_ejs/yt/solver/lib.min.js",
            "_internal/yt_dlp_ejs/yt/solver/lib.min.js",
        ])
        .ok_or_else(|| "yt_dlp_ejs lib.min.js が見つかりません".to_string())?;
        let core_js = find_companion_file(&[
            "yt-dlp/_internal/yt_dlp_ejs/yt/solver/core.min.js",
            "_internal/yt_dlp_ejs/yt/solver/core.min.js",
        ])
        .ok_or_else(|| "yt_dlp_ejs core.min.js が見つかりません".to_string())?;

        let mut cmd = Command::new(node_exe);
        cmd.arg("-e")
            .arg(EJS_WORKER_SCRIPT)
            .arg(lib_js)
            .arg(core_js)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("EJS worker 起動失敗: {e}"))?;
        if let Some(j) = job {
            j.assign_child(&child);
        }
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "EJS worker stdin 取得失敗".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "EJS worker stdout 取得失敗".to_string())?;

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) => {
                        let _ = tx.send(Err("EJS worker closed stdout".to_string()));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(format!("EJS worker read error: {e}")));
                        break;
                    }
                }
            }
        });

        Ok(Self { child, stdin, rx })
    }

    fn request(&mut self, payload: &Value) -> Result<Value, String> {
        let mut line = serde_json::to_string(payload)
            .map_err(|e| format!("JSON serialize error: {e}"))?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("EJS worker write error: {e}"))?;

        let resp_line = self
            .rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => "EJS worker timeout (15s)".to_string(),
                mpsc::RecvTimeoutError::Disconnected => "EJS worker disconnected".to_string(),
            })??;

        let val: Value = serde_json::from_str(resp_line.trim())
            .map_err(|e| format!("EJS worker JSON error: {e}"))?;
        if val.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            let err = val
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown worker error");
            return Err(err.to_string());
        }
        Ok(val)
    }
}

pub struct FastStreamResolver {
    innertube: Arc<InnerTubeClient>,
    data_dir: PathBuf,
    job: Option<Arc<ChildJobObject>>,
    worker: Mutex<Option<EjsWorkerProcess>>,
}

impl FastStreamResolver {
    pub fn new(
        innertube: Arc<InnerTubeClient>,
        data_dir: PathBuf,
        job: Option<Arc<ChildJobObject>>,
    ) -> Self {
        Self {
            innertube,
            data_dir,
            job,
            worker: Mutex::new(None),
        }
    }

    /// アプリ起動直後に InnerTube 設定と EJS プレイヤー関数を事前ロードしておく
    pub fn warmup(&self) {
        if let Ok((js_url, _)) = self.innertube.player_js_info() {
            if !js_url.is_empty() {
                let _ = self.ensure_player_loaded(&js_url);
            }
        }
    }

    /// 映像と音声の先頭を少しだけ読んで捨てる（先読み用）。配信元が初めて出す動画は、
    /// 開くのに 0.6〜1.9 秒かかるが、一度読まれていると 0.2 秒ほどになる。
    pub fn warm(&self, stream: &ResolvedStream, preferred_height: u32) {
        let Some(q) = stream.pick_quality(preferred_height) else {
            return;
        };
        let Ok(http) = reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(10)).build() else {
            return;
        };
        std::thread::scope(|scope| {
            for url in [Some(&q.video_url), q.audio_url.as_ref()].into_iter().flatten() {
                let http = &http;
                scope.spawn(move || {
                    let _ = http.get(url).header("Range", "bytes=0-262143").send().and_then(|r| r.bytes());
                });
            }
        });
    }

    pub fn resolve(&self, video_id: &str) -> Result<ResolvedStream, String> {
        // 1. 高速ダイレクト経路 (InnerTube API + 常駐 Node yt_dlp_ejs ワーカー)
        match self.resolve_via_innertube(video_id) {
            Ok(stream) => return Ok(stream),
            // yt-dlp は数秒かかるので、落ちた理由を残す
            Err(e) => crate::playback_log::write(&self.data_dir, &format!("{video_id} yt-dlp へ切替: {e}")),
        }

        // 2. フォールバック (--onedir yt-dlp + cache-dir)
        let session = self.innertube.current_session();
        let cache_dir = self.data_dir.join("ytdlp_cache");
        resolve_video_stream_with_cache(video_id, &session, self.job.as_deref(), Some(&cache_dir))
    }

    fn resolve_via_innertube(&self, video_id: &str) -> Result<ResolvedStream, String> {
        let (js_url, sts) = self
            .innertube
            .player_js_info()
            .map_err(|e| format!("player config error: {e}"))?;

        let mut last_err = String::new();
        for (cname, cver, cid) in [
            ("WEB_CREATOR", "1.20251101.00.00", "62"),
            ("MWEB", "2.20251101.01.00", "2"),
        ] {
            match self
                .innertube
                .fetch_player_with_client(video_id, cname, cver, cid, sts)
            {
                Ok(val) => {
                    match self.parse_innertube_player_response(video_id, &val, &js_url) {
                        Ok(stream) => return Ok(stream),
                        Err(e) => last_err = e,
                    }
                }
                Err(e) => last_err = e.to_string(),
            }
        }
        Err(last_err)
    }

    fn parse_innertube_player_response(
        &self,
        video_id: &str,
        val: &Value,
        js_url: &str,
    ) -> Result<ResolvedStream, String> {
        let status = val
            .pointer("/playabilityStatus/status")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if status != "OK" {
            let reason = val
                .pointer("/playabilityStatus/reason")
                .and_then(|v| v.as_str())
                .unwrap_or(status);
            return Err(format!("playability={status}: {reason}"));
        }

        let title = val
            .pointer("/videoDetails/title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let duration_secs = val
            .pointer("/videoDetails/lengthSeconds")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let is_live = val
            .pointer("/videoDetails/isLiveContent")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || val
                .pointer("/videoDetails/isLive")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

        let subtitles = parse_innertube_captions(val);

        if is_live {
            if let Some(hls) = val
                .pointer("/streamingData/hlsManifestUrl")
                .and_then(|v| v.as_str())
            {
                return Ok(ResolvedStream {
                    video_id: video_id.to_string(),
                    title,
                    duration_secs,
                    is_live: true,
                    qualities: vec![QualityOption {
                        height: 1080,
                        label: "LIVE".to_string(),
                        video_url: hls.to_string(),
                        audio_url: None,
                        is_muxed: true,
                    }],
                    subtitles,
                });
            }
        }

        let Some(streaming) = val.get("streamingData") else {
            return Err("streamingData missing".to_string());
        };

        struct RawFormat<'a> {
            obj: &'a Value,
            base_url: String,
            sig_param: String,
            raw_sig: Option<String>,
            raw_n: Option<String>,
            is_muxed: bool,
        }

        let mut raw_formats = Vec::new();
        let mut n_challenges = Vec::new();
        let mut n_seen = HashSet::new();
        let mut sig_challenges = Vec::new();
        let mut sig_seen = HashSet::new();

        for (arr_key, is_muxed) in [("formats", true), ("adaptiveFormats", false)] {
            if let Some(arr) = streaming.get(arr_key).and_then(|v| v.as_array()) {
                for fmt in arr {
                    if let Some(u) = fmt.get("url").and_then(|v| v.as_str()) {
                        let raw_n = extract_query_param(u, "n");
                        if let Some(ref n) = raw_n {
                            if n_seen.insert(n.clone()) {
                                n_challenges.push(n.clone());
                            }
                        }
                        raw_formats.push(RawFormat {
                            obj: fmt,
                            base_url: u.to_string(),
                            sig_param: String::new(),
                            raw_sig: None,
                            raw_n,
                            is_muxed,
                        });
                    } else if let Some(sc) = fmt
                        .get("signatureCipher")
                        .or_else(|| fmt.get("cipher"))
                        .and_then(|v| v.as_str())
                    {
                        if let Some((u, sp, s)) = parse_signature_cipher(sc) {
                            let raw_n = extract_query_param(&u, "n");
                            if let Some(ref n) = raw_n {
                                if n_seen.insert(n.clone()) {
                                    n_challenges.push(n.clone());
                                }
                            }
                            if sig_seen.insert(s.clone()) {
                                sig_challenges.push(s.clone());
                            }
                            raw_formats.push(RawFormat {
                                obj: fmt,
                                base_url: u,
                                sig_param: sp,
                                raw_sig: Some(s),
                                raw_n,
                                is_muxed,
                            });
                        }
                    }
                }
            }
        }

        if raw_formats.is_empty() {
            return Err("no direct or cipher formats".to_string());
        }

        let (solved_n, solved_sig) = if !n_challenges.is_empty() || !sig_challenges.is_empty() {
            if js_url.is_empty() {
                return Err("jsUrl missing for challenge solve".to_string());
            }
            self.solve_challenges(js_url, &n_challenges, &sig_challenges)?
        } else {
            (HashMap::new(), HashMap::new())
        };

        let mut parsed_formats = Vec::with_capacity(raw_formats.len());
        for rf in raw_formats {
            let mut url = rf.base_url;
            if let Some(orig_n) = rf.raw_n {
                if let Some(new_n) = solved_n.get(&orig_n) {
                    url = replace_query_param(&url, "n", new_n);
                }
            }
            if let Some(orig_s) = rf.raw_sig {
                let new_s = solved_sig
                    .get(&orig_s)
                    .ok_or_else(|| "missing solved signature".to_string())?;
                let sp = if rf.sig_param.is_empty() {
                    "signature"
                } else {
                    rf.sig_param.as_str()
                };
                let sep = if url.contains('?') { '&' } else { '?' };
                url.push(sep);
                url.push_str(sp);
                url.push('=');
                url.push_str(&url_encode_component(new_s));
            }

            let mime = rf
                .obj
                .get("mimeType")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let (ext, vcodec, acodec) = parse_mime_codecs(mime, rf.is_muxed);
            let height = rf
                .obj
                .get("height")
                .and_then(|v| v.as_u64())
                .map(|h| h as u32);
            let fps = rf.obj.get("fps").and_then(|v| v.as_f64());
            let bitrate_kbps = rf
                .obj
                .get("averageBitrate")
                .or_else(|| rf.obj.get("bitrate"))
                .and_then(|v| v.as_f64())
                .map(|b| b / 1000.0);

            let is_audio_only = vcodec.as_deref() == Some("none");
            let audio_note = rf
                .obj
                .pointer("/audioTrack/displayName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    rf.obj
                        .pointer("/audioTrack/audioIsDefault")
                        .and_then(|v| v.as_bool())
                        .and_then(|d| if d { Some("original".to_string()) } else { None })
                });
            let format_id = rf
                .obj
                .get("itag")
                .and_then(|v| v.as_u64())
                .map(|n| n.to_string());
            parsed_formats.push(YtDlpFormat {
                url: Some(url),
                ext,
                vcodec,
                acodec,
                height,
                fps,
                abr: if is_audio_only { bitrate_kbps } else { None },
                tbr: bitrate_kbps,
                protocol: Some("https".to_string()),
                format_note: audio_note,
                format_id,
            });
        }

        let synthetic = YtDlpJson {
            title,
            duration: Some(duration_secs as f64),
            is_live: Some(is_live),
            url: None,
            formats: parsed_formats,
            subtitles: BTreeMap::new(),
            automatic_captions: BTreeMap::new(),
        };

        let mut stream = build_resolved_stream(video_id, synthetic)?;
        stream.subtitles = subtitles;
        Ok(stream)
    }

    fn ensure_player_loaded(&self, js_url: &str) -> Result<String, String> {
        let player_id = extract_player_id(js_url);
        let js_url = &solvable_player_url(js_url);
        let cache_dir = self.data_dir.join("ytdlp_cache");
        let cache_file = cache_dir.join(format!("ejs_{player_id}_es6.js"));

        // 1. Check if already in worker memory
        {
            let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(EjsWorkerProcess::spawn(self.job.as_deref())?);
            }
            if let Some(worker) = guard.as_mut() {
                match worker.request(&serde_json::json!({
                    "cmd": "has",
                    "player_id": player_id,
                })) {
                    Ok(resp) => {
                        if resp.get("has").and_then(|v| v.as_bool()) == Some(true) {
                            return Ok(player_id);
                        }
                    }
                    Err(_) => {
                        *guard = None;
                    }
                }
            }
        }

        // 2. Try loading preprocessed player JS from disk cache
        if let Ok(cached_code) = std::fs::read_to_string(&cache_file) {
            if !cached_code.is_empty() {
                let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
                if guard.is_none() {
                    *guard = Some(EjsWorkerProcess::spawn(self.job.as_deref())?);
                }
                if let Some(worker) = guard.as_mut() {
                    if worker
                        .request(&serde_json::json!({
                            "cmd": "load_preprocessed",
                            "player_id": player_id,
                            "code": cached_code,
                        }))
                        .is_ok()
                    {
                        return Ok(player_id);
                    }
                    *guard = None;
                }
            }
        }

        // 3. Download base.js and preprocess via yt_dlp_ejs once, then cache on disk
        let base_js = self
            .innertube
            .fetch_url_text(js_url)
            .map_err(|e| format!("player.js download failed: {e}"))?;

        let preprocessed_code = {
            let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(EjsWorkerProcess::spawn(self.job.as_deref())?);
            }
            let worker = guard
                .as_mut()
                .ok_or_else(|| "EJS worker unavailable".to_string())?;
            let resp = match worker.request(&serde_json::json!({
                "cmd": "preprocess",
                "player_id": player_id,
                "player_js": base_js,
            })) {
                Ok(r) => r,
                Err(_) => {
                    *guard = None;
                    *guard = Some(EjsWorkerProcess::spawn(self.job.as_deref())?);
                    let worker = guard
                        .as_mut()
                        .ok_or_else(|| "EJS worker unavailable".to_string())?;
                    match worker.request(&serde_json::json!({
                        "cmd": "preprocess",
                        "player_id": player_id,
                        "player_js": base_js,
                    })) {
                        Ok(r) => r,
                        Err(e) => {
                            *guard = None;
                            return Err(e);
                        }
                    }
                }
            };
            resp.get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };

        if !preprocessed_code.is_empty() {
            let _ = std::fs::create_dir_all(&cache_dir);
            let _ = std::fs::write(&cache_file, preprocessed_code);
        }

        Ok(player_id)
    }

    fn solve_challenges(
        &self,
        js_url: &str,
        n_list: &[String],
        sig_list: &[String],
    ) -> Result<(HashMap<String, String>, HashMap<String, String>), String> {
        let mut last_err = String::new();
        let mut resp_opt = None;
        for _attempt in 0..2 {
            let player_id = self.ensure_player_loaded(js_url)?;
            let req = serde_json::json!({
                "cmd": "solve",
                "player_id": player_id,
                "n": n_list,
                "sig": sig_list,
            });
            let mut guard = self.worker.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(worker) = guard.as_mut() {
                match worker.request(&req) {
                    Ok(r) => {
                        resp_opt = Some(r);
                        break;
                    }
                    Err(e) => {
                        last_err = e;
                        *guard = None;
                    }
                }
            }
        }
        let resp = resp_opt.ok_or_else(|| {
            if last_err.is_empty() {
                "EJS worker unavailable".to_string()
            } else {
                last_err
            }
        })?;

        let mut n_map = HashMap::new();
        if let Some(obj) = resp.get("n").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    n_map.insert(k.clone(), s.to_string());
                }
            }
        }
        let mut sig_map = HashMap::new();
        if let Some(obj) = resp.get("sig").and_then(|v| v.as_object()) {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    sig_map.insert(k.clone(), s.to_string());
                }
            }
        }
        Ok((n_map, sig_map))
    }
}

fn resolve_video_stream_with_cache(
    video_id: &str,
    session: &AuthSession,
    job: Option<&ChildJobObject>,
    cache_dir: Option<&Path>,
) -> Result<ResolvedStream, String> {
    let ytdlp_path = find_companion_file(&["yt-dlp/yt-dlp.exe", "yt-dlp.exe", "yt-dlp"])
        .ok_or_else(|| {
            "yt-dlp.exe が見つかりません。tools/fetch_deps.ps1 を実行するか bin/ に配置してください。"
                .to_string()
        })?;

    let js_runtimes = detect_js_runtimes();

    // 高速クライアント引数 -> 失敗時はデフォルト引数へフォールバック
    const FAST_EXTRACTOR_ARGS: &str =
        "youtube:player_client=tv,web_creator;player_skip=webpage,configs";

    if session.is_logged_in() {
        if let Ok(stream) = resolve_with_options(
            &ytdlp_path,
            video_id,
            Some(session),
            &js_runtimes,
            job,
            cache_dir,
            Some(FAST_EXTRACTOR_ARGS),
        ) {
            return Ok(stream);
        }
        match resolve_with_options(
            &ytdlp_path,
            video_id,
            Some(session),
            &js_runtimes,
            job,
            cache_dir,
            None,
        ) {
            Ok(stream) => return Ok(stream),
            Err(first_err) => {
                if let Ok(stream) = resolve_with_options(
                    &ytdlp_path,
                    video_id,
                    None,
                    &js_runtimes,
                    job,
                    cache_dir,
                    None,
                ) {
                    return Ok(stream);
                }
                return Err(first_err);
            }
        }
    }

    if let Ok(stream) = resolve_with_options(
        &ytdlp_path,
        video_id,
        None,
        &js_runtimes,
        job,
        cache_dir,
        Some(FAST_EXTRACTOR_ARGS),
    ) {
        return Ok(stream);
    }
    resolve_with_options(
        &ytdlp_path,
        video_id,
        None,
        &js_runtimes,
        job,
        cache_dir,
        None,
    )
}

fn resolve_with_options(
    ytdlp_path: &Path,
    video_id: &str,
    session: Option<&AuthSession>,
    js_runtimes: &[String],
    job: Option<&ChildJobObject>,
    cache_dir: Option<&Path>,
    extractor_args: Option<&str>,
) -> Result<ResolvedStream, String> {
    let mut cookie_guard = TempCookieGuard(None);
    let mut cmd = Command::new(ytdlp_path);
    cmd.arg("-J")
        .arg("--no-playlist")
        .arg("--no-warnings")
        .arg("--skip-download")
        .arg("--ignore-no-formats-error");

    if let Some(dir) = cache_dir {
        let _ = std::fs::create_dir_all(dir);
        cmd.arg("--cache-dir").arg(dir);
    }

    if let Some(ea) = extractor_args {
        cmd.arg("--extractor-args").arg(ea);
    }

    for rt in js_runtimes {
        cmd.arg("--js-runtimes").arg(rt);
    }

    if let Some(s) = session.filter(|s| s.is_logged_in()) {
        static COOKIE_SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = COOKIE_SEQ.fetch_add(1, Ordering::Relaxed);
        let cookie_file =
            std::env::temp_dir().join(format!("yb_cookies_{}_{}.txt", std::process::id(), seq));
        if std::fs::write(&cookie_file, s.to_netscape_txt()).is_ok() {
            cmd.arg("--cookies").arg(&cookie_file);
            cookie_guard = TempCookieGuard(Some(cookie_file));
        }
    }

    cmd.arg("--")
        .arg(format!("https://www.youtube.com/watch?v={video_id}"));
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("yt-dlp の起動に失敗しました: {e}"))?;
    if let Some(j) = job {
        j.assign_child(&child);
    }

    let output = child
        .wait_with_output()
        .map_err(|e| format!("yt-dlp の待機エラー: {e}"))?;
    drop(cookie_guard);

    let err_txt = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if !output.status.success() {
        return Err(format!("ストリーム解決に失敗しました: {err_txt}"));
    }

    parse_ytdlp_json(video_id, &output.stdout).map_err(|e| {
        if err_txt.is_empty() {
            e
        } else {
            format!("{e} ({err_txt})")
        }
    })
}

fn find_node_executable() -> Option<PathBuf> {
    let mut extra_roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                extra_roots.push(PathBuf::from(val));
            }
        }
    }
    find_companion_file(&["node.exe", "node"]).or_else(|| {
        extra_roots
            .iter()
            .map(|r| r.join(r"nodejs\node.exe"))
            .find(|p| p.is_file())
    })
}

fn detect_js_runtimes() -> Vec<String> {
    let candidates: &[(&str, &[&str], &[&str])] = &[
        ("deno", &["deno.exe", "deno"], &[r".deno\bin\deno.exe"]),
        ("node", &["node.exe", "node"], &[r"nodejs\node.exe"]),
        ("bun", &["bun.exe", "bun"], &[r".bun\bin\bun.exe"]),
        ("quickjs", &["qjs.exe", "qjs", "quickjs.exe", "quickjs"], &[]),
    ];

    let mut extra_roots: Vec<PathBuf> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            if !val.is_empty() {
                extra_roots.push(PathBuf::from(val));
            }
        }
    }

    let mut runtimes = Vec::new();
    for (name, bin_names, rel_paths) in candidates {
        let found = find_companion_file(bin_names).or_else(|| {
            extra_roots.iter().find_map(|root| {
                rel_paths
                    .iter()
                    .map(|rel| root.join(rel))
                    .find(|p| p.is_file())
            })
        });
        if let Some(path) = found {
            runtimes.push(format!("{name}:{}", path.display()));
        }
    }
    runtimes
}

fn parse_ytdlp_json(video_id: &str, json_bytes: &[u8]) -> Result<ResolvedStream, String> {
    let parsed: YtDlpJson =
        serde_json::from_slice(json_bytes).map_err(|e| format!("yt-dlp JSON 解析エラー: {e}"))?;
    build_resolved_stream(video_id, parsed)
}

fn build_resolved_stream(video_id: &str, parsed: YtDlpJson) -> Result<ResolvedStream, String> {
    let is_live = parsed.is_live.unwrap_or(false);
    let duration_secs = parsed.duration.unwrap_or(0.0).max(0.0) as u64;

    // 最適な音声ストリームを選ぶ (HTTPS のオリジナル音声 m4a / opus を優先)
    let is_original_audio = |f: &YtDlpFormat| -> u8 {
        let note = f
            .format_note
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        let fid = f.format_id.as_deref().unwrap_or("");
        if note.contains("original") || note.contains("default") || f.format_note.as_deref().unwrap_or("").contains("オリジナル") {
            2
        } else if note.is_empty() && !fid.contains("-drc") {
            1
        } else {
            0
        }
    };
    let best_audio = parsed
        .formats
        .iter()
        .filter(|f| {
            f.url.is_some()
                && f.vcodec.as_deref().unwrap_or("none") == "none"
                && f.acodec.as_deref().unwrap_or("none") != "none"
                && !is_storyboard(f)
        })
        .max_by(|a, b| {
            let ha = a.protocol.as_deref() == Some("https");
            let hb = b.protocol.as_deref() == Some("https");
            ha.cmp(&hb)
                .then_with(|| is_original_audio(a).cmp(&is_original_audio(b)))
                .then_with(|| {
                    let sa = a.abr.or(a.tbr).unwrap_or(0.0);
                    let sb = b.abr.or(b.tbr).unwrap_or(0.0);
                    sa.partial_cmp(&sb).unwrap_or(std::cmp::Ordering::Equal)
                })
        })
        .and_then(|f| f.url.clone());

    let mut by_height: BTreeMap<u32, (i32, QualityOption)> = BTreeMap::new();

    for f in &parsed.formats {
        let Some(url) = f.url.as_ref() else {
            continue;
        };
        if is_storyboard(f) {
            continue;
        }
        let vcodec = f.vcodec.as_deref().unwrap_or("none");
        let acodec = f.acodec.as_deref().unwrap_or("none");
        if vcodec == "none" {
            continue;
        }
        let Some(height) = f.height else {
            continue;
        };
        if height < 144 {
            continue;
        }
        let is_muxed = acodec != "none";
        let audio_url = if is_muxed { None } else { best_audio.clone() };
        // Separate high-quality video needs an audio stream unless it's muxed
        if !is_muxed && audio_url.is_none() {
            continue;
        }

        let fps = f.fps.unwrap_or(30.0);
        let label = if fps > 45.0 {
            format!("{height}p60")
        } else {
            format!("{height}p")
        };

        let score = format_preference_score(f, is_muxed);
        let replace = by_height
            .get(&height)
            .is_none_or(|(existing_score, _)| score > *existing_score);
        if replace {
            by_height.insert(
                height,
                (
                    score,
                    QualityOption {
                        height,
                        label,
                        video_url: url.clone(),
                        audio_url,
                        is_muxed,
                    },
                ),
            );
        }
    }

    if by_height.is_empty() {
        if let Some(u) = parsed.url {
            by_height.insert(
                720,
                (
                    0,
                    QualityOption {
                        height: 720,
                        label: "Auto".to_string(),
                        video_url: u,
                        audio_url: None,
                        is_muxed: true,
                    },
                ),
            );
        }
    }

    if by_height.is_empty() {
        return Err("再生可能なストリームURLが見つかりませんでした。".to_string());
    }

    let mut qualities: Vec<QualityOption> = by_height.into_values().map(|(_, q)| q).collect();
    qualities.sort_by(|a, b| b.height.cmp(&a.height));

    let mut subtitles = Vec::new();
    for (lang, tracks) in parsed
        .subtitles
        .iter()
        .chain(parsed.automatic_captions.iter())
    {
        if !(lang.starts_with("ja") || lang.starts_with("en")) {
            continue;
        }
        if let Some(t) = tracks
            .iter()
            .find(|x| x.ext.as_deref() == Some("vtt") && x.url.is_some())
            .or_else(|| tracks.iter().find(|x| x.url.is_some()))
        {
            if let Some(u) = &t.url {
                let label = t.name.clone().unwrap_or_else(|| lang.clone());
                if !subtitles.iter().any(|s: &SubtitleTrack| s.lang == *lang) {
                    subtitles.push(SubtitleTrack {
                        lang: lang.clone(),
                        label,
                        url: u.clone(),
                    });
                }
            }
        }
    }

    Ok(ResolvedStream {
        video_id: video_id.to_string(),
        title: parsed.title,
        duration_secs,
        is_live,
        qualities,
        subtitles,
    })
}

fn is_storyboard(f: &YtDlpFormat) -> bool {
    f.protocol.as_deref() == Some("mhtml") || f.ext.as_deref() == Some("mhtml")
}

fn format_preference_score(f: &YtDlpFormat, is_muxed: bool) -> i32 {
    let mut s = 0;
    if !is_muxed {
        s += 100;
    }
    let proto = f.protocol.as_deref().unwrap_or("");
    if proto == "https" {
        s += 40;
    }
    let ext = f.ext.as_deref().unwrap_or("");
    if ext == "mp4" {
        s += 30;
    } else if ext == "webm" {
        s += 20;
    }
    let vcodec = f.vcodec.as_deref().unwrap_or("");
    if vcodec.starts_with("avc1") {
        s += 15;
    } else if vcodec.starts_with("vp9") {
        s += 10;
    }
    if f.fps.unwrap_or(30.0) > 45.0 {
        s += 5;
    }
    s
}

fn parse_innertube_captions(val: &Value) -> Vec<SubtitleTrack> {
    let mut out = Vec::new();
    let Some(tracks) = val
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(|v| v.as_array())
    else {
        return out;
    };
    for t in tracks {
        let lang = t
            .get("languageCode")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !(lang.starts_with("ja") || lang.starts_with("en")) {
            continue;
        }
        let Some(base_url) = t.get("baseUrl").and_then(|v| v.as_str()) else {
            continue;
        };
        if out.iter().any(|s: &SubtitleTrack| s.lang == lang) {
            continue;
        }
        let label = t
            .pointer("/name/simpleText")
            .or_else(|| t.pointer("/name/runs/0/text"))
            .and_then(|v| v.as_str())
            .unwrap_or(&lang)
            .to_string();
        let vtt_url = if base_url.contains("fmt=") {
            base_url.to_string()
        } else if base_url.contains('?') {
            format!("{base_url}&fmt=vtt")
        } else {
            format!("{base_url}?fmt=vtt")
        };
        out.push(SubtitleTrack {
            lang,
            label,
            url: vtt_url,
        });
    }
    out
}

/// ページが指す版（`player_es6_tcl` など）は解読の関数を取り出せないことがある。
/// 同じ番号の `player_es6` は解読の結果が同じなので、そちらを読む。
fn solvable_player_url(js_url: &str) -> String {
    let id = extract_player_id(js_url);
    if js_url.contains(&format!("/s/player/{id}/")) {
        format!("/s/player/{id}/player_es6.vflset/en_US/base.js")
    } else {
        js_url.to_string()
    }
}

fn extract_player_id(js_url: &str) -> String {
    if let Some(rest) = js_url.split("/s/player/").nth(1) {
        if let Some(id) = rest.split('/').next() {
            let sanitized: String = id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !sanitized.is_empty() {
                return sanitized;
            }
        }
    }
    // Fallback stable hash
    let mut h: u64 = 0xcbf29ce484222325;
    for b in js_url.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("p_{h:016x}")
}

fn parse_signature_cipher(sc: &str) -> Option<(String, String, String)> {
    let mut s_val = None;
    let mut sp_val = "signature".to_string();
    let mut u_val = None;
    for part in sc.split('&') {
        if let Some(v) = part.strip_prefix("s=") {
            s_val = Some(url_decode(v));
        } else if let Some(v) = part.strip_prefix("sp=") {
            sp_val = url_decode(v);
        } else if let Some(v) = part.strip_prefix("url=") {
            u_val = Some(url_decode(v));
        }
    }
    Some((u_val?, sp_val, s_val?))
}

fn parse_mime_codecs(mime: &str, is_muxed: bool) -> (Option<String>, Option<String>, Option<String>) {
    let main = mime.split(';').next().unwrap_or("").trim();
    let (kind, sub) = main.split_once('/').unwrap_or((main, ""));
    let ext = match (kind, sub) {
        ("audio", "mp4") => Some("m4a".to_string()),
        (_, s) if !s.is_empty() => Some(s.to_string()),
        _ => None,
    };

    let codecs_str = mime
        .split("codecs=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap_or("");
    let codec_parts: Vec<&str> = codecs_str
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    if is_muxed {
        let vc = codec_parts.first().map(|s| (*s).to_string()).or_else(|| Some("unknown".to_string()));
        let ac = codec_parts.get(1).map(|s| (*s).to_string()).or_else(|| Some("unknown".to_string()));
        (ext, vc, ac)
    } else if kind == "audio" {
        let ac = codec_parts.first().map(|s| (*s).to_string()).or_else(|| Some("unknown".to_string()));
        (ext, Some("none".to_string()), ac)
    } else {
        let vc = codec_parts.first().map(|s| (*s).to_string()).or_else(|| Some("unknown".to_string()));
        (ext, vc, Some("none".to_string()))
    }
}

fn extract_query_param(url: &str, key: &str) -> Option<String> {
    let query = url.split('?').nth(1)?;
    for part in query.split('&') {
        if let Some((k, v)) = part.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn replace_query_param(url: &str, key: &str, new_val: &str) -> String {
    let Some((base, query)) = url.split_once('?') else {
        return url.to_string();
    };
    let encoded = url_encode_component(new_val);
    let mut replaced = false;
    let mut parts: Vec<String> = query
        .split('&')
        .map(|part| {
            if let Some((k, _)) = part.split_once('=') {
                if k == key {
                    replaced = true;
                    return format!("{key}={encoded}");
                }
            }
            part.to_string()
        })
        .collect();
    if !replaced {
        parts.push(format!("{key}={encoded}"));
    }
    format!("{base}?{}", parts.join("&"))
}

fn url_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push_str(&format!("{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ytdlp_json_prefers_https_avc1_over_m3u8_and_av01() {
        let json = br#"{
            "title": "Sample",
            "duration": 120.0,
            "is_live": false,
            "formats": [
                {"url": "https://example.com/sb.mhtml", "ext": "mhtml", "protocol": "mhtml"},
                {"url": "https://example.com/audio_hls.m3u8", "ext": "mp4", "protocol": "m3u8_native", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 256.0},
                {"url": "https://example.com/audio_https.m4a", "ext": "m4a", "protocol": "https", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 128.0},
                {"url": "https://example.com/1080_hls.m3u8", "ext": "mp4", "protocol": "m3u8_native", "vcodec": "avc1.64002A", "acodec": "none", "height": 1080, "fps": 60.0},
                {"url": "https://example.com/1080_avc1.mp4", "ext": "mp4", "protocol": "https", "vcodec": "avc1.64002A", "acodec": "none", "height": 1080, "fps": 60.0},
                {"url": "https://example.com/1080_av01.mp4", "ext": "mp4", "protocol": "https", "vcodec": "av01.0.09M.08", "acodec": "none", "height": 1080, "fps": 60.0}
            ]
        }"#;

        let resolved = parse_ytdlp_json("abc123", json).expect("should parse");
        assert_eq!(resolved.qualities.len(), 1);
        let q = &resolved.qualities[0];
        assert_eq!(q.height, 1080);
        assert_eq!(q.label, "1080p60");
        assert_eq!(q.video_url, "https://example.com/1080_avc1.mp4");
        assert_eq!(
            q.audio_url.as_deref(),
            Some("https://example.com/audio_https.m4a")
        );
    }

    #[test]
    fn parse_ytdlp_json_rejects_storyboard_only_formats() {
        let json = br#"{
            "title": "OnlyImages",
            "formats": [
                {"url": "https://example.com/sb.mhtml", "ext": "mhtml", "protocol": "mhtml"}
            ]
        }"#;
        let err = parse_ytdlp_json("abc123", json).unwrap_err();
        assert!(err.contains("再生可能なストリームURLが見つかりませんでした"));
    }

    #[test]
    fn query_param_replace_and_mime_codec_parsing() {
        let u = "https://rr1.googlevideo.com/videoplayback?expire=123&n=OLD_N_VAL&mime=video%2Fmp4";
        assert_eq!(extract_query_param(u, "n").as_deref(), Some("OLD_N_VAL"));
        let patched = replace_query_param(u, "n", "NEW+VAL");
        assert_eq!(
            patched,
            "https://rr1.googlevideo.com/videoplayback?expire=123&n=NEW%2BVAL&mime=video%2Fmp4"
        );
        assert_eq!(
            parse_mime_codecs("video/mp4; codecs=\"avc1.64002A\"", false),
            (
                Some("mp4".to_string()),
                Some("avc1.64002A".to_string()),
                Some("none".to_string())
            )
        );
        assert_eq!(
            parse_mime_codecs("audio/mp4; codecs=\"mp4a.40.2\"", false),
            (
                Some("m4a".to_string()),
                Some("none".to_string()),
                Some("mp4a.40.2".to_string())
            )
        );
        assert_eq!(
            extract_player_id("/s/player/fad7e4e9/player_es6.vflset/ja_JP/base.js"),
            "fad7e4e9"
        );
    }

    #[test]
    fn innertube_caption_and_cipher_parsing() {
        let sc = "s=ABCD1234&sp=sig&url=https%3A%2F%2Frr1.googlevideo.com%2Fvideoplayback%3Fn%3Dxyz";
        let (u, sp, s) = parse_signature_cipher(sc).unwrap();
        assert_eq!(u, "https://rr1.googlevideo.com/videoplayback?n=xyz");
        assert_eq!(sp, "sig");
        assert_eq!(s, "ABCD1234");

        let val = serde_json::json!({
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        {
                            "baseUrl": "https://www.youtube.com/api/timedtext?v=abc",
                            "languageCode": "ja",
                            "name": { "simpleText": "日本語" }
                        },
                        {
                            "baseUrl": "https://www.youtube.com/api/timedtext?v=abc&lang=fr",
                            "languageCode": "fr",
                            "name": { "simpleText": "French" }
                        }
                    ]
                }
            }
        });
        let subs = parse_innertube_captions(&val);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].lang, "ja");
        assert!(subs[0].url.ends_with("fmt=vtt"));
    }

    #[test]
    fn solving_uses_the_es6_player_of_the_same_id() {
        assert_eq!(
            solvable_player_url("/s/player/e03ac44d/player_es6_tcl.vflset/ja_JP/base.js"),
            "/s/player/e03ac44d/player_es6.vflset/en_US/base.js"
        );
        assert_eq!(solvable_player_url("other.js"), "other.js");
    }
    #[test]
    fn url_decode_preserves_plus_and_original_audio_beats_dubbed() {
        assert_eq!(url_decode("ABC+DEF%2F123%3D"), "ABC+DEF/123=");
        let json = br#"{
            "title": "MultiAudio",
            "formats": [
                {
                    "url": "https://example.com/audio_dubbed.m4a",
                    "ext": "m4a",
                    "vcodec": "none",
                    "acodec": "mp4a.40.2",
                    "abr": 128.0,
                    "protocol": "https",
                    "format_note": "English (dubbed)"
                },
                {
                    "url": "https://example.com/audio_orig.m4a",
                    "ext": "m4a",
                    "vcodec": "none",
                    "acodec": "mp4a.40.2",
                    "abr": 128.0,
                    "protocol": "https",
                    "format_note": "Japanese original"
                },
                {
                    "url": "https://example.com/1080.mp4",
                    "ext": "mp4",
                    "vcodec": "avc1.640028",
                    "acodec": "none",
                    "height": 1080,
                    "protocol": "https"
                }
            ]
        }"#;
        let parsed = parse_ytdlp_json("vid12345678", json).unwrap();
        assert_eq!(
            parsed.qualities[0].audio_url.as_deref(),
            Some("https://example.com/audio_orig.m4a")
        );
    }
}
