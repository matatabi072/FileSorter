//! 移動ログ（監査ログ）。JSON Lines 形式で追記する。
//! この履歴があれば `to → from` を逆再生する手動 Undo が実装できる。

use crate::engine::MoveRecord;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

/// 移動記録を 1 行追記する。
pub fn append(log_path: &Path, rec: &MoveRecord) -> io::Result<()> {
    if let Some(dir) = log_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let line = serde_json::to_string(rec)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut f = OpenOptions::new().create(true).append(true).open(log_path)?;
    writeln!(f, "{line}")
}
