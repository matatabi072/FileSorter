//! 移動エンジン。ファイル振り分けの心臓部。
//!
//! 設計上の絶対ルール:
//!   1. 別ボリューム間は rename できない → copy+delete にフォールバック。
//!   2. copy+delete では「コピー完全成功を確認してから元を削除」。逆順にすると両方失う。
//!   3. すべての移動を MoveRecord として記録できる（手動 Undo の生命線）。
//!   4. ドライラン時は一切の書き込みをしない（プレビュー専用）。

use crate::config::CollisionPolicy;
use crate::template::{sanitize_segment, with_long_path_prefix};
use std::path::{Component, Path, PathBuf, Prefix};
use std::{fs, io};

/// 1 ファイルの移動結果。
#[derive(Debug, Clone)]
pub enum Outcome {
    /// 同一ボリューム内で rename 完了。
    Renamed,
    /// 別ボリュームへ copy+delete 完了。
    Copied,
    /// 衝突を回避して連番名で移動。
    RenamedToNew,
    /// 既存を上書きして移動。
    Overwritten,
    /// スキップ（元フォルダに残した）。
    Skipped(String),
    /// ドライラン（実際には何もしていない）。
    DryRun,
}

/// 監査ログ 1 行分。JSON Lines で追記する。
/// `run_id` は 1 回の実行（手動/監視の 1 バッチ）を束ねる ID で、Undo の単位になる。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MoveRecord {
    #[serde(default)]
    pub run_id: String,
    pub timestamp: String,
    pub from: PathBuf,
    pub to: PathBuf,
    pub outcome: String,
}

/// 移動計画。ルール評価結果から作られ、これを実行する。
pub struct Plan {
    pub src: PathBuf,
    /// ルールが決めた移動先ディレクトリ（未作成でよい）。
    pub dest_dir: PathBuf,
    /// 衝突時ポリシー。
    pub policy: CollisionPolicy,
    /// 別ボリューム移動を許すか（GlobalSettings.allow_cross_drive）。
    pub allow_cross_drive: bool,
}

/// 衝突を連番回避する前の「素の移動先」を計算する（ファイル名はサニタイズ済み）。
/// 衝突検出の単一情報源。実行前の GUI 事前確認でも使う。
pub fn base_target(plan: &Plan) -> io::Result<PathBuf> {
    let file_name = plan
        .src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ファイル名が取得できません"))?;
    let file_name = sanitize_segment(&file_name.to_string_lossy());
    Ok(plan.dest_dir.join(file_name))
}

/// 計画を実行する。dry_run=true なら書き込みは一切せず結果予測だけ返す。
///
/// 戻り値: (実際に置かれた/置かれる予定のパス, 結果)
pub fn execute(plan: &Plan, dry_run: bool) -> io::Result<(PathBuf, Outcome)> {
    // 安全網: 移動先が絶対パスでない＝起点フォルダ未設定など。相対パスだと
    // プロセスの作業フォルダ基準で作られて事故るので、移動せずエラーにする。
    if !plan.dest_dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "移動先フォルダが未設定です（起点フォルダを指定してください）",
        ));
    }

    // 別ボリューム制限のチェック（許可されていなければ早期にスキップ）。
    let cross = !same_volume(&plan.src, &plan.dest_dir);
    if cross && !plan.allow_cross_drive {
        return Ok((
            plan.src.clone(),
            Outcome::Skipped("別ドライブへの移動が無効化されています".into()),
        ));
    }

    let base = base_target(plan)?;
    let mut target = base.clone();

    // 衝突判定とポリシー適用。
    if target.exists() {
        match plan.policy {
            CollisionPolicy::Skip => {
                return Ok((plan.src.clone(), Outcome::Skipped("同名ファイルが存在".into())));
            }
            CollisionPolicy::Ask => {
                // 呼び出し側（GUI）がダイアログで解決すべきケース。
                // エンジン単体では判断できないのでエラーで通知する。
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "collision:ask", // 呼び出し側がこの合図でダイアログを出す
                ));
            }
            CollisionPolicy::RenameNew => {
                let name = base.file_name().unwrap_or_default().to_string_lossy();
                target = next_available_name(&plan.dest_dir, &name);
            }
            CollisionPolicy::Overwrite => { /* target のまま上書き */ }
        }
    }

    if dry_run {
        return Ok((target, Outcome::DryRun));
    }

    // ここから実書き込み。移動先ディレクトリを用意する。
    fs::create_dir_all(&plan.dest_dir)?;

    let overwriting = target.exists() && matches!(plan.policy, CollisionPolicy::Overwrite);
    let renamed_new = matches!(plan.policy, CollisionPolicy::RenameNew) && target != base;

    move_file(&plan.src, &target, cross)?;

    let outcome = if overwriting {
        Outcome::Overwritten
    } else if renamed_new {
        Outcome::RenamedToNew
    } else if cross {
        Outcome::Copied
    } else {
        Outcome::Renamed
    };
    Ok((target, outcome))
}

