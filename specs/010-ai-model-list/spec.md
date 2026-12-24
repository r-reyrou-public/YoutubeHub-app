# 010 AI プロバイダとモデルの読み込み

- 要望: AIプロバイダの読み込みボタン、モデルの読み込みボタンを用意し、モデルはプルダウンから選ぶ。
- CLI: codex debug models / grok models / gemini --list-models。Claude は stream-json の initialize 制御要求の models（default を除く）。
- API: Gemini と OpenAI 互換の GET /models。
- 一覧にない名前は入力欄で指定できる。プロバイダを変えたらモデル指定は空に戻す。
