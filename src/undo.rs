//! 手動 Undo。監査ログ（JSON Lines）を逆再生して直近の実行を巻き戻す。
//!
//! 単位は run_id（1 回の実行）。`undo` は最新 run_id の移動群を、新しいものから順に
//! 元の場所へ戻す。戻し終えた記録はログから取り除く（多重 Undo 防止）。

use crate::engine::{self, MoveRecord};
use std::io::{self, BufRead};
use std::path::Path;

/// ログ全レコードを読む（壊れた行はスキップ）。
pub fn read_log(log_path: &Path) -> io::Result<Vec<MoveRecord>> {
    let file = match std::fs::File::open(log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for line in io::BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<MoveRecord>(&line) {
            out.push(rec);
        }
    }
    Ok(out)
}

/// 最新 run_id を返す（＝ログ末尾側で最後に登場する run_id）。
pub fn latest_run_id(records: &[MoveRecord]) -> Option<String> {
    records.last().map(|r| r.run_id.clone())
}

/// Undo の実行結果サマリ。
pub struct UndoReport {
    pub restored: u32,
    pub failed: u32,
    pub run_id: String,
}

/// 指定 run_id（None なら最新）の移動を巻き戻す。dry_run 時は戻す対象の一覧だけ表示。
pub fn undo(
    log_path: &Path,
    run_id: Option<&str>,
    allow_cross_drive: bool,
    dry_run: bool,
) -> io::Result<UndoReport> {
    let records = read_log(log_path)?;
    let target_run = match run_id.map(|s| s.to_string()).or_else(|| latest_run_id(&records)) {
        Some(id) => id,
        None => {
            return Ok(UndoReport { restored: 0, failed: 0, run_id: String::new() });
        }
    };

    // 対象 run の記録を「新しい順」に巻き戻す。
    let mut restored = 0u32;
    let mut failed = 0u32;
    let mut still_failed: Vec<MoveRecord> = Vec::new();

    for rec in records.iter().filter(|r| r.run_id == target_run).rev() {
        // 実際に移動が起きた記録のみ対象（Skipped / DryRun は戻すものが無い）。
        if rec.outcome.starts_with("Skipped") || rec.outcome == "DryRun" {
            continue;
        }
        if dry_run {
            println!("  戻す: {} → {}", rec.to.display(), rec.from.display());
            restored += 1;
            continue;
        }
        match engine::restore(&rec.from, &rec.to, allow_cross_drive) {
            Ok(back) => {
                println!("  戻した: {} → {}", rec.to.display(), back.display());
                restored += 1;
            }
            Err(e) => {
                eprintln!("  戻せず: {} : {e}", rec.to.display());
                failed += 1;
                still_failed.push(rec.clone());
            }
        }
    }

    // dry_run でなければ、対象 run の記録をログから除去（戻せなかったものは残す）。
    if !dry_run {
        let keep: Vec<MoveRecord> = records
            .into_iter()
            .filter(|r| r.run_id != target_run || still_failed.iter().any(|f| f.to == r.to))
            .collect();
        rewrite_log(log_path, &keep)?;
    }

    Ok(UndoReport { restored, failed, run_id: target_run })
}

/// ログを与えられた記録で書き直す（原子的置換）。
fn rewrite_log(log_path: &Path, records: &[MoveRecord]) -> io::Result<()> {
    let mut buf = String::new();
    for r in records {
        buf.push_str(&serde_json::to_string(r).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?);
        buf.push('\n');
    }
    let tmp = log_path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, buf.as_bytes())?;
    std::fs::rename(&tmp, log_path)?;
    Ok(())
}
