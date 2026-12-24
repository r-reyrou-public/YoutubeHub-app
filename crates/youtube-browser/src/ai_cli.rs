//! PC に入っている AI の CLI を使う。
//!
//! 渡す内容にはチャンネル名（他人が書いた文章）が含まれるので、CLI には
//! ファイル操作やコマンド実行をさせない指定を付け、空のフォルダで動かす。

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::model::AiProvider;
use crate::win::ChildJobObject;

const TIMEOUT: Duration = Duration::from_secs(240);
const PROMPT_FILE: &str = "prompt.txt";

/// CLI を使うプロバイダと、そのコマンド名。
pub const CLI_PROVIDERS: [(AiProvider, &str); 4] = [
    (AiProvider::ClaudeCli, "claude"),
    (AiProvider::CodexCli, "codex"),
    (AiProvider::GeminiCli, "gemini"),
    (AiProvider::GrokCli, "grok"),
];

pub fn command_name(provider: AiProvider) -> Option<&'static str> {
    CLI_PROVIDERS.iter().find(|(p, _)| *p == provider).map(|(_, name)| *name)
}

fn find_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    let names: Vec<String> = if cfg!(windows) {
        ["exe", "cmd", "bat"].iter().map(|ext| format!("{name}.{ext}")).collect()
    } else {
        vec![name.to_string()]
    };
    std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

fn find(name: &str) -> Option<PathBuf> {
    find_in(&std::env::var_os("PATH")?, name)
}

/// PATH にある、対応している CLI。
pub fn installed() -> Vec<AiProvider> {
    CLI_PROVIDERS.iter().filter(|(_, name)| find(name).is_some()).map(|(p, _)| *p).collect()
}

/// (引数, プロンプトを標準入力で渡すか)
fn invocation(provider: AiProvider, model: &str) -> (Vec<&str>, bool) {
    let (mut args, stdin): (Vec<&str>, bool) = match provider {
        AiProvider::ClaudeCli => (
            vec!["-p", "--tools", "", "--strict-mcp-config", "--safe-mode", "--no-session-persistence", "--disable-slash-commands"],
            true,
        ),
        AiProvider::CodexCli => (
            vec![
                "exec", "--sandbox", "read-only", "--skip-git-repo-check", "--ephemeral", "--ignore-user-config",
                "--ignore-rules", "--color", "never", "--disable", "shell_tool", "--disable", "unified_exec",
            ],
            true,
        ),
        AiProvider::GeminiCli => (
            vec!["--approval-mode", "plan", "--skip-trust", "-e", "none", "-p", "標準入力の指示に従ってください。"],
            true,
        ),
        AiProvider::GrokCli => (
            vec![
                "--prompt-file", PROMPT_FILE, "--tools", "", "--permission-mode", "dontAsk", "--disable-web-search",
                "--no-memory", "--no-subagents",
            ],
            false,
        ),
        _ => (Vec::new(), true),
    };
    if !model.is_empty() {
        args.extend(["--model", model]);
    }
    if provider == AiProvider::CodexCli {
        args.push("-"); // 標準入力から読む
    }
    (args, stdin)
}

fn drain(pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.take(4 * 1024 * 1024).read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    })
}

fn run_in(dir: &Path, program: &Path, args: &[&str], stdin: Option<&str>, timeout: Duration) -> Result<String, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    // この関数を抜けると、CLI が起こした子プロセスもまとめて終わる。
    let job = ChildJobObject::new();
    let mut child = command.spawn().map_err(|e| format!("起動できません: {e}"))?;
    if let Some(job) = &job {
        job.assign_child(&child);
    }
    let out = drain(child.stdout.take().ok_or("標準出力がありません")?);
    let err = drain(child.stderr.take().ok_or("標準エラーがありません")?);
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let text = text.to_string();
        std::thread::spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                drop(job);
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{}秒以内に応答がありません", timeout.as_secs()));
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    drop(job);
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() {
        return Ok(out);
    }
    let detail = if err.trim().is_empty() { out } else { err };
    let chars: Vec<char> = detail.trim().chars().collect();
    let tail: String = chars[chars.len().saturating_sub(240)..].iter().collect();
    Err(format!("終了コード {}: {tail}", status.code().unwrap_or(-1)))
}

