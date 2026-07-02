//! ファイルの「基準日」を解決する。
//!
//! 優先順位チェーン:
//!   primary = ExifOriginal のとき … Exif の DateTimeOriginal → 無ければ exif_fallback
//!   primary = Created / Modified のとき … ファイルメタデータを直接使う
//!
//! Exif が無いファイル（PNG・スクショ・PDF・zip 等）でも必ず日付が取れるよう、
//! 最終的にはファイルメタデータに落ちる設計。

use crate::config::{DateBasis, DateSource};
use chrono::{DateTime, Local, NaiveDateTime};
use std::fs;
use std::path::Path;
use std::time::SystemTime;

/// 基準日を解決する。取得できなければ None（＝日付マクロ/日付条件が使えない）。
pub fn resolve(path: &Path, basis: &DateBasis) -> Option<NaiveDateTime> {
    match basis.primary {
        DateSource::ExifOriginal => {
            exif_original(path).or_else(|| from_metadata(path, basis.exif_fallback))
        }
        DateSource::Created => from_metadata(path, DateSource::Created),
        DateSource::Modified => from_metadata(path, DateSource::Modified),
    }
}

/// Exif の DateTimeOriginal（"YYYY:MM:DD HH:MM:SS"）を読む。
fn exif_original(path: &Path) -> Option<NaiveDateTime> {
    let file = fs::File::open(path).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let exif = exif::Reader::new()
        .read_from_container(&mut reader)
        .ok()?;
    let field = exif.get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)?;
    let text = field.display_value().to_string();
    // Exif の日時は "2026:07:03 12:34:56" 形式。タイムゾーン情報は持たない。
    NaiveDateTime::parse_from_str(&text, "%Y:%m:%d %H:%M:%S").ok()
}

/// ファイルメタデータ（作成/更新）から取得し、ローカル時間の naive に変換する。
fn from_metadata(path: &Path, source: DateSource) -> Option<NaiveDateTime> {
    let meta = fs::metadata(path).ok()?;
    let system_time: SystemTime = match source {
        DateSource::Created => meta.created().ok()?,
        DateSource::Modified => meta.modified().ok()?,
        // ここには来ない（Exif は上位で処理済み）。安全側で更新日時。
        DateSource::ExifOriginal => meta.modified().ok()?,
    };
    let dt: DateTime<Local> = system_time.into();
    Some(dt.naive_local())
}
