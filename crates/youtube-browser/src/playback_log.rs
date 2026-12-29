//! 再生が始まるまでの時間を記録する（遅いときの切り分け用。端末の中だけに残す）。

use std::io::Write;
use std::path::Path;

const MAX_BYTES: u64 = 200 * 1024;

pub fn write(data_dir: &Path, line: &str) {
    let path = data_dir.join("playback_timing.log");
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let now = chrono::Local::now().format("%m-%d %H:%M:%S");
        let _ = writeln!(file, "{now} {line}");
    }
}
