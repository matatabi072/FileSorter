//! 実行オーケストレーション。CLI・GUI・監視(watcher)が共有する。
//!
//! 流れ:
//! 1. タスク内の各ファイルを「最初に一致したルール」でバケツ分け（優先順位制御）。
//! 2. 各バケツを処理:
//!    - 日時グループ(DateTimeGroup)は**バッチ**（全ファイルを時刻ソート→区切りで分割）。
//!    - それ以外は 1 ファイルずつ移動先を確定して移動。
//! 衝突ポリシー `Ask` はコールバックに委譲（CLI=既定選択、GUI=ダイアログ待ち）。

use crate::config::{GlobalSettings, GroupNaming, Rule, RuleKind, Task};
use crate::engine::{self, MoveRecord, Outcome, Plan};
use crate::{datetime, log, rules, template};
use chrono::{Duration, NaiveDateTime};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionChoice {
    Overwrite,
    Skip,
    RenameNew,
}

impl CollisionChoice {
    fn to_policy(self) -> crate::config::CollisionPolicy {
        use crate::config::CollisionPolicy as P;
        match self {
            CollisionChoice::Overwrite => P::Overwrite,
            CollisionChoice::Skip => P::Skip,
            CollisionChoice::RenameNew => P::RenameNew,
        }
    }
}

pub struct CollisionInfo {
    pub src: PathBuf,
    pub existing: PathBuf,
}

pub struct RunItem {
    pub src: PathBuf,
    pub target: Option<PathBuf>,
    pub outcome: String,
    pub error: Option<String>,
}

pub struct RunResult {
    pub run_id: String,
    pub items: Vec<RunItem>,
    pub moved: u32,
    pub skipped: u32,
    pub errors: u32,
    pub warnings: Vec<String>,
}

/// 指定タスク群を一括実行する。`resolver` は Ask 衝突時に `(選択, 以降すべてに適用)` を返す。
pub fn run_tasks<F>(
    settings: &GlobalSettings,
    tasks: &[Task],
    log_path: &Path,
    dry_run: bool,
    mut resolver: F,
) -> RunResult
where
    F: FnMut(&CollisionInfo) -> (CollisionChoice, bool),
{
    let run_id = format!("run-{}", chrono::Local::now().format("%Y%m%d-%H%M%S%.3f"));
    let mut result = RunResult {
        run_id: run_id.clone(),
        items: Vec::new(),
        moved: 0,
        skipped: 0,
        errors: 0,
        warnings: Vec::new(),
    };
    let mut sticky: Option<CollisionChoice> = None;

    for task in tasks.iter().filter(|t| t.enabled) {
        collect_loop_warnings(task, &mut result.warnings);

        let entries = match std::fs::read_dir(&task.source_dir) {
            Ok(e) => e,
            Err(e) => {
                result.errors += 1;
                result.warnings.push(format!("タスク「{}」: フォルダを読めません: {e}", task.name));
                continue;
            }
        };

        // バケツ分け: rules index -> ファイル一覧。
        let mut buckets: Vec<Vec<PathBuf>> = vec![Vec::new(); task.rules.len()];
        for entry in entries.flatten() {
            let src = entry.path();
            if !src.is_file() {
                continue; // 非再帰。
            }
            let ext = template::lower_ext(&src);
            if let Some(idx) = rules::first_match_index(&task.rules, &ext) {
                buckets[idx].push(src);
            }
        }

        for (idx, files) in buckets.into_iter().enumerate() {
            if files.is_empty() {
                continue;
            }
            let rule = &task.rules[idx];
            let mut resolve = |info: &CollisionInfo| -> CollisionChoice {
                if let Some(c) = sticky {
                    return c;
                }
                let (c, all) = resolver(info);
                if all {
                    sticky = Some(c);
                }
                c
            };

            match &rule.kind {
                RuleKind::DateTimeGroup { basis, gap, base, naming, .. } => {
                    let eff = rules::effective_base(base, &task.source_dir);
                    process_group(
                        settings,
                        rule,
                        *basis,
                        gap.to_minutes(),
                        &eff,
                        naming,
                        files,
                        &run_id,
                        log_path,
                        dry_run,
                        &mut resolve,
                        &mut result,
                    );
                }
                _ => {
                    for src in files {
                        let ext = template::lower_ext(&src);
                        let Some(dest_dir) =
                            rules::perfile_dest_dir(rule, &src, &ext, &task.source_dir)
                        else {
                            continue;
                        };
                        let item = move_to(
                            settings,
                            &src,
                            &dest_dir,
                            rule.on_collision,
                            &run_id,
                            log_path,
                            dry_run,
                            &mut resolve,
                        );
                        tally(&mut result, item);
                    }
                }
            }
        }
    }

    result
}

