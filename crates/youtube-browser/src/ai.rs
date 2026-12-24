use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::model::{AiProvider, AppSettings, ChannelSummary};

const BATCH_SIZE: usize = 50;

#[derive(Debug, Error)]
pub enum AiError {
    #[error("設定エラー: {0}")]
    Config(String),
    #[error("通信エラー: {0}")]
    Http(#[from] reqwest::Error),
    #[error("AI API エラー: {0}")]
    Api(String),
    #[error("AI レスポンス解析エラー: {0}")]
    Parse(String),
}

#[derive(Debug, Clone)]
pub struct AiClientConfig {
    pub provider: AiProvider,
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
    pub custom_categories: Vec<String>,
}

impl AiClientConfig {
    pub fn from_settings(s: &AppSettings) -> Result<Self, AiError> {
        let endpoint = if s.ai_endpoint.trim().is_empty() {
            s.ai_provider.default_endpoint().to_string()
        } else {
            s.ai_endpoint.trim().to_string()
        };
        let model = if crate::ai_cli::command_name(s.ai_provider).is_some() {
            s.ai_cli_model.trim().to_string()
        } else if s.ai_model.trim().is_empty() {
            s.ai_provider.default_model().to_string()
        } else {
            s.ai_model.trim().to_string()
        };
        let api_key = s.ai_api_key.trim().to_string();

        if matches!(s.ai_provider, AiProvider::Gemini | AiProvider::OpenAi) && api_key.is_empty()
        {
            return Err(AiError::Config(format!(
                "{} の API キーが設定画面で入力されていません。",
                s.ai_provider.label()
            )));
        }

        let custom_categories = s
            .ai_custom_categories
            .split([',', '、', '\n', ';'])
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();

        Ok(Self {
            provider: s.ai_provider,
            endpoint,
            api_key,
            model,
            custom_categories,
        })
    }
}

#[derive(Debug, Serialize)]
struct PromptChannelItem<'a> {
    id: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    handle: &'a str,
}

#[derive(Debug, Deserialize)]
struct RawAssignment {
    #[serde(default)]
    id: String,
    #[serde(default)]
    channel_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    large: String,
    #[serde(default)]
    medium: String,
    #[serde(default)]
    small: String,
}

impl RawAssignment {
    fn path(&self) -> String {
        if self.large.trim().is_empty() {
            crate::channel_sort::normalize(&self.category)
        } else {
            crate::channel_sort::join([self.large.as_str(), &self.medium, &self.small])
        }
    }
}

pub fn categorize_channels<FProg, FBatch>(
    cfg: &AiClientConfig,
    channels: &[ChannelSummary],
    known_categories: &[String],
    mut on_progress: FProg,
    mut on_batch: FBatch,
) -> Result<usize, AiError>
where
    FProg: FnMut(usize, usize),
    FBatch: FnMut(&[(String, String)]) -> Result<(), String>,
{
    let total = channels.len();
    if total == 0 {
        return Ok(0);
    }

    let client = Client::builder()
        .timeout(Duration::from_secs(90))
        .build()?;

    let mut category_pool: BTreeSet<String> = known_categories
        .iter()
        .chain(cfg.custom_categories.iter())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut processed = 0usize;
    let mut updated_total = 0usize;
    on_progress(0, total);

    for chunk in channels.chunks(BATCH_SIZE) {
        let existing_list: Vec<String> = category_pool.iter().cloned().collect();
        let prompt = build_categorize_prompt(chunk, &existing_list, &cfg.custom_categories);

        let raw_text = call_ai_provider(&client, cfg, &prompt)?;
        let parsed = parse_ai_category_response(&raw_text, chunk)?;

        if !parsed.is_empty() {
            for (_, cat) in &parsed {
                category_pool.insert(cat.clone());
            }
            on_batch(&parsed).map_err(AiError::Api)?;
            updated_total += parsed.len();
        }

        processed += chunk.len();
        on_progress(processed, total);
    }

    Ok(updated_total)
}

