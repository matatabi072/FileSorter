//! 設定スキーマ。exe と同じディレクトリの `config.json` に永続化する。
//!
//! 方針:
//! - 追加フィールドは `#[serde(default)]` を基本にし、旧 config でも極力読めるようにする。
//! - ルールは「振り分け方式(RuleKind)」で表現する。GUI の「どう振り分ける？」選択と一対一。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 現在の config スキーマバージョン。破壊的変更時にインクリメントする。
pub const CONFIG_VERSION: u32 = 2;

/// config.json のルート。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub settings: GlobalSettings,
    #[serde(default)]
    pub tasks: Vec<Task>,
}

impl Default for Config {
    fn default() -> Self {
        Config { version: CONFIG_VERSION, settings: GlobalSettings::default(), tasks: Vec::new() }
    }
}

fn default_version() -> u32 {
    CONFIG_VERSION
}

/// アプリ全体の設定。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalSettings {
    /// 別ドライブ（別ボリューム）への移動を許可するか。既定 true。
    #[serde(default = "default_true")]
    pub allow_cross_drive: bool,
    /// イベントトリガーで「書き込み完了」とみなすまでの静穏時間（ミリ秒）。
    #[serde(default = "default_settle_ms")]
    pub settle_ms: u64,
    /// 移動ログ（操作履歴）を残すか。手動 Undo の生命線なので既定 true。
    #[serde(default = "default_true")]
    pub write_log: bool,
    /// 新規作成時もフォームを使わず、いきなりダイアログ／簡易入力で作るか（上級者向け）。
    #[serde(default)]
    pub skip_new_form: bool,
}

impl Default for GlobalSettings {
    fn default() -> Self {
        GlobalSettings {
            allow_cross_drive: true,
            settle_ms: 1500,
            write_log: true,
            skip_new_form: false,
        }
    }
}

/// 監視・処理対象の「仕分け元フォルダ × ルールセット」の単位。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    /// 内部識別子（並べ替え・削除で使う安定 ID）。
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 仕分け元フォルダ。
    pub source_dir: PathBuf,
    #[serde(default)]
    pub triggers: Triggers,
    /// ルールは Vec の順序＝優先順位。上から評価し、最初に一致したものを適用する。
    #[serde(default)]
    pub rules: Vec<Rule>,
}

/// 実行タイミング（二面性トリガー）。両方 OFF も許容（一時停止の意味）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Triggers {
    #[serde(default = "default_true")]
    pub manual: bool,
    #[serde(default)]
    pub watch: bool,
}

impl Default for Triggers {
    fn default() -> Self {
        Triggers { manual: true, watch: false }
    }
}

/// 1 ルール = 振り分け方式(kind) ＋ 衝突ポリシー。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub kind: RuleKind,
    #[serde(default)]
    pub on_collision: CollisionPolicy,
}

/// 振り分け方式。GUI の「どう振り分ける？」と一対一に対応する。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum RuleKind {
    /// ① 拡張子ごと自動: 除外拡張子以外の全ファイルを 基点\<拡張子名> へ。
    AutoByExtension {
        base: PathBuf,
        /// 振り分けから除外する拡張子（小文字・ドットなし）。
        #[serde(default)]
        exclude: Vec<String>,
    },
    /// ② 指定した拡張子だけ → 移動先は固定 or 自動生成（マクロ）。
    Extensions {
        /// 対象拡張子（小文字・ドットなし）。
        extensions: Vec<String>,
        destination: Destination,
        /// 移動先が Template で日付マクロを使う場合の基準日。
        #[serde(default)]
        date_basis: DateBasis,
    },
    /// ③ 日時でグループ分け: 基準日時でソートし、区切り時間以上あいたら別グループへ。
    DateTimeGroup {
        #[serde(default)]
        basis: DateBasis,
        gap: Gap,
        base: PathBuf,
        naming: GroupNaming,
        /// 対象拡張子を絞る場合（空＝全ファイル対象）。
        #[serde(default)]
        only_extensions: Vec<String>,
    },
    /// ④ 日付フォルダ: 全対象ファイルを日付マクロ(%Y-%M 等)で自動生成フォルダへ。
    DateFolder {
        #[serde(default)]
        basis: DateBasis,
        base: PathBuf,
        template: String,
    },
}

/// 移動先の決め方（②で使用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Destination {
    /// 既存フォルダを直接指定（例: `D:\Documents\PDF`）。
    Fixed { path: PathBuf },
    /// マクロテンプレートから動的にフォルダを生成。base 直下に展開結果を作る。
    Template { base: PathBuf, template: String },
}

/// 日時グループ分けの「区切り時間」。値＋単位で保持し、GUI 表示と往復できる。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Gap {
    pub value: u64,
    pub unit: GapUnit,
}

impl Gap {
    pub fn to_minutes(&self) -> u64 {
        match self.unit {
            GapUnit::Minutes => self.value,
            GapUnit::Hours => self.value.saturating_mul(60),
            GapUnit::Days => self.value.saturating_mul(60 * 24),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GapUnit {
    Minutes,
    Hours,
    Days,
}

/// 日時グループのフォルダ命名。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "style", rename_all = "snake_case")]
pub enum GroupNaming {
    /// 先頭ファイルの日時（例: 2026-07-03_1430）。
    LeadingDateTime,
    /// 任意名＋連番（例: イベント_01）。
    CustomSerial { prefix: String },
}

/// 日付の基準（撮影日時優先など）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DateBasis {
    #[serde(default)]
    pub primary: DateSource,
    /// primary=ExifOriginal で Exif が無い場合のフォールバック先。既定 Modified。
    #[serde(default = "default_fallback_source")]
    pub exif_fallback: DateSource,
}

impl Default for DateBasis {
    fn default() -> Self {
        DateBasis { primary: DateSource::ExifOriginal, exif_fallback: DateSource::Modified }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    #[default]
    ExifOriginal,
    Created,
    Modified,
}

/// 同名衝突時の挙動。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPolicy {
    #[default]
    Ask,
    Overwrite,
    Skip,
    RenameNew,
}

fn default_true() -> bool {
    true
}
fn default_settle_ms() -> u64 {
    1500
}
fn default_fallback_source() -> DateSource {
    DateSource::Modified
}