/// リアルタイム監視から 1 ファイルを処理する。各呼び出しが独立した run_id を持つ。
/// DateTimeGroup は 1 ファイルだけなので「そのファイルの日時フォルダ」に入れる。
pub fn process_one<F>(
    settings: &GlobalSettings,
    task: &Task,
    src: &Path,
    log_path: &Path,
    mut resolver: F,
) -> Option<RunItem>
where
    F: FnMut(&CollisionInfo) -> CollisionChoice,
{
    let run_id = format!("watch-{}", chrono::Local::now().format("%Y%m%d-%H%M%S%.3f"));
    let ext = template::lower_ext(src);
    let idx = rules::first_match_index(&task.rules, &ext)?;
    let rule = &task.rules[idx];

    let dest_dir = match &rule.kind {
        RuleKind::DateTimeGroup { basis, base, .. } => {
            let dt = datetime::resolve(src, basis)?;
            rules::effective_base(base, &task.source_dir)
                .join(template::sanitize_segment(&datetime_folder(dt)))
        }
        _ => rules::perfile_dest_dir(rule, src, &ext, &task.source_dir)?,
    };
    let mut resolve = |info: &CollisionInfo| resolver(info);
    Some(move_to(settings, src, &dest_dir, rule.on_collision, &run_id, log_path, false, &mut resolve))
}

/// 日時グループのバッチ処理。時刻ソート→区切り時間で分割→グループ毎のフォルダへ。
#[allow(clippy::too_many_arguments)]
fn process_group(
    settings: &GlobalSettings,
    rule: &Rule,
    basis: crate::config::DateBasis,
    gap_minutes: u64,
    base: &Path,
    naming: &GroupNaming,
    files: Vec<PathBuf>,
    run_id: &str,
    log_path: &Path,
    dry_run: bool,
    resolve: &mut dyn FnMut(&CollisionInfo) -> CollisionChoice,
    result: &mut RunResult,
) {
    // 各ファイルの基準日時を解決（取れなければエラーとして記録しスキップ）。
    let mut dated: Vec<(PathBuf, NaiveDateTime)> = Vec::new();
    for f in files {
        match datetime::resolve(&f, &basis) {
            Some(dt) => dated.push((f, dt)),
            None => {
                result.errors += 1;
                result.items.push(RunItem {
                    src: f,
                    target: None,
                    outcome: "Error".into(),
                    error: Some("基準日時を取得できません".into()),
                });
            }
        }
    }
    dated.sort_by_key(|(_, dt)| *dt);

    let gap = Duration::minutes(gap_minutes.max(0) as i64);
    let mut group_index = 0u32;
    let mut prev: Option<NaiveDateTime> = None;
    let mut current_dir: Option<PathBuf> = None;

    for (src, dt) in dated {
        let new_group = match prev {
            None => true,
            Some(p) => dt - p > gap,
        };
        if new_group {
            group_index += 1;
            let folder = match naming {
                GroupNaming::LeadingDateTime => datetime_folder(dt),
                GroupNaming::CustomSerial { prefix } => format!("{prefix}_{group_index:02}"),
            };
            current_dir = Some(base.join(template::sanitize_segment(&folder)));
        }
        prev = Some(dt);
        let dest_dir = current_dir.clone().unwrap_or_else(|| base.to_path_buf());

        let item =
            move_to(settings, &src, &dest_dir, rule.on_collision, run_id, log_path, dry_run, resolve);
        tally(result, item);
    }
}