fn build_categorize_prompt(
    channels: &[ChannelSummary],
    existing_categories: &[String],
    custom_categories: &[String],
) -> String {
    let items: Vec<PromptChannelItem<'_>> = channels
        .iter()
        .map(|c| PromptChannelItem {
            id: &c.channel_id,
            name: &c.title,
            handle: &c.handle,
        })
        .collect();
    let channels_json = serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string());

    let mut category_instruction = String::from(
        "区分は大分類・中分類・小分類の3段階で付けてください。大分類は広いジャンル（例: ゲーム, 音楽, 技術・IT, ニュース・解説, エンタメ, VTuber, 料理・グルメ, 教育・教養, スポーツ, アニメ・映画。全体で8〜15種類）、中分類はその中の分野、小分類はさらに細かい内容です。名前は短い日本語にし、「/」は使わないでください。似たチャンネルは同じ名前にそろえ、小分類を細かくしすぎないでください。\n",
    );
    if !custom_categories.is_empty() {
        category_instruction.push_str(&format!(
            "大分類は原則として次の一覧から選んでください（どうしても当てはまらない場合のみ「その他」等）:\n{}\n",
            custom_categories.join(", ")
        ));
    }
    if !existing_categories.is_empty() {
        category_instruction.push_str(&format!(
            "次の既存の区分（大/中/小）と同じ内容なら、表記をそろえて再利用してください:\n{}\n",
            existing_categories.join(", ")
        ));
    }

    format!(
        "あなたはYouTubeの登録チャンネル一覧をジャンルごとに整理するアシスタントです。\n\
         以下の各チャンネルについて、チャンネル名・ハンドルから内容を推測し、区分を1つ割り当ててください。\n\
         {category_instruction}\n\
         出力は必ず次の形式の JSON オブジェクトのみとし、余計な説明文は書かないでください:\n\
         {{\"assignments\":[{{\"id\":\"チャンネルID\",\"large\":\"大分類\",\"medium\":\"中分類\",\"small\":\"小分類\"}}]}}\n\n\
         対象チャンネル一覧:\n\
         {channels_json}"
    )
}

fn call_ai_provider(
    client: &Client,
    cfg: &AiClientConfig,
    prompt: &str,
) -> Result<String, AiError> {
    match cfg.provider {
        AiProvider::Gemini => call_gemini(client, cfg, prompt),
        AiProvider::OpenAi | AiProvider::LocalLlm => call_openai_compatible(client, cfg, prompt),
        AiProvider::ClaudeCli | AiProvider::CodexCli | AiProvider::GeminiCli | AiProvider::GrokCli => {
            crate::ai_cli::run(cfg.provider, &cfg.model, prompt).map_err(AiError::Api)
        }
    }
}

/// 選べるモデル名。CLI はコマンド、それ以外は接続先の API に聞く。
pub fn list_models(cfg: &AiClientConfig) -> Result<Vec<String>, AiError> {
    if crate::ai_cli::command_name(cfg.provider).is_some() {
        return crate::ai_cli::list_models(cfg.provider).map_err(AiError::Api);
    }
    let client = Client::builder().timeout(Duration::from_secs(30)).build()?;
    let base = cfg.endpoint.trim_end_matches('/');
    let base = base.strip_suffix("/chat/completions").unwrap_or(base);
    let gemini = cfg.provider == AiProvider::Gemini;
    let mut req = client.get(format!("{base}/models"));
    if gemini {
        req = req.header("x-goog-api-key", &cfg.api_key).query(&[("pageSize", "1000")]);
    } else if !cfg.api_key.is_empty() {
        req = req.bearer_auth(&cfg.api_key);
    }
    let resp = req.send()?;
    let status = resp.status();
    let body = resp.text()?;
    if !status.is_success() {
        let head: String = body.chars().take(240).collect();
        return Err(AiError::Api(format!("HTTP {status}: {head}")));
    }
    let models = parse_model_list(&body, gemini);
    if models.is_empty() {
        return Err(AiError::Parse("モデルの一覧がありません。".into()));
    }
    Ok(models)
}

/// Gemini は `models[].name`、OpenAI 互換は `data[].id`。
fn parse_model_list(body: &str, gemini: bool) -> Vec<String> {
    let value: Value = serde_json::from_str(body).unwrap_or_default();
    let (list, key) = if gemini { (&value["models"], "name") } else { (&value["data"], "id") };
    let mut names: Vec<String> = list
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        // 文章を作れないモデル（埋め込み用など）は出さない。
        .filter(|m| {
            !gemini
                || m["supportedGenerationMethods"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "generateContent"))
        })
        .filter_map(|m| m[key].as_str())
        .map(|n| n.trim_start_matches("models/").to_string())
        .collect();
    names.sort();
    names
}

/// 設定した AI が応答するかを、架空のチャンネル1件で確かめる。
pub fn test_provider(cfg: &AiClientConfig) -> Result<(), AiError> {
    let sample = [ChannelSummary {
        channel_id: "UC_test".into(),
        title: "料理研究チャンネル".into(),
        ..Default::default()
    }];
    let client = Client::builder().timeout(Duration::from_secs(90)).build()?;
    let raw = call_ai_provider(&client, cfg, &build_categorize_prompt(&sample, &[], &[]))?;
    if parse_ai_category_response(&raw, &sample)?.is_empty() {
        return Err(AiError::Parse("分類の結果が返りませんでした。".into()));
    }
    Ok(())
}

