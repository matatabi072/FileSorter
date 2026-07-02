//! CLI エントリ。タスクスケジューラ／自動化向け。人間向けの入口は GUI(file_sorter_gui)。
//!
//! 使い方:
//!   file_sorter run <config.json> [--dry-run]    タスクを実行（--dry-run で予行）
//!   file_sorter undo <config.json> [--dry-run]   直近の実行を巻き戻す
//!   file_sorter init [config.json]               サンプル config を生成

use file_sorter::config::{
    CollisionPolicy, Config, DateBasis, Destination, Gap, GapUnit, GroupNaming, Rule, RuleKind,
    Task, Triggers,
};
use file_sorter::runner::{CollisionChoice, RunResult};
use file_sorter::{config, config_io, runner, undo};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("run") => cmd_run(arg_path(&args, 1).as_deref(), has_flag(&args, "--dry-run")),
        Some("watch") => cmd_watch(arg_path(&args, 1).as_deref()),
        Some("undo") => cmd_undo(arg_path(&args, 1).as_deref(), has_flag(&args, "--dry-run")),
        Some("init") => cmd_init(&arg_path(&args, 1).unwrap_or_else(|| PathBuf::from("config.json"))),
        _ => {
            print_usage();
            return ExitCode::SUCCESS;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("エラー: {e}");
            ExitCode::FAILURE
        }
    }
}

fn arg_path(args: &[String], idx: usize) -> Option<PathBuf> {
    args.get(idx).filter(|a| !a.starts_with("--")).map(PathBuf::from)
}
fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn print_usage() {
    println!("超軽量ファイル自動振り分けツール (file_sorter)\n");
    println!("使い方:");
    println!("  file_sorter run <config.json> [--dry-run]    タスクを実行（--dry-run で予行）");
    println!("  file_sorter watch <config.json>              監視トリガーのタスクを常駐監視（Enter で終了）");
    println!("  file_sorter undo <config.json> [--dry-run]   直近の実行を巻き戻す");
    println!("  file_sorter init [config.json]               サンプル config を生成");
    println!("\n（初心者向けの画面操作は file_sorter_gui を起動してください）");
}

fn log_path_for(cfg_path: &Path) -> PathBuf {
    cfg_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("file_sorter.log.jsonl")
}

fn cmd_run(cfg_path: Option<&Path>, dry_run: bool) -> std::io::Result<()> {
    let path = cfg_path.map(PathBuf::from).unwrap_or_else(config_io::config_path_for_read);
    let cfg = config_io::load(&path)?;
    let log_path = log_path_for(&path);

    if dry_run {
        println!("=== ドライラン（実際には移動しません）===");
    }

    // 手動トリガー対象のみ。CLI は非対話なので衝突は Skip 既定にする。
    let tasks: Vec<Task> = cfg.tasks.iter().filter(|t| t.triggers.manual).cloned().collect();
    let res: RunResult = runner::run_tasks(&cfg.settings, &tasks, &log_path, dry_run, |info| {
        eprintln!(
            "  ⚠ 衝突（スキップ）: {} は {} に既存",
            info.src.display(),
            info.existing.display()
        );
        (CollisionChoice::Skip, false)
    });

    for w in &res.warnings {
        eprintln!("  ⚠ {w}");
    }
    for item in &res.items {
        match (&item.target, &item.error) {
            (Some(t), None) => println!(
                "  {} → {}  [{}]",
                item.src.file_name().unwrap_or_default().to_string_lossy(),
                t.display(),
                item.outcome
            ),
            (_, Some(e)) => eprintln!("  失敗: {} : {e}", item.src.display()),
            _ => {}
        }
    }
    println!(
        "\n完了: 移動 {} 件 / スキップ {} 件 / エラー {} 件{}",
        res.moved,
        res.skipped,
        res.errors,
        if dry_run { "（ドライラン）" } else { "" }
    );
    Ok(())
}

/// 監視トリガーのタスクを常駐監視する。Ctrl+C まで動き続ける。
fn cmd_watch(cfg_path: Option<&Path>) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let path = cfg_path.map(PathBuf::from).unwrap_or_else(config_io::config_path_for_read);
    let cfg = config_io::load(&path)?;
    let log_path = log_path_for(&path);

    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let _ = ctrlc_lite(move || stop.store(true, Ordering::SeqCst));
    }

    println!("リアルタイム監視を開始します（Enter キーで終了）。");
    let res = file_sorter::watcher::watch_blocking(
        &cfg,
        &log_path,
        || stop.load(Ordering::SeqCst),
        |src, target, outcome| match target {
            Some(t) => println!(
                "  {} → {}  [{}]",
                src.file_name().unwrap_or_default().to_string_lossy(),
                t.display(),
                outcome
            ),
            None => eprintln!("  失敗: {}", src.display()),
        },
    );
    if let Err(e) = res {
        return Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string()));
    }
    println!("監視を終了しました。");
    Ok(())
}