/// 先頭日時フォルダ名（例: 2026-07-03_1430）。
fn datetime_folder(dt: NaiveDateTime) -> String {
    dt.format("%Y-%m-%d_%H%M").to_string()
}

/// 1 ファイルを dest_dir へ移動する共通処理。Ask は resolve に解決させる。
#[allow(clippy::too_many_arguments)]
fn move_to(
    settings: &GlobalSettings,
    src: &Path,
    dest_dir: &Path,
    on_collision: crate::config::CollisionPolicy,
    run_id: &str,
    log_path: &Path,
    dry_run: bool,
    resolve: &mut dyn FnMut(&CollisionInfo) -> CollisionChoice,
) -> RunItem {
    use crate::config::CollisionPolicy;

    let mut policy = on_collision;
    if policy == CollisionPolicy::Ask {
        let probe = Plan {
            src: src.to_path_buf(),
            dest_dir: dest_dir.to_path_buf(),
            policy,
            allow_cross_drive: settings.allow_cross_drive,
        };
        match engine::base_target(&probe) {
            Ok(t) if t.exists() => {
                let info = CollisionInfo { src: src.to_path_buf(), existing: t };
                policy = resolve(&info).to_policy();
            }
            _ => policy = CollisionPolicy::Skip,
        }
    }

    let plan = Plan {
        src: src.to_path_buf(),
        dest_dir: dest_dir.to_path_buf(),
        policy,
        allow_cross_drive: settings.allow_cross_drive,
    };
    match engine::execute(&plan, dry_run) {
        Ok((target, outcome)) => {
            let label = format!("{outcome:?}");
            let moved = !matches!(outcome, Outcome::Skipped(_) | Outcome::DryRun);
            if moved && !dry_run && settings.write_log {
                let rec = MoveRecord {
                    run_id: run_id.to_string(),
                    timestamp: chrono::Local::now().to_rfc3339(),
                    from: src.to_path_buf(),
                    to: target.clone(),
                    outcome: label.clone(),
                };
                let _ = log::append(log_path, &rec);
            }
            RunItem { src: src.to_path_buf(), target: Some(target), outcome: label, error: None }
        }
        Err(e) => RunItem {
            src: src.to_path_buf(),
            target: None,
            outcome: "Error".into(),
            error: Some(e.to_string()),
        },
    }
}

fn tally(result: &mut RunResult, item: RunItem) {
    if item.error.is_some() {
        result.errors += 1;
    } else if item.outcome.starts_with("Skipped") {
        result.skipped += 1;
    } else if item.outcome != "DryRun" {
        result.moved += 1;
    }
    result.items.push(item);
}

/// 無限ループの警告を集める。
///
/// 生成系(拡張子ごと自動／日付／日時グループ／テンプレート)は必ず**サブフォルダ**を作るので、
/// 監視元フォルダ内に整理しても（非再帰監視では）サブフォルダは再検知されず安全。
/// 危険なのは「移動先が監視元フォルダそのもの」になる場合＝固定フォルダに監視元自身を
/// 指定したケースだけ。ここだけを警告・除外対象にする。
pub fn collect_loop_warnings(task: &Task, out: &mut Vec<String>) {
    for rule in &task.rules {
        if rule_moves_into_source_root(task, rule) {
            out.push(format!(
                "タスク「{}」ルール「{}」: 移動先が監視元フォルダそのものです（監視時に無限ループの恐れ）",
                task.name, rule.name
            ));
        }
    }
}

/// このルールがファイルを「監視元フォルダ直下」に置く（＝非再帰監視で再検知される）か。
fn rule_moves_into_source_root(task: &Task, rule: &Rule) -> bool {
    use crate::config::Destination;
    if let RuleKind::Extensions { destination: Destination::Fixed { path }, .. } = &rule.kind {
        if !path.as_os_str().is_empty() {
            return engine::same_dir(path, &task.source_dir);
        }
    }
    false
}