fn call_gemini(client: &Client, cfg: &AiClientConfig, prompt: &str) -> Result<String, AiError> {
    let base = cfg.endpoint.trim_end_matches('/');
    let url = format!("{base}/models/{}:generateContent", cfg.model);
    let body = json!({
        "contents": [
            {
                "parts": [
                    { "text": prompt }
                ]
            }
        ],
        "generationConfig": {
            "temperature": 0.2,
            "responseMimeType": "application/json"
        }
    });

    let resp = client
        .post(&url)
        .header("x-goog-api-key", &cfg.api_key)
        .header("Content-Type", "application/json")
        .json(&body)
        .send()?;

    let status = resp.status();
    let raw_body = resp.text()?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&raw_body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| raw_body.chars().take(240).collect());
        return Err(AiError::Api(format!("HTTP {status}: {msg}")));
    }
    let val: Value = serde_json::from_str(&raw_body)
        .map_err(|e| AiError::Parse(format!("Gemini レスポンス JSON 解析エラー: {e}")))?;

    let text = val
        .pointer("/candidates/0/content/parts/0/text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AiError::Parse("Gemini レスポンスに本文がありません。".into()))?;
    Ok(text.to_string())
}

fn call_openai_compatible(
    client: &Client,
    cfg: &AiClientConfig,
    prompt: &str,
) -> Result<String, AiError> {
    let base = cfg.endpoint.trim_end_matches('/');
    let url = if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    };

    let mut body = json!({
        "model": cfg.model,
        "messages": [
            {
                "role": "system",
                "content": "You classify YouTube channels into concise Japanese categories and output valid JSON only."
            },
            {
                "role": "user",
                "content": prompt
            }
        ],
        "temperature": 0.2
    });
    if matches!(cfg.provider, AiProvider::OpenAi) {
        if let Some(obj) = body.as_object_mut() {
            obj.insert(
                "response_format".to_string(),
                json!({ "type": "json_object" }),
            );
        }
    }

    let mut req = client
        .post(&url)
        .header("Content-Type", "application/json")
        .json(&body);
    if !cfg.api_key.is_empty() {
        req = req.bearer_auth(&cfg.api_key);
    }

    let resp = req.send()?;
    let status = resp.status();
    let raw_body = resp.text()?;
    if !status.is_success() {
        let msg = serde_json::from_str::<Value>(&raw_body)
            .ok()
            .and_then(|v| {
                v.pointer("/error/message")
                    .and_then(|m| m.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| raw_body.chars().take(240).collect());
        return Err(AiError::Api(format!("HTTP {status}: {msg}")));
    }
    let val: Value = serde_json::from_str(&raw_body)
        .map_err(|e| AiError::Parse(format!("OpenAI互換レスポンス JSON 解析エラー: {e}")))?;

    let text = val
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AiError::Parse("レスポンスの choices[0].message.content が空です。".into()))?;
    Ok(text.to_string())
}

pub fn parse_ai_category_response(
    raw: &str,
    batch_channels: &[ChannelSummary],
) -> Result<Vec<(String, String)>, AiError> {
    let cleaned = strip_markdown_fences(raw);
    let val = parse_first_json_value(&cleaned)
        .ok_or_else(|| AiError::Parse("JSON 形式の分類結果を抽出できませんでした。".into()))?;

    let valid_ids: HashMap<&str, &str> = batch_channels
        .iter()
        .map(|c| (c.channel_id.as_str(), c.channel_id.as_str()))
        .collect();
    let title_to_id: HashMap<String, &str> = batch_channels
        .iter()
        .map(|c| (c.title.trim().to_lowercase(), c.channel_id.as_str()))
        .collect();

    let mut out = Vec::new();
    let raw_elems: Option<&[Value]> = if let Some(arr) = val.get("assignments").and_then(|v| v.as_array()) {
        Some(arr.as_slice())
    } else if let Some(arr) = val.as_array() {
        Some(arr.as_slice())
    } else {
        None
    };

    if let Some(elems) = raw_elems {
        for elem in elems {
            let Ok(item) = serde_json::from_value::<RawAssignment>(elem.clone()) else {
                continue;
            };
            let cat = item.path();
            if cat.is_empty() {
                continue;
            }
            let candidate_id = if !item.id.trim().is_empty() {
                item.id.trim()
            } else {
                item.channel_id.trim()
            };
            if let Some(&cid) = valid_ids.get(candidate_id) {
                out.push((cid.to_string(), cat));
            } else if !item.name.trim().is_empty() {
                if let Some(&cid) = title_to_id.get(&item.name.trim().to_lowercase()) {
                    out.push((cid.to_string(), cat));
                }
            }
        }
        return Ok(out);
    }

    if let Some(obj) = val.as_object() {
        // { "UCxxx": "ゲーム", ... } のマップ形式にもフォールバック対応
        for (k, v) in obj {
            if let Some(cat) = v.as_str() {
                let cat = cat.trim();
                if cat.is_empty() {
                    continue;
                }
                if let Some(&cid) = valid_ids.get(k.as_str()) {
                    out.push((cid.to_string(), cat.to_string()));
                } else if let Some(&cid) = title_to_id.get(&k.trim().to_lowercase()) {
                    out.push((cid.to_string(), cat.to_string()));
                }
            }
        }
    }

    Ok(out)
}

