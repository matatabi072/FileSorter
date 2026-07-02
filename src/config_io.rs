//! config.json の読み書き。
//!
//! 保存先は「exe と同じディレクトリ」を基本とするが、Program Files 等に置かれて
//! 書き込めない場合に備え、%APPDATA%\FileSorter\config.json にフォールバックする。

use crate::config::Config;
use std::io;
use std::path::{Path, PathBuf};

/// config.json の探索・保存先を決める。
///
/// 読み込み優先度: exe 隣 → APPDATA。
/// 保存先: exe 隣が書けるならそこ、無理なら APPDATA。
pub fn config_path_for_read() -> PathBuf {
    let beside = beside_exe_path();
    if beside.exists() {
        return beside;
    }
    let appdata = appdata_path();
    if appdata.exists() {
        return appdata;
    }
    // どちらも無ければ、保存先の既定（exe 隣）を返す。
    beside
}

/// 書き込み可能な保存先を選ぶ。exe 隣に試し書きして失敗したら APPDATA。
pub fn config_path_for_write() -> io::Result<PathBuf> {
    let beside = beside_exe_path();
    if let Some(dir) = beside.parent() {
        if is_writable(dir) {
            return Ok(beside);
        }
    }
    let appdata = appdata_path();
    if let Some(dir) = appdata.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(appdata)
}

fn beside_exe_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("config.json")))
        .unwrap_or_else(|| PathBuf::from("config.json"))
}

fn appdata_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("FileSorter").join("config.json")
}

/// ディレクトリに試し書きして書き込み可否を判定する。
fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(".file_sorter_write_test.tmp");
    match std::fs::write(&probe, b"") {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// config を読み込む。ファイルが無ければ既定を返す（初回起動）。
pub fn load(path: &Path) -> io::Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let cfg: Config = serde_json::from_str(&text)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(cfg)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e),
    }
}

/// config を保存する。破損防止のため一時ファイルに書いてから原子的に置き換える。
pub fn save(path: &Path, cfg: &Config) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes())?;
    // 同一ディレクトリ内なので rename は原子的に働く。
    std::fs::rename(&tmp, path)?;
    Ok(())
}
