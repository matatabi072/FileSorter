//! リアルタイム監視。アプリ起動中だけ、監視対象タスクのフォルダを軽量に見張る。
//!
//! 事故防止の要:
//! - **非再帰**監視（出力先が配下でも巻き込まない基本姿勢）。
//! - デバウンス（notify-debouncer-full）で連続イベントを間引く。
//! - 「書き込み完了」判定: 一時拡張子を除外し、サイズが settle_ms 間変化しないこと＋
//!   読み取りオープンできることを確認してから移動する（DL 途中の破損ファイル移動を防ぐ）。
//! - 出力先が監視元配下のタスクは無限ループを避けるため監視から除外して警告する。

use crate::config::{Config, GlobalSettings, Task};
use crate::runner::{self, CollisionChoice};
use notify::{RecursiveMode, Watcher};
use notify_debouncer_full::{new_debouncer, DebouncedEvent};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// ダウンロード等の未完了ファイルを示す一時拡張子。
const TEMP_EXTS: &[&str] = &["crdownload", "part", "tmp", "download", "!ut", "partial"];

/// 監視を開始しブロックする。`should_stop` が true を返すと終了する。
///
/// `on_move` は 1 ファイル移動が起きるたびに (元, 先, 結果ラベル) で呼ばれる（ログ表示用）。
pub fn watch_blocking<S, M>(
    config: &Config,
    log_path: &Path,
    mut should_stop: S,
    mut on_move: M,
) -> notify::Result<()>
where
    S: FnMut() -> bool,
    M: FnMut(&Path, Option<&Path>, &str),
{
    // 監視対象タスク（watch=ON、有効、出力先が監視元配下でないもの）を選ぶ。
    let mut targets: Vec<(PathBuf, Task)> = Vec::new();
    for task in config.tasks.iter().filter(|t| t.enabled && t.triggers.watch) {
        let mut warns = Vec::new();
        runner::collect_loop_warnings(task, &mut warns);
        if !warns.is_empty() {
            for w in warns {
                eprintln!("⚠ 監視から除外: {w}");
            }
            continue;
        }
        targets.push((task.source_dir.clone(), task.clone()));
    }
    if targets.is_empty() {
        eprintln!("監視対象のタスクがありません（トリガー『リアルタイム監視』を ON にしてください）。");
        return Ok(());
    }

    let (tx, rx) = mpsc::channel();
    let settle = Duration::from_millis(config.settings.settle_ms.max(200));
    let mut debouncer = new_debouncer(settle, None, tx)?;
    for (dir, _) in &targets {
        if let Err(e) = debouncer.watcher().watch(dir, RecursiveMode::NonRecursive) {
            eprintln!("⚠ 監視開始に失敗: {} : {e}", dir.display());
        } else {
            eprintln!("監視中: {}", dir.display());
        }
    }

    loop {
        if should_stop() {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(Ok(events)) => {
                for ev in events {
                    handle_event(&ev, &targets, &config.settings, log_path, &settle, &mut on_move);
                }
            }
            Ok(Err(errs)) => {
                for e in errs {
                    eprintln!("⚠ 監視エラー: {e}");
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

fn handle_event<M>(
    ev: &DebouncedEvent,
    targets: &[(PathBuf, Task)],
    settings: &GlobalSettings,
    log_path: &Path,
    settle: &Duration,
    on_move: &mut M,
) where
    M: FnMut(&Path, Option<&Path>, &str),
{
    for path in &ev.paths {
        if !path.is_file() {
            continue;
        }
        // このパスを所有するタスク（親フォルダが監視元と一致）を探す。
        let Some((_, task)) = targets.iter().find(|(dir, _)| path.parent() == Some(dir.as_path()))
        else {
            continue;
        };
        if !is_ready(path, settle) {
            continue; // まだ書き込み中／一時ファイル。
        }
        // 監視の衝突は無人なので、破壊しない RenameNew を既定にする。
        let item = runner::process_one(settings, task, path, log_path, |_info| CollisionChoice::RenameNew);
        if let Some(item) = item {
            on_move(&item.src, item.target.as_deref(), &item.outcome);
        }
    }
}

/// 「書き込み完了」判定。一時拡張子を除外し、サイズ安定＋読み取り可能を確認する。
fn is_ready(path: &Path, settle: &Duration) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if TEMP_EXTS.iter().any(|t| t.eq_ignore_ascii_case(ext)) {
            return false;
        }
    }
    let size1 = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(_) => return false,
    };
    // 短い静穏待ち（デバウンスで概ね済んでいるが二重の保険）。
    let wait = (*settle / 3).min(Duration::from_millis(500)).max(Duration::from_millis(100));
    let start = Instant::now();
    while start.elapsed() < wait {
        std::thread::sleep(Duration::from_millis(50));
    }
    let size2 = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(_) => return false,
    };
    if size1 != size2 {
        return false; // まだ増えている。
    }
    // 読み取りオープンできること（最低限のロック確認）。
    std::fs::File::open(path).is_ok()
}
