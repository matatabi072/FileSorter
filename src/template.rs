//! 命名マクロの展開と、生成パスのサニタイズ。
//!
//! 対応マクロ:
//!   %Y  … 年 4 桁
//!   %M  … 月 2 桁（ゼロ埋め）
//!   %D  … 日 2 桁（ゼロ埋め）
//!   %EXT … 拡張子（小文字統一、ドットなし）
//!
//! テンプレートは `\` または `/` を階層区切りとして解釈し、各セグメントを個別に
//! サニタイズする（区切り文字自体は消さない）。

use chrono::{Datelike, NaiveDateTime};
use std::path::{Path, PathBuf};

/// テンプレート文字列を展開して相対サブパスを組み立てる。
///
/// - `date` が None の場合、日付マクロ（%Y/%M/%D）は "unknown_date" などに落ちる。
/// - `ext` は元ファイルの拡張子（小文字、ドットなし。無ければ "noext"）。
pub fn expand(template: &str, date: Option<NaiveDateTime>, ext: &str) -> PathBuf {
    // %EXT を先に置換（他のマクロと衝突しないが順序を明示）。
    let mut s = template.replace("%EXT", if ext.is_empty() { "noext" } else { ext });

    match date {
        Some(dt) => {
            s = s
                .replace("%Y", &format!("{:04}", dt.year()))
                .replace("%M", &format!("{:02}", dt.month()))
                .replace("%D", &format!("{:02}", dt.day()));
        }
        None => {
            // 日付が取れないファイルを日付フォルダに入れようとしたケースの保険。
            s = s
                .replace("%Y", "unknown")
                .replace("%M", "00")
                .replace("%D", "00");
        }
    }

    sanitize_relative(&s)
}

/// 展開後の文字列を、階層を保ったまま安全な相対パスに変換する。
fn sanitize_relative(s: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for segment in s.split(['\\', '/']) {
        let seg = sanitize_segment(segment);
        if !seg.is_empty() {
            out.push(seg);
        }
    }
    out
}

/// 1 セグメント（フォルダ名／ファイル名）を Windows で有効な名前に矯正する。
pub fn sanitize_segment(name: &str) -> String {
    // Windows で使えない文字を _ に置換。
    let mut cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_', // 制御文字
            c => c,
        })
        .collect();

    // 末尾のスペース・ドットは Windows が黙って削るので明示的に除去。
    cleaned = cleaned.trim().trim_end_matches('.').trim().to_string();

    if cleaned.is_empty() {
        return String::new();
    }

    // 予約デバイス名（CON, PRN, AUX, NUL, COM1-9, LPT1-9）は拡張子付きでも危険。
    let stem_upper = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    const RESERVED: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let is_com_lpt = (stem_upper.starts_with("COM") || stem_upper.starts_with("LPT"))
        && stem_upper.len() == 4
        && stem_upper.as_bytes()[3].is_ascii_digit()
        && stem_upper.as_bytes()[3] != b'0';
    if RESERVED.contains(&stem_upper.as_str()) || is_com_lpt {
        cleaned = format!("_{cleaned}");
    }

    cleaned
}

/// 拡張子を小文字・ドットなしで取り出す。無ければ空文字。
pub fn lower_ext(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Windows の MAX_PATH(260) 対策。長すぎるパスに `\\?\` プレフィックスを付ける。
/// 既に付いている／UNC の場合はそのまま返す。
pub fn with_long_path_prefix(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s.len() < 250 || s.starts_with("\\\\?\\") || s.starts_with("\\\\") {
        return path.to_path_buf();
    }
    // 絶対パスのみ対象（相対だと \\?\ は使えない）。
    if path.is_absolute() {
        PathBuf::from(format!("\\\\?\\{s}"))
    } else {
        path.to_path_buf()
    }
}