/// 空の一時フォルダで `work` を実行し、終わったら消す。
fn in_temp_dir(
    provider: AiProvider,
    work: impl FnOnce(&Path, &Path) -> Result<String, String>,
) -> Result<String, String> {
    let name = command_name(provider).ok_or("CLI ではないプロバイダです")?;
    let program = find(name).ok_or_else(|| format!("{name} が見つかりません"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("yh_ai_{}_{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let result = work(&dir, &program);
    let _ = std::fs::remove_dir_all(&dir);
    result.map_err(|e| format!("{name}: {e}"))
}

/// プロンプトを CLI に渡し、出力を返す。
pub fn run(provider: AiProvider, model: &str, prompt: &str) -> Result<String, String> {
    let (args, use_stdin) = invocation(provider, model);
    in_temp_dir(provider, |dir, program| {
        if use_stdin {
            return run_in(dir, program, &args, Some(prompt), TIMEOUT);
        }
        std::fs::write(dir.join(PROMPT_FILE), prompt).map_err(|e| e.to_string())?;
        run_in(dir, program, &args, None, TIMEOUT)
    })
}

/// Claude Code には一覧のコマンドがないので、SDK と同じ初期化の問い合わせを送る。
/// 利用者の文章は送らないので、モデルは動かず、利用量もかからない。
const CLAUDE_INIT: &str = "{\"type\":\"control_request\",\"request_id\":\"models\",\"request\":{\"subtype\":\"initialize\"}}\n";

/// CLI で使えるモデル名。
pub fn list_models(provider: AiProvider) -> Result<Vec<String>, String> {
    let (claude_args, _) = invocation(AiProvider::ClaudeCli, "");
    let mut input = None;
    let args: &[&str] = match provider {
        AiProvider::ClaudeCli => {
            input = Some(CLAUDE_INIT);
            &[claude_args.as_slice(), &["--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]]
                .concat()
        }
        AiProvider::CodexCli => &["debug", "models"],
        AiProvider::GeminiCli => &["--skip-trust", "--list-models"],
        AiProvider::GrokCli => &["models"],
        _ => return Err("CLI ではないプロバイダです".into()),
    };
    let out = in_temp_dir(provider, |dir, program| {
        run_in(dir, program, args, input, Duration::from_secs(60))
    })?;
    let models = parse_models(provider, &out);
    if models.is_empty() {
        return Err("モデルの一覧を読み取れませんでした".into());
    }
    Ok(models)
}

fn parse_models(provider: AiProvider, out: &str) -> Vec<String> {
    match provider {
        // 1行ずつの JSON。control_response の models[].value（"default" は「既定」と同じ）。
        // 応答にはアカウントの情報も入るので、モデル名だけを取り出す。
        AiProvider::ClaudeCli => out
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["type"] == "control_response")
            .filter_map(|v| v["response"]["response"]["models"].as_array().cloned())
            .flatten()
            .filter_map(|m| m["value"].as_str().map(String::from))
            .filter(|name| name != "default")
            .collect(),
        // {"models":[{"slug":..,"visibility":"list"}]}
        AiProvider::CodexCli => serde_json::from_str::<serde_json::Value>(out.trim())
            .ok()
            .and_then(|v| v["models"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter(|m| m["visibility"] != "hide")
            .filter_map(|m| m["slug"].as_str().map(String::from))
            .collect(),
        // "  * grok-x (default)" / "  - grok-y"
        AiProvider::GrokCli => out
            .lines()
            .filter_map(|l| l.trim().strip_prefix("* ").or_else(|| l.trim().strip_prefix("- ")))
            .filter_map(|l| l.split_whitespace().next().map(String::from))
            .collect(),
        // 行頭が "名前 (表示名)"。字下げの行は説明。
        AiProvider::GeminiCli => out
            .lines()
            .filter(|l| !l.starts_with(char::is_whitespace) && l.trim_end().ends_with(')'))
            .filter_map(|l| l.split_once(" (").map(|(name, _)| name.to_string()))
            .filter(|name| !name.contains(' '))
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_lists_are_read() {
        let codex = r#"{"models":[{"slug":"a","visibility":"list"},{"slug":"b","visibility":"hide"}]}"#;
        assert_eq!(parse_models(AiProvider::CodexCli, codex), ["a"]);
        let claude = concat!(
            "{\"type\":\"system\"}\n",
            r#"{"type":"control_response","response":{"response":{"models":[{"value":"default"},{"value":"opus"}]}}}"#
        );
        assert_eq!(parse_models(AiProvider::ClaudeCli, claude), ["opus"]);
        let grok = "You are logged in.\n\nDefault model: g-2\n\nAvailable models:\n  * g-2 (default)\n  - g-1\n";
        assert_eq!(parse_models(AiProvider::GrokCli, grok), ["g-2", "g-1"]);
        let gemini = "Available Gemini Models:\n\nauto (Auto)\n  Description:   x (y)\n\nm-1 (m-1)\n  Context limit: 1\n";
        assert_eq!(parse_models(AiProvider::GeminiCli, gemini), ["auto", "m-1"]);
    }

    #[test]
    #[ignore = "この PC の CLI を実際に呼ぶ"]
    fn live_installed_cli_lists_models() {
        for p in installed() {
            println!("{p:?}: {:?}", list_models(p));
        }
    }

    #[test]
    fn every_cli_is_started_without_tools() {
        for (provider, restriction) in [
            (AiProvider::ClaudeCli, "--tools"),
            (AiProvider::CodexCli, "read-only"),
            (AiProvider::GeminiCli, "plan"),
            (AiProvider::GrokCli, "dontAsk"),
        ] {
            let (args, _) = invocation(provider, "");
            assert!(args.contains(&restriction), "{provider:?}");
            assert!(!args.contains(&"--model"));
        }
        let (args, _) = invocation(AiProvider::CodexCli, "m1");
        assert_eq!(&args[args.len() - 3..], ["--model", "m1", "-"]);
    }

    /// 偽のコマンドで、検出・標準入力の受け渡し・時間切れを確かめる。
    #[cfg(windows)]
    #[test]
    fn fake_command_is_found_fed_and_timed_out() {
        let dir = std::env::temp_dir().join(format!("yh_fake_cli_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fakeai.cmd"), "@echo off\r\nfindstr \"^\"\r\n").unwrap();
        std::fs::write(dir.join("slowai.cmd"), "@echo off\r\nping -n 20 127.0.0.1 >nul\r\n").unwrap();

        let path = std::env::join_paths([&dir]).unwrap();
        let fake = find_in(&path, "fakeai").expect("found");
        assert!(find_in(&path, "missing").is_none());
        let out = run_in(&dir, &fake, &["--tools", ""], Some("hello\n"), Duration::from_secs(20)).unwrap();
        assert!(out.contains("hello"), "{out}");

        let slow = find_in(&path, "slowai").unwrap();
        let started = Instant::now();
        assert!(run_in(&dir, &slow, &[], None, Duration::from_secs(1)).is_err());
        assert!(started.elapsed() < Duration::from_secs(10), "子プロセスまで止まる");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 実際の CLI に架空のチャンネル1件を分類させる（各サービスの利用枠を使うので、普段は動かさない）。
    #[test]
    #[ignore]
    fn live_installed_cli_answers() {
        for provider in installed() {
            let cfg = crate::ai::AiClientConfig {
                provider,
                endpoint: String::new(),
                api_key: String::new(),
                model: String::new(),
                custom_categories: Vec::new(),
            };
            let started = Instant::now();
            let result = crate::ai::test_provider(&cfg).map_err(|e| e.to_string());
            println!("{provider:?} {}s {result:?}", started.elapsed().as_secs());
        }
    }
}