/// Undo 用。`to` にあるファイルを元の `from` の場所へ戻す。
///
/// 戻り値: 実際に戻したパス（元の場所が埋まっていれば連番回避した先）。
/// Undo は絶対に何も壊さない方針なので、衝突時は必ず RenameNew 相当で退避する。
pub fn restore(from: &Path, to: &Path, allow_cross_drive: bool) -> io::Result<PathBuf> {
    if !to.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "戻す対象が移動先に存在しません（既に移動/削除された可能性）",
        ));
    }
    let dest_dir = from
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "戻し先の親フォルダが不明"))?;
    let file_name = from
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "戻し先のファイル名が不明"))?;

    let cross = !same_volume(to, dest_dir);
    if cross && !allow_cross_drive {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            "別ドライブへの復元が無効化されています",
        ));
    }

    fs::create_dir_all(dest_dir)?;
    let mut target = dest_dir.join(&file_name);
    if target.exists() {
        target = next_available_name(dest_dir, &file_name);
    }
    move_file(to, &target, cross)?;
    Ok(target)
}

/// 実移動。同一ボリュームなら rename、別ボリュームは copy→delete。
fn move_file(src: &Path, dst: &Path, cross: bool) -> io::Result<()> {
    let src_l = with_long_path_prefix(src);
    let dst_l = with_long_path_prefix(dst);

    if !cross {
        // まず rename を試し、CrossesDevices 等で失敗したら copy+delete に落ちる保険。
        match fs::rename(&src_l, &dst_l) {
            Ok(()) => return Ok(()),
            Err(_) => return copy_then_delete(&src_l, &dst_l),
        }
    }
    copy_then_delete(&src_l, &dst_l)
}

/// コピー成功（サイズ一致）を確認してから元を削除する。
fn copy_then_delete(src: &Path, dst: &Path) -> io::Result<()> {
    let src_len = fs::metadata(src)?.len();
    let copied = fs::copy(src, dst)?;
    if copied != src_len {
        // コピーが不完全。中途半端な移動先を消し、元は絶対に消さない。
        let _ = fs::remove_file(dst);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("コピーサイズ不一致 (src={src_len}, dst={copied})"),
        ));
    }
    // ここまで来て初めて元を削除。
    fs::remove_file(src)?;
    Ok(())
}

/// dir 内で `name` が空いていなければ `stem_1.ext`, `stem_2.ext`... を探す。
fn next_available_name(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = p.extension().and_then(|s| s.to_str());

    for n in 1..u32::MAX {
        let candidate_name = match ext {
            Some(e) => format!("{stem}_{n}.{e}"),
            None => format!("{stem}_{n}"),
        };
        let candidate = dir.join(&candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    // 事実上到達しない。
    dir.join(name)
}

/// 2 つのパスが同一ボリューム（ドライブ）かを判定する。
/// Windows のドライブレターは大文字小文字を区別しない。
fn same_volume(a: &Path, b: &Path) -> bool {
    match (volume_id(a), volume_id(b)) {
        (Some(va), Some(vb)) => va.eq_ignore_ascii_case(&vb),
        // どちらか判定不能なら安全側（別ボリューム扱い）で copy+delete に倒す。
        _ => false,
    }
}

/// パスのボリューム識別子（"C:" や UNC のサーバ\共有名）を取り出す。
fn volume_id(path: &Path) -> Option<String> {
    // 相対パスは絶対化してからプレフィックスを見る。
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    for comp in abs.components() {
        if let Component::Prefix(pre) = comp {
            return Some(match pre.kind() {
                Prefix::Disk(d) | Prefix::VerbatimDisk(d) => format!("{}:", d as char),
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    format!("\\\\{}\\{}", server.to_string_lossy(), share.to_string_lossy())
                }
                Prefix::DeviceNS(s) => s.to_string_lossy().into_owned(),
                Prefix::Verbatim(s) => s.to_string_lossy().into_owned(),
            });
        }
    }
    None
}

/// 2 つのフォルダが実体として同じかを判定する（正規化して比較、失敗時は生比較）。
pub fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