/// Ctrl+C ハンドラ（依存を増やさない最小実装）。
fn ctrlc_lite<F: Fn() + Send + 'static>(f: F) -> std::io::Result<()> {
    // 標準ライブラリだけでは移植性のある Ctrl+C フックが無いため、
    // ここでは簡易に「Enter 入力で停止」も併用できるよう別スレッドで待つ。
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = std::io::stdin().read_line(&mut buf);
        f();
    });
    Ok(())
}

fn cmd_undo(cfg_path: Option<&Path>, dry_run: bool) -> std::io::Result<()> {
    let path = cfg_path.map(PathBuf::from).unwrap_or_else(config_io::config_path_for_read);
    let cfg = config_io::load(&path)?;
    let log_path = log_path_for(&path);

    if dry_run {
        println!("=== Undo ドライラン（実際には戻しません）===");
    }
    let report = undo::undo(&log_path, None, cfg.settings.allow_cross_drive, dry_run)?;
    if report.run_id.is_empty() {
        println!("巻き戻せる実行履歴がありません。");
    } else {
        println!(
            "\nUndo 完了[{}]: 復元 {} 件 / 失敗 {} 件{}",
            report.run_id,
            report.restored,
            report.failed,
            if dry_run { "（ドライラン）" } else { "" }
        );
    }
    Ok(())
}

/// 4 つの振り分け方式を1つずつ使ったサンプル config を書き出す。
fn cmd_init(path: &Path) -> std::io::Result<()> {
    let cfg = Config {
        version: config::CONFIG_VERSION,
        settings: Default::default(),
        tasks: vec![
            Task {
                id: "task-downloads".into(),
                name: "ダウンロードフォルダの自動整理".into(),
                enabled: true,
                source_dir: PathBuf::from(r"C:\Users\User\Downloads"),
                triggers: Triggers { manual: true, watch: true },
                rules: vec![
                    // ② 指定した拡張子 → 固定フォルダ
                    Rule {
                        name: "PDF を固定フォルダへ".into(),
                        enabled: true,
                        kind: RuleKind::Extensions {
                            extensions: vec!["pdf".into()],
                            destination: Destination::Fixed {
                                path: PathBuf::from(r"D:\Documents\PDF"),
                            },
                            date_basis: DateBasis::default(),
                        },
                        on_collision: CollisionPolicy::RenameNew,
                    },
                    // ① 拡張子ごと自動（それ以外を拡張子名フォルダへ、tmp/ini は除外）
                    Rule {
                        name: "残りを拡張子ごとに整理".into(),
                        enabled: true,
                        kind: RuleKind::AutoByExtension {
                            base: PathBuf::from(r"D:\整理済"),
                            exclude: vec!["tmp".into(), "ini".into()],
                        },
                        on_collision: CollisionPolicy::RenameNew,
                    },
                ],
            },
            Task {
                id: "task-photos".into(),
                name: "デジカメ写真をイベントごとに仕分け".into(),
                enabled: true,
                source_dir: PathBuf::from(r"D:\Photos\Import"),
                triggers: Triggers { manual: true, watch: false },
                rules: vec![
                    // ③ 日時でグループ分け（撮影日時、30分あいたら別イベント）
                    Rule {
                        name: "撮影日時でイベント分け".into(),
                        enabled: true,
                        kind: RuleKind::DateTimeGroup {
                            basis: DateBasis::default(),
                            gap: Gap { value: 30, unit: GapUnit::Minutes },
                            base: PathBuf::from(r"D:\Photos\整理済"),
                            naming: GroupNaming::LeadingDateTime,
                            only_extensions: vec![],
                        },
                        on_collision: CollisionPolicy::Ask,
                    },
                    // ④ 日付フォルダ（残りを年月フォルダへ）
                    Rule {
                        name: "残りを年月フォルダへ".into(),
                        enabled: true,
                        kind: RuleKind::DateFolder {
                            basis: DateBasis::default(),
                            base: PathBuf::from(r"D:\Photos\その他"),
                            template: r"%Y年\%Y-%M".into(),
                        },
                        on_collision: CollisionPolicy::Ask,
                    },
                ],
            },
        ],
    };
    config_io::save(path, &cfg)?;
    println!("サンプル config を書き出しました: {}", path.display());
    Ok(())
}
