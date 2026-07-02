//! ルール評価。上から順に「このファイルはどのルールに属すか」を判定する（優先順位制御）。
//! 実際の移動先は、日時グループ以外はここで確定できる。日時グループはバッチ計算が要るため
//! runner 側で処理する。

use crate::config::{Destination, Rule, RuleKind};
use crate::{datetime, template};
use std::path::{Path, PathBuf};

/// enabled なルールを上から見て、最初にこのファイル（拡張子）が属すルールの index を返す。
pub fn first_match_index(rules: &[Rule], ext: &str) -> Option<usize> {
    rules
        .iter()
        .enumerate()
        .filter(|(_, r)| r.enabled)
        .find(|(_, r)| rule_matches(r, ext))
        .map(|(i, _)| i)
}

/// このファイル（拡張子）がルールの対象か。
pub fn rule_matches(rule: &Rule, ext: &str) -> bool {
    match &rule.kind {
        RuleKind::AutoByExtension { exclude, .. } => {
            // 拡張子のあるファイルのみ。除外リストにあるものは対象外。
            !ext.is_empty() && !exclude.iter().any(|e| e.eq_ignore_ascii_case(ext))
        }
        RuleKind::Extensions { extensions, .. } => {
            extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))
        }
        RuleKind::DateTimeGroup { only_extensions, .. } => {
            only_extensions.is_empty() || only_extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))
        }
        RuleKind::DateFolder { .. } => true, // 到達した全ファイルが対象。
    }
}

/// 自動生成の起点フォルダ。空欄なら仕分け元フォルダ内に作る（＝その場で整理）。
pub fn effective_base(base: &Path, source_dir: &Path) -> PathBuf {
    if base.as_os_str().is_empty() {
        source_dir.to_path_buf()
    } else {
        base.to_path_buf()
    }
}

/// 日時グループ以外の移動先ディレクトリを確定する。DateTimeGroup は None（runner で計算）。
pub fn perfile_dest_dir(rule: &Rule, file: &Path, ext: &str, source_dir: &Path) -> Option<PathBuf> {
    match &rule.kind {
        RuleKind::AutoByExtension { base, .. } => Some(effective_base(base, source_dir).join(ext)),
        RuleKind::Extensions { destination, date_basis, .. } => Some(match destination {
            // 固定フォルダは明示指定が前提（空なら安全網でエラー）。
            Destination::Fixed { path } => path.clone(),
            Destination::Template { base, template } => {
                let date = datetime::resolve(file, date_basis);
                effective_base(base, source_dir).join(template::expand(template, date, ext))
            }
        }),
        RuleKind::DateFolder { basis, base, template } => {
            let date = datetime::resolve(file, basis);
            Some(effective_base(base, source_dir).join(template::expand(template, date, ext)))
        }
        RuleKind::DateTimeGroup { .. } => None,
    }
}