fn strip_markdown_fences(raw: &str) -> String {
    if let Some(fence_start) = raw.find("```") {
        let rest = &raw[fence_start + 3..];
        let after_lang = if let Some(pos) = rest.find('\n') {
            &rest[pos + 1..]
        } else {
            rest
        };
        if let Some(end) = after_lang.find("```") {
            return after_lang[..end].trim().to_string();
        }
        return after_lang.trim().to_string();
    }
    raw.trim().to_string()
}

fn parse_first_json_value(text: &str) -> Option<Value> {
    for (idx, ch) in text.char_indices() {
        if ch == '{' || ch == '[' {
            let mut de = serde_json::Deserializer::from_str(&text[idx..]).into_iter::<Value>();
            if let Some(Ok(v)) = de.next() {
                return Some(v);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_list_of_both_api_styles() {
        let gemini = r#"{"models":[{"name":"models/g","supportedGenerationMethods":["generateContent"]},{"name":"models/embed","supportedGenerationMethods":["embedContent"]}]}"#;
        assert_eq!(parse_model_list(gemini, true), ["g"]);
        assert_eq!(parse_model_list(r#"{"data":[{"id":"b"},{"id":"a"}]}"#, false), ["a", "b"]);
        assert!(parse_model_list("oops", false).is_empty());
    }

    fn sample_channels() -> Vec<ChannelSummary> {
        vec![
            ChannelSummary {
                channel_id: "UCgame001".to_string(),
                title: "ゲーム実況Ch".to_string(),
                ..Default::default()
            },
            ChannelSummary {
                channel_id: "UCmusic02".to_string(),
                title: "Music Official".to_string(),
                ..Default::default()
            },
        ]
    }

    #[test]
    fn parses_fenced_assignments_json() {
        let raw = r#"
こちらが分類結果です:
```json
{
  "assignments": [
    { "id": "UCgame001", "category": "ゲーム" },
    { "id": "UCmusic02", "category": "音楽" }
  ]
}
```
"#;
        let res = parse_ai_category_response(raw, &sample_channels()).unwrap();
        assert_eq!(
            res,
            vec![
                ("UCgame001".to_string(), "ゲーム".to_string()),
                ("UCmusic02".to_string(), "音楽".to_string()),
            ]
        );
    }

    #[test]
    fn parses_array_and_name_fallback() {
        let raw = r#"[
            {"name": "ゲーム実況Ch", "category": "ゲーム"},
            {"channel_id": "UCmusic02", "category": "音楽"}
        ]"#;
        let res = parse_ai_category_response(raw, &sample_channels()).unwrap();
        assert_eq!(res.len(), 2);
        assert_eq!(res[0], ("UCgame001".to_string(), "ゲーム".to_string()));
        assert_eq!(res[1], ("UCmusic02".to_string(), "音楽".to_string()));
    }

    #[test]
    fn config_rejects_missing_key_for_cloud_providers() {
        let s = AppSettings {
            ai_provider: AiProvider::Gemini,
            ai_api_key: String::new(),
            ..Default::default()
        };
        assert!(AiClientConfig::from_settings(&s).is_err());

        let local = AppSettings {
            ai_provider: AiProvider::LocalLlm,
            ai_api_key: String::new(),
            ..Default::default()
        };
        assert!(AiClientConfig::from_settings(&local).is_ok());
    }

    #[test]
    fn tolerates_malformed_entry_inside_assignments() {
        let raw = r#"前置きテキスト:
{"assignments":[
  {"id":"UCgame001","category":12345},
  {"id":"UCmusic02","category":"音楽"}
]}
後置きテキスト"#;
        let res = parse_ai_category_response(raw, &sample_channels()).unwrap();
        assert_eq!(res, vec![("UCmusic02".to_string(), "音楽".to_string())]);
    }

    #[test]
    fn three_level_answer_becomes_one_path() {
        let channels = [
            ChannelSummary { channel_id: "UC1".into(), ..Default::default() },
            ChannelSummary { channel_id: "UC2".into(), ..Default::default() },
        ];
        let raw = r#"{"assignments":[{"id":"UC1","large":"ゲーム","medium":"RPG","small":"実況"},{"id":"UC2","category":"音楽/歌"}]}"#;
        let parsed = parse_ai_category_response(raw, &channels).unwrap();
        assert_eq!(parsed, [("UC1".into(), "ゲーム/RPG/実況".into()), ("UC2".into(), "音楽/歌".into())]);
    }
}
