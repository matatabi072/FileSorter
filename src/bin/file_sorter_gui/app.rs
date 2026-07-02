//! FileSorter GUI 本体。
//!
//! 操作イメージ（ユーザー合意済み）:
//! - メイン画面はタスク名だけの一覧。クリックで**そのタスク名の直下にインライン展開**して編集。
//! - 有効/無効は普通のチェックボックス。無効でも行は消えない。削除は🗑で分離。
//! - ルールは表で管理。「ルールを追加」で方式（①拡張子ごと自動 ②指定拡張子 ③日時グループ
//!   ④日付フォルダ）を選び、その方式に必要な欄だけ入力。
//! - 実行はワーカースレッドで回し、衝突(Ask)は channel でダイアログに委譲。

use crate::window_state::WindowState;
use eframe::egui;
use egui::{Color32, RichText};
use file_sorter::config::{
    CollisionPolicy, Config, DateBasis, DateSource, Destination, Gap, GapUnit, GroupNaming, Rule,
    RuleKind, Task, Triggers,
};
use file_sorter::runner::{CollisionChoice, RunResult};
use file_sorter::{config_io, runner, undo};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

const COMMON_EXTS: &[&str] =
    &["jpg", "jpeg", "png", "gif", "heic", "pdf", "docx", "xlsx", "pptx", "txt", "zip", "mp4", "mov"];
/// 除外拡張子としてよく指定するもの。
const COMMON_EXCLUDES: &[&str] = &["tmp", "ini", "log", "bak", "db", "part", "crdownload"];
/// フォルダ自動生成でよく使うテンプレート。
const COMMON_TEMPLATES: &[&str] =
    &[r"%Y年\%Y-%M", r"%Y-%M", r"%Y\%M\%D", r"%Y-%M-%D", r"整理済_%EXT", r"%Y年\%Y-%M_%D"];

struct CollisionReq {
    src: PathBuf,
    existing: PathBuf,
}
type CollisionResp = (CollisionChoice, bool);

struct Job {
    _handle: JoinHandle<()>,
    req_rx: mpsc::Receiver<CollisionReq>,
    resp_tx: mpsc::Sender<CollisionResp>,
    done_rx: mpsc::Receiver<RunResult>,
    is_undo: bool,
}

/// リアルタイム監視ジョブ。stop を立てるとワーカーが終了する。
struct WatchJob {
    stop: Arc<AtomicBool>,
    _handle: JoinHandle<()>,
    moves_rx: mpsc::Receiver<String>,
}

pub struct App {
    config: Config,
    config_path: PathBuf,
    window_state: WindowState,

    /// インライン展開して編集中のタスク index（None=一覧のみ）。
    expanded: Option<usize>,
    /// ルール編集フォーム（追加 or 既存編集）。
    rule_editor: Option<RuleEditor>,

    job: Option<Job>,
    pending: Option<CollisionReq>,
    apply_all: bool,
    last_result: Option<RunResult>,
    status: String,

    watch: Option<WatchJob>,
    watch_log: Vec<String>,
    show_settings: bool,
}

/// ルール編集フォームの状態。
struct RuleEditor {
    task_idx: usize,
    /// 既存ルールの編集なら Some(index)、新規なら None。
    rule_idx: Option<usize>,
    draft: RuleDraft,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Method {
    AutoExt,
    Extensions,
    DateGroup,
    DateFolder,
}

/// 方式ごとの入力欄をすべて保持する下書き（保存時に Rule へ変換）。
struct RuleDraft {
    name: String,
    method: Method,
    collision: CollisionPolicy,
    // ① 拡張子ごと自動
    auto_base: String,
    auto_exclude: Vec<String>,
    auto_typing: String,
    // ② 指定拡張子
    ext_list: Vec<String>,
    ext_typing: String,
    ext_is_template: bool,
    ext_fixed: String,
    ext_tmpl_base: String,
    ext_template: String,
    // ③ 日時グループ
    dg_basis: DateBasis,
    dg_gap: String,
    dg_unit: GapUnit,
    dg_base: String,
    dg_custom: bool,
    dg_prefix: String,
    // ④ 日付フォルダ
    df_basis: DateBasis,
    df_base: String,
    df_template: String,
}

impl Default for RuleDraft {
    fn default() -> Self {
        RuleDraft {
            name: "新しいルール".into(),
            method: Method::AutoExt,
            collision: CollisionPolicy::Ask,
            auto_base: String::new(),
            auto_exclude: vec!["tmp".into(), "ini".into()],
            auto_typing: String::new(),
            ext_list: Vec::new(),
            ext_typing: String::new(),
            ext_is_template: false,
            ext_fixed: String::new(),
            ext_tmpl_base: String::new(),
            ext_template: r"%Y年\%Y-%M".into(),
            dg_basis: DateBasis::default(),
            dg_gap: "30".into(),
            dg_unit: GapUnit::Minutes,
            dg_base: String::new(),
            dg_custom: false,
            dg_prefix: "イベント".into(),
            df_basis: DateBasis::default(),
            df_base: String::new(),
            df_template: r"%Y年\%Y-%M".into(),
        }
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        crate::fonts::install_japanese_font(&cc.egui_ctx);
        crate::fonts::install_ui_style(&cc.egui_ctx);
        let config_path = config_io::config_path_for_read();
        let config = config_io::load(&config_path).unwrap_or_default();
        let status = format!("config: {}", config_path.display());
        Self {
            config,
            config_path,
            window_state: WindowState::load(),
            expanded: None,
            rule_editor: None,
            job: None,
            pending: None,
            apply_all: false,
            last_result: None,
            status,
            watch: None,
            watch_log: Vec::new(),
            show_settings: false,
        }
    }

    fn log_path(&self) -> PathBuf {
        self.config_path.parent().unwrap_or_else(|| Path::new(".")).join("file_sorter.log.jsonl")
    }

    fn save_config(&mut self) {
        let path = config_io::config_path_for_write().unwrap_or_else(|_| self.config_path.clone());
        match config_io::save(&path, &self.config) {
            Ok(()) => {
                self.config_path = path;
                self.status = "設定を保存しました。".into();
            }
            Err(e) => self.status = format!("保存失敗: {e}"),
        }
    }

    /// config 内で既に使われているフォルダ一覧（移動先の履歴として使う）。
    fn known_folders(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        let mut push = |p: &Path| {
            let s = p.display().to_string();
            if !s.is_empty() && !v.contains(&s) {
                v.push(s);
            }
        };
        for t in &self.config.tasks {
            push(&t.source_dir);
            for r in &t.rules {
                match &r.kind {
                    RuleKind::AutoByExtension { base, .. } => push(base),
                    RuleKind::DateTimeGroup { base, .. } => push(base),
                    RuleKind::DateFolder { base, .. } => push(base),
                    RuleKind::Extensions { destination, .. } => match destination {
                        Destination::Fixed { path } => push(path),
                        Destination::Template { base, .. } => push(base),
                    },
                }
            }
        }
        v
    }

    /// 有効なタスクをすべて実行する（ツールバーの「すべて実行」）。
    fn start_run(&mut self, dry_run: bool) {
        let tasks: Vec<Task> = self.config.tasks.iter().filter(|t| t.enabled).cloned().collect();
        self.spawn_run(tasks, dry_run);
    }

    /// 1 タスクだけ実行する。チェック（enabled）は触らず、そのタスクを強制的に対象にする。
    fn start_run_one(&mut self, task_idx: usize, dry_run: bool) {
        let mut task = self.config.tasks[task_idx].clone();
        task.enabled = true; // チェックに関係なく実行。config 側は変更しない。
        self.spawn_run(vec![task], dry_run);
    }

    fn spawn_run(&mut self, tasks: Vec<Task>, dry_run: bool) {
        if self.job.is_some() {
            return;
        }
        let settings = self.config.settings.clone();
        let log_path = self.log_path();
        let (req_tx, req_rx) = mpsc::channel();
        let (resp_tx, resp_rx) = mpsc::channel::<CollisionResp>();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let res = runner::run_tasks(&settings, &tasks, &log_path, dry_run, |info| {
                let _ = req_tx
                    .send(CollisionReq { src: info.src.clone(), existing: info.existing.clone() });
                resp_rx.recv().unwrap_or((CollisionChoice::Skip, false))
            });
            let _ = done_tx.send(res);
        });
        self.job = Some(Job { _handle: handle, req_rx, resp_tx, done_rx, is_undo: false });
        self.apply_all = false;
        self.status = if dry_run { "ドライラン中…".into() } else { "実行中…".into() };
    }

    fn start_undo(&mut self) {
        if self.job.is_some() {
            return;
        }
        let allow = self.config.settings.allow_cross_drive;
        let log_path = self.log_path();
        let (_req_tx, req_rx) = mpsc::channel();
        let (resp_tx, _resp_rx) = mpsc::channel::<CollisionResp>();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let report = undo::undo(&log_path, None, allow, false).unwrap_or(undo::UndoReport {
                restored: 0,
                failed: 0,
                run_id: String::new(),
            });
            let _ = done_tx.send(RunResult {
                run_id: report.run_id,
                items: Vec::new(),
                moved: report.restored,
                skipped: 0,
                errors: report.failed,
                warnings: Vec::new(),
            });
        });
        self.job = Some(Job { _handle: handle, req_rx, resp_tx, done_rx, is_undo: true });
        self.status = "巻き戻し中…".into();
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        if self.pending.is_none() {
            if let Ok(req) = job.req_rx.try_recv() {
                self.pending = Some(req);
            }
        }
        if let Ok(res) = job.done_rx.try_recv() {
            self.status = if job.is_undo {
                format!("巻き戻し完了: 復元 {} / 失敗 {}", res.moved, res.errors)
            } else {
                format!("完了: 移動 {} / スキップ {} / エラー {}", res.moved, res.skipped, res.errors)
            };
            self.last_result = Some(res);
            self.pending = None;
            self.job = None;
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(80));
        }
    }

    /// リアルタイム監視を開始する。監視対象タスク（有効＋監視ON）が無ければ開始しない。
    fn start_watch(&mut self) {
        if self.watch.is_some() || self.job.is_some() {
            return;
        }
        let eligible = self.config.tasks.iter().filter(|t| t.enabled && t.triggers.watch).count();
        if eligible == 0 {
            self.status =
                "監視対象がありません。タスクの「リアルタイム監視」をONにして保存してください。".into();
            return;
        }
        let config = self.config.clone();
        let log_path = self.log_path();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = stop.clone();
        let (tx, moves_rx) = mpsc::channel::<String>();
        let handle = std::thread::spawn(move || {
            let _ = file_sorter::watcher::watch_blocking(
                &config,
                &log_path,
                || stop_worker.load(Ordering::SeqCst),
                |src, target, _outcome| {
                    let name =
                        src.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    let line = match target {
                        Some(t) => format!("{ts}  {name} → {}", t.display()),
                        None => format!("{ts}  {name} : 失敗"),
                    };
                    let _ = tx.send(line);
                },
            );
        });
        self.watch = Some(WatchJob { stop, _handle: handle, moves_rx });
        self.status = "監視中…（アプリを開いている間だけ有効）".into();
    }

    fn stop_watch(&mut self) {
        if let Some(w) = &self.watch {
            w.stop.store(true, Ordering::SeqCst);
        }
        self.watch = None;
        self.status = "監視を停止しました。".into();
    }

    fn poll_watch(&mut self, ctx: &egui::Context) {
        let mut lines = Vec::new();
        let mut ended = false;
        if let Some(w) = &self.watch {
            loop {
                match w.moves_rx.try_recv() {
                    Ok(l) => lines.push(l),
                    Err(mpsc::TryRecvError::Empty) => break,
                    // 送信側（監視スレッド）が終了＝監視対象なし等。表示を解除する。
                    Err(mpsc::TryRecvError::Disconnected) => {
                        ended = true;
                        break;
                    }
                }
            }
        }
        self.watch_log.extend(lines);
        if self.watch_log.len() > 500 {
            let n = self.watch_log.len() - 500;
            self.watch_log.drain(0..n);
        }
        if ended {
            self.watch = None;
            self.status =
                "監視が終了しました（対象タスクが無い可能性があります。監視ON＋保存を確認）。".into();
        }
        if self.watch.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_job(ctx);
        self.poll_watch(ctx);

        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading("📁 ファイル自動振り分け");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("💾 保存").clicked() {
                        self.save_config();
                    }
                    if ui.button("設定").clicked() {
                        self.show_settings = true;
                    }
                });
            });
            let job_running = self.job.is_some();
            let watching = self.watch.is_some();
            let manual_busy = job_running || watching;
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!manual_busy, |ui| {
                    if ui.button("▶ すべて実行").clicked() {
                        self.start_run(false);
                    }
                    if ui.button("👁 ドライラン").clicked() {
                        self.start_run(true);
                    }
                    if ui.button("↩ 巻き戻す").clicked() {
                        self.start_undo();
                    }
                });
                if ui.button("＋ 新しいタスク").clicked() {
                    self.config.tasks.push(new_task());
                    self.expanded = Some(self.config.tasks.len() - 1);
                    self.rule_editor = None;
                }
                ui.separator();
                if watching {
                    if ui.button("■ 監視停止").clicked() {
                        self.stop_watch();
                    }
                    ui.label(RichText::new("● 監視中").color(Color32::from_rgb(60, 170, 90)));
                } else {
                    ui.add_enabled_ui(!job_running, |ui| {
                        if ui.button("👁 監視開始").clicked() {
                            self.start_watch();
                        }
                    });
                }
                if job_running {
                    ui.spinner();
                }
            });
            ui.add_space(4.0);
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(2.0);
            ui.label(RichText::new(&self.status).weak());
            ui.add_space(2.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                self.ui_task_list(ui);
                ui.add_space(8.0);
                self.ui_watch_log(ui);
                self.ui_results(ui);
            });
        });

        self.ui_collision_dialog(ctx);
        self.ui_settings(ctx);

        if let Some(rect) = ctx.input(|i| i.viewport().outer_rect) {
            self.window_state.x = rect.min.x;
            self.window_state.y = rect.min.y;
            self.window_state.w = rect.size().x;
            self.window_state.h = rect.size().y;
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.window_state.save();
    }
}

// ==================== タスク一覧（インライン展開編集）====================

impl App {
    fn ui_task_list(&mut self, ui: &mut egui::Ui) {
        if self.config.tasks.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("タスクがありません。「＋ 新しいタスク」から作成してください。").weak());
            return;
        }
        let known = self.known_folders();
        let running = self.job.is_some() || self.watch.is_some();
        let mut del_task: Option<usize> = None;
        let mut run_one: Option<(usize, bool)> = None;

        for i in 0..self.config.tasks.len() {
            let expanded = self.expanded == Some(i);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                // --- タスク行（名前だけ）---
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.config.tasks[i].enabled, "");
                    let chev = if expanded { "▼" } else { "▶" };
                    if ui.button(chev).clicked() {
                        self.expanded = if expanded { None } else { Some(i) };
                        self.rule_editor = None;
                    }
                    let name = self.config.tasks[i].name.clone();
                    let label = if name.is_empty() { "(名称未設定)".to_string() } else { name };
                    if ui.selectable_label(expanded, RichText::new(label).strong()).clicked() {
                        self.expanded = if expanded { None } else { Some(i) };
                        self.rule_editor = None;
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // 右から: 🗑 → ▶実行 → 👁ドライラン の並び。
                        if ui.button("🗑").on_hover_text("このタスクを削除").clicked() {
                            del_task = Some(i);
                        }
                        ui.add_enabled_ui(!running, |ui| {
                            if ui.button("▶").on_hover_text("このタスクだけ実行").clicked() {
                                run_one = Some((i, false));
                            }
                            if ui.button("👁").on_hover_text("このタスクだけドライラン").clicked() {
                                run_one = Some((i, true));
                            }
                        });
                    });
                });

                if expanded {
                    ui.add_space(4.0);
                    self.ui_task_editor(ui, i, &known);
                }
            });
        }

        if let Some((i, dry)) = run_one {
            self.start_run_one(i, dry);
        }
        if let Some(i) = del_task {
            self.config.tasks.remove(i);
            self.expanded = None;
            self.rule_editor = None;
            self.status = "タスクを削除しました（保存で確定）。".into();
        }
    }

    /// 展開時のタスク編集エリア（対象フォルダ＋ルール表＋追加）。
    fn ui_task_editor(&mut self, ui: &mut egui::Ui, task_idx: usize, known: &[String]) {
        ui.horizontal(|ui| {
            ui.label("タスク名");
            ui.text_edit_singleline(&mut self.config.tasks[task_idx].name);
        });
        ui.horizontal(|ui| {
            ui.label("対象フォルダ");
            let mut s = self.config.tasks[task_idx].source_dir.display().to_string();
            if folder_input(ui, "src", &mut s, known) {
                self.config.tasks[task_idx].source_dir = PathBuf::from(s);
            }
        });
        ui.horizontal(|ui| {
            ui.label("トリガー");
            ui.checkbox(&mut self.config.tasks[task_idx].triggers.manual, "手動");
            ui.checkbox(&mut self.config.tasks[task_idx].triggers.watch, "リアルタイム監視");
        });

        ui.add_space(6.0);
        ui.label(RichText::new("ルール（上から順に判定）").strong());
        self.ui_rule_table(ui, task_idx);

        ui.horizontal(|ui| {
            if ui.button("＋ ルールを追加").clicked() {
                self.rule_editor =
                    Some(RuleEditor { task_idx, rule_idx: None, draft: RuleDraft::default() });
            }
        });

        // ルール編集フォーム（このタスクのものだけ表示）。
        if matches!(&self.rule_editor, Some(e) if e.task_idx == task_idx) {
            ui.add_space(4.0);
            self.ui_rule_editor(ui, known);
        }
    }

    fn ui_rule_table(&mut self, ui: &mut egui::Ui, task_idx: usize) {
        let rules_len = self.config.tasks[task_idx].rules.len();
        if rules_len == 0 {
            ui.label(RichText::new("  ルールがありません。").weak());
            return;
        }
        let mut edit_req: Option<usize> = None;
        let mut del_req: Option<usize> = None;

        egui::Grid::new(("ruletable", task_idx))
            .num_columns(5)
            .striped(true)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("有効").weak());
                ui.label(RichText::new("ルール（条件）").weak());
                ui.label(RichText::new("移動先").weak());
                ui.label(RichText::new("衝突").weak());
                ui.label(RichText::new("操作").weak());
                ui.end_row();

                for ri in 0..rules_len {
                    let rule = &mut self.config.tasks[task_idx].rules[ri];
                    ui.checkbox(&mut rule.enabled, "");
                    let dim = !rule.enabled;
                    label_maybe_dim(ui, &describe_condition(&rule.kind), dim);
                    label_maybe_dim(ui, &describe_dest(&rule.kind), dim);
                    label_maybe_dim(ui, collision_label(rule.on_collision), dim);
                    ui.horizontal(|ui| {
                        if ui.button("編集").clicked() {
                            edit_req = Some(ri);
                        }
                        if ui.button("🗑").clicked() {
                            del_req = Some(ri);
                        }
                    });
                    ui.end_row();
                }
            });

        if let Some(ri) = edit_req {
            let draft = draft_from_rule(&self.config.tasks[task_idx].rules[ri]);
            self.rule_editor = Some(RuleEditor { task_idx, rule_idx: Some(ri), draft });
        }
        if let Some(ri) = del_req {
            self.config.tasks[task_idx].rules.remove(ri);
            if matches!(&self.rule_editor, Some(e) if e.rule_idx == Some(ri)) {
                self.rule_editor = None;
            }
        }
    }

    fn ui_rule_editor(&mut self, ui: &mut egui::Ui, known: &[String]) {
        let mut editor = self.rule_editor.take().unwrap();
        let mut save = false;
        let mut cancel = false;

        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("ルール名");
                ui.text_edit_singleline(&mut editor.draft.name);
            });
            ui.horizontal(|ui| {
                ui.label("どう振り分ける？");
                ui.selectable_value(&mut editor.draft.method, Method::AutoExt, "拡張子ごと自動");
                ui.selectable_value(&mut editor.draft.method, Method::Extensions, "指定した拡張子");
                ui.selectable_value(&mut editor.draft.method, Method::DateGroup, "日時でグループ分け");
                ui.selectable_value(&mut editor.draft.method, Method::DateFolder, "日付フォルダ");
            });
            ui.separator();
            match editor.draft.method {
                Method::AutoExt => ui_method_auto(ui, &mut editor.draft, known),
                Method::Extensions => ui_method_ext(ui, &mut editor.draft, known),
                Method::DateGroup => ui_method_group(ui, &mut editor.draft, known),
                Method::DateFolder => ui_method_datefolder(ui, &mut editor.draft, known),
            }
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("衝突時");
                collision_combo(ui, &mut editor.draft.collision);
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let verb = if editor.rule_idx.is_some() { "更新" } else { "追加" };
                if ui.button(verb).clicked() {
                    save = true;
                }
                if ui.button("取消").clicked() {
                    cancel = true;
                }
            });
        });

        if save {
            if let Some(msg) = draft_problem(&editor.draft) {
                // 未入力があれば保存せずエディタを開いたまま知らせる。
                self.status = msg;
                self.rule_editor = Some(editor);
                return;
            }
            let enabled = editor
                .rule_idx
                .map(|ri| self.config.tasks[editor.task_idx].rules[ri].enabled)
                .unwrap_or(true);
            let rule = build_rule(&editor.draft, enabled);
            let task = &mut self.config.tasks[editor.task_idx];
            match editor.rule_idx {
                Some(ri) => task.rules[ri] = rule,
                None => task.rules.push(rule),
            }
            self.status = "ルールを反映しました（「💾 保存」で永続化）。".into();
            self.rule_editor = None;
        } else if cancel {
            self.rule_editor = None;
        } else {
            self.rule_editor = Some(editor);
        }
    }

    fn ui_watch_log(&mut self, ui: &mut egui::Ui) {
        if self.watch.is_none() && self.watch_log.is_empty() {
            return;
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("監視ログ").heading());
            if !self.watch_log.is_empty() && ui.button("クリア").clicked() {
                self.watch_log.clear();
            }
        });
        if self.watch.is_some() {
            ui.label(
                RichText::new("監視中… 新しく入ったファイルを自動で振り分けます（アプリを閉じると停止）。")
                    .weak(),
            );
        }
        egui::ScrollArea::vertical()
            .max_height(180.0)
            .id_salt("watchlog")
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if self.watch_log.is_empty() {
                    ui.label(RichText::new("まだ移動はありません。").weak());
                }
                for line in &self.watch_log {
                    ui.label(RichText::new(line).weak());
                }
            });
    }

    fn ui_results(&mut self, ui: &mut egui::Ui) {
        let Some(res) = &self.last_result else { return };
        ui.separator();
        ui.label(RichText::new("実行結果（移動先フォルダごと）").heading());
        for w in &res.warnings {
            ui.label(RichText::new(format!("⚠ {w}")).color(Color32::from_rgb(200, 140, 0)));
        }

        // 移動先フォルダでグループ化。エラーは別枠にまとめる。
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut errors: Vec<String> = Vec::new();
        for item in &res.items {
            let src_name = item.src.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match (&item.target, &item.error) {
                (Some(t), None) => {
                    let folder =
                        t.parent().map(|p| p.display().to_string()).unwrap_or_else(|| "(不明)".into());
                    let landed = t.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    // 連番等で名前が変わった場合だけ「元→先」を出す。
                    let line = if landed == src_name {
                        landed
                    } else {
                        format!("{src_name} → {landed}")
                    };
                    let tag = result_tag(&item.outcome);
                    groups.entry(folder).or_default().push(format!("{line}{tag}"));
                }
                (_, Some(e)) => errors.push(format!("{src_name} : {e}")),
                _ => {}
            }
        }

        egui::ScrollArea::vertical().max_height(240.0).id_salt("results").show(ui, |ui| {
            for (folder, files) in &groups {
                ui.add_space(2.0);
                ui.label(RichText::new(format!("📁 {folder}  ({}件)", files.len())).strong());
                for f in files {
                    ui.label(RichText::new(format!("    {f}")).weak());
                }
            }
            if !errors.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(format!("失敗 ({}件)", errors.len())).color(Color32::LIGHT_RED));
                for e in &errors {
                    ui.label(RichText::new(format!("    {e}")).color(Color32::LIGHT_RED));
                }
            }
            if groups.is_empty() && errors.is_empty() {
                ui.label(RichText::new("移動対象はありませんでした。").weak());
            }
        });
    }

    fn ui_settings(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        let mut save_req = false;
        let mut close_req = false;
        egui::Window::new("設定")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                let s = &mut self.config.settings;
                ui.checkbox(&mut s.allow_cross_drive, "別ドライブへの移動を許可する");
                ui.label(
                    RichText::new("OFFにすると、別ドライブ宛の移動はスキップします。").weak(),
                );
                ui.add_space(8.0);

                ui.checkbox(&mut s.write_log, "移動ログを残す（「巻き戻す」に必要）");
                ui.label(RichText::new("OFFにすると元に戻せなくなります。").weak());
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label("書き込み完了待ち");
                    ui.add(
                        egui::DragValue::new(&mut s.settle_ms)
                            .speed(50.0)
                            .range(200..=10000)
                            .suffix(" ms"),
                    );
                });
                ui.label(
                    RichText::new(
                        "監視時、ファイルサイズが安定するまで待つ時間。ダウンロード途中の移動を防ぎます。",
                    )
                    .weak(),
                );
                ui.add_space(12.0);

                ui.horizontal(|ui| {
                    if ui.button("保存して閉じる").clicked() {
                        save_req = true;
                    }
                    if ui.button("閉じる").clicked() {
                        close_req = true;
                    }
                });
            });
        if save_req {
            self.save_config();
            self.show_settings = false;
        }
        if close_req || !open {
            self.show_settings = false;
        }
    }

    fn ui_collision_dialog(&mut self, ctx: &egui::Context) {
        let Some(req) = &self.pending else { return };
        let src_name = req.src.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let existing = req.existing.display().to_string();
        let mut choice: Option<CollisionResp> = None;
        egui::Window::new("同名ファイルの衝突")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label("移動先に同名のファイルが既にあります:");
                ui.label(RichText::new(&src_name).strong());
                ui.label(RichText::new(existing).weak());
                ui.add_space(8.0);
                ui.checkbox(&mut self.apply_all, "以降のすべての衝突に同じ処理を適用する");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("置き換える（上書き）").clicked() {
                        choice = Some((CollisionChoice::Overwrite, self.apply_all));
                    }
                    if ui.button("両方維持（連番）").clicked() {
                        choice = Some((CollisionChoice::RenameNew, self.apply_all));
                    }
                    if ui.button("スキップ（残す）").clicked() {
                        choice = Some((CollisionChoice::Skip, self.apply_all));
                    }
                });
            });
        if let Some(resp) = choice {
            if let Some(job) = &self.job {
                let _ = job.resp_tx.send(resp);
            }
            self.pending = None;
        }
    }
}

// ==================== 方式ごとの入力欄 ====================

fn ui_method_auto(ui: &mut egui::Ui, d: &mut RuleDraft, known: &[String]) {
    ui.label(RichText::new("除外拡張子以外を、基点フォルダの下に「拡張子名フォルダ」を作って振り分けます。").weak());
    ui.horizontal(|ui| {
        ui.label("基点フォルダ");
        folder_input(ui, "auto_base", &mut d.auto_base, known);
    });
    ui.label(RichText::new("空欄なら対象フォルダ内に作成します").weak());
    ui.label("除外する拡張子");
    ext_list_editor(ui, &mut d.auto_exclude, &mut d.auto_typing, COMMON_EXCLUDES);
}

fn ui_method_ext(ui: &mut egui::Ui, d: &mut RuleDraft, known: &[String]) {
    ui.label("対象拡張子");
    ext_list_editor(ui, &mut d.ext_list, &mut d.ext_typing, COMMON_EXTS);

    ui.separator();
    ui.horizontal(|ui| {
        ui.label("移動先");
        ui.selectable_value(&mut d.ext_is_template, false, "固定フォルダ");
        ui.selectable_value(&mut d.ext_is_template, true, "フォルダ自動生成");
    });
    if d.ext_is_template {
        ui.horizontal(|ui| {
            ui.label("基点");
            folder_input(ui, "ext_tmpl_base", &mut d.ext_tmpl_base, known);
        });
        ui.label(RichText::new("空欄なら対象フォルダ内に作成します").weak());
        ui.horizontal(|ui| {
            ui.label("テンプレート");
            template_input(ui, "ext_tmpl", &mut d.ext_template);
        });
        ui.label(RichText::new("マクロ: %Y 年 / %M 月 / %D 日 / %EXT 拡張子").weak());
    } else {
        ui.horizontal(|ui| {
            ui.label("フォルダ");
            folder_input(ui, "ext_fixed", &mut d.ext_fixed, known);
        });
    }
}

fn ui_method_group(ui: &mut egui::Ui, d: &mut RuleDraft, known: &[String]) {
    ui.label(RichText::new("基準日時でソートし、区切り時間以上あいたら別グループのフォルダに分けます。").weak());
    ui.horizontal(|ui| {
        ui.label("基準");
        date_source_combo(ui, "dg_primary", &mut d.dg_basis.primary);
        if d.dg_basis.primary == DateSource::ExifOriginal {
            ui.label("Exif無し時→");
            date_source_combo(ui, "dg_fb", &mut d.dg_basis.exif_fallback);
        }
    });
    ui.horizontal(|ui| {
        ui.label("区切り");
        ui.add(egui::TextEdit::singleline(&mut d.dg_gap).desired_width(48.0));
        gap_unit_combo(ui, "dg_unit", &mut d.dg_unit);
        ui.label("以上あいたら別グループ");
    });
    ui.horizontal(|ui| {
        ui.label("基点フォルダ");
        folder_input(ui, "dg_base", &mut d.dg_base, known);
    });
    ui.label(RichText::new("空欄なら対象フォルダ内に作成します").weak());
    ui.horizontal(|ui| {
        ui.label("フォルダ名");
        ui.selectable_value(&mut d.dg_custom, false, "先頭ファイルの日時");
        ui.selectable_value(&mut d.dg_custom, true, "任意名＋連番");
    });
    if d.dg_custom {
        ui.horizontal(|ui| {
            ui.label("任意名");
            ui.text_edit_singleline(&mut d.dg_prefix);
            ui.label(RichText::new("→ 例: イベント_01").weak());
        });
    } else {
        ui.label(RichText::new("→ 例: 2026-07-03_1430").weak());
    }
}

fn ui_method_datefolder(ui: &mut egui::Ui, d: &mut RuleDraft, known: &[String]) {
    ui.label(RichText::new("対象の全ファイルを、日付マクロで作ったフォルダに振り分けます。").weak());
    ui.horizontal(|ui| {
        ui.label("基準");
        date_source_combo(ui, "df_primary", &mut d.df_basis.primary);
        if d.df_basis.primary == DateSource::ExifOriginal {
            ui.label("Exif無し時→");
            date_source_combo(ui, "df_fb", &mut d.df_basis.exif_fallback);
        }
    });
    ui.horizontal(|ui| {
        ui.label("基点フォルダ");
        folder_input(ui, "df_base", &mut d.df_base, known);
    });
    ui.label(RichText::new("空欄なら対象フォルダ内に作成します").weak());
    ui.horizontal(|ui| {
        ui.label("テンプレート");
        template_input(ui, "df_tmpl", &mut d.df_template);
    });
    ui.label(RichText::new("マクロ: %Y 年 / %M 月 / %D 日 / %EXT 拡張子").weak());
}

// ==================== 部品 ====================

/// 編集可能なコンボ入力欄。テキストを直接打てるうえ、フォーカス時に候補ドロップダウンが
/// 出て選択もできる（ヤフオクエディターの状態ラベル欄と同じ操作感）。
fn editable_combo(ui: &mut egui::Ui, value: &mut String, suggestions: &[String]) -> egui::Response {
    let resp = ui.add(egui::TextEdit::singleline(value).desired_width(220.0));
    let popup_id = resp.id.with("combo_pop");
    if resp.gained_focus() {
        ui.memory_mut(|m| m.open_popup(popup_id));
    }
    let vlow = value.to_lowercase();
    let filtered: Vec<String> = suggestions
        .iter()
        .filter(|s| vlow.is_empty() || s.to_lowercase().contains(&vlow))
        .cloned()
        .collect();
    if !filtered.is_empty() {
        egui::popup_below_widget(
            ui,
            popup_id,
            &resp,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_min_width(200.0);
                egui::ScrollArea::vertical().max_height(160.0).show(ui, |ui| {
                    for s in &filtered {
                        if ui.selectable_label(false, s).clicked() {
                            *value = s.clone();
                            ui.memory_mut(|m| m.close_popup());
                        }
                    }
                });
            },
        );
    }
    resp
}

/// 拡張子リストの編集欄（編集可能コンボで選択＋手入力→追加、選択済みはタグで×削除）。
/// 対象拡張子（②）と除外拡張子（①）の両方で使い回す。
fn ext_list_editor(
    ui: &mut egui::Ui,
    list: &mut Vec<String>,
    typing: &mut String,
    presets: &[&str],
) {
    let sugg: Vec<String> = presets.iter().map(|s| (*s).to_string()).collect();
    ui.horizontal(|ui| {
        ui.label("拡張子");
        let resp = editable_combo(ui, typing, &sugg);
        if ui.button("追加").clicked()
            || (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
        {
            let t = typing.clone();
            add_ext(list, &t);
            typing.clear();
        }
    });
    ui.horizontal_wrapped(|ui| {
        let mut remove: Option<usize> = None;
        for (i, e) in list.iter().enumerate() {
            if ui.button(format!("{e}  ×")).on_hover_text("削除").clicked() {
                remove = Some(i);
            }
        }
        if let Some(i) = remove {
            list.remove(i);
        }
    });
}

/// テンプレート入力欄（手入力＋定型プルダウン）。
fn template_input(ui: &mut egui::Ui, salt: &str, value: &mut String) {
    ui.add(egui::TextEdit::singleline(value).desired_width(180.0));
    egui::ComboBox::from_id_salt(("tmpl", salt)).selected_text("定型 ▾").width(28.0).show_ui(
        ui,
        |ui| {
            for t in COMMON_TEMPLATES {
                if ui.selectable_label(false, *t).clicked() {
                    *value = (*t).to_string();
                }
            }
        },
    );
}

/// フォルダ入力欄（クリックで履歴が出る編集可能コンボ＋参照ボタン）。書き換えたら true。
fn folder_input(ui: &mut egui::Ui, _salt: &str, value: &mut String, history: &[String]) -> bool {
    let before = value.clone();
    editable_combo(ui, value, history);
    if ui.button("参照…").clicked() {
        if let Some(p) = rfd::FileDialog::new().pick_folder() {
            *value = p.display().to_string();
        }
    }
    *value != before
}

fn date_source_combo(ui: &mut egui::Ui, salt: &str, val: &mut DateSource) {
    egui::ComboBox::from_id_salt(salt).selected_text(date_source_label(*val)).show_ui(ui, |ui| {
        for s in [DateSource::ExifOriginal, DateSource::Created, DateSource::Modified] {
            ui.selectable_value(val, s, date_source_label(s));
        }
    });
}

fn gap_unit_combo(ui: &mut egui::Ui, salt: &str, val: &mut GapUnit) {
    egui::ComboBox::from_id_salt(salt).selected_text(gap_unit_label(*val)).width(64.0).show_ui(
        ui,
        |ui| {
            for u in [GapUnit::Minutes, GapUnit::Hours, GapUnit::Days] {
                ui.selectable_value(val, u, gap_unit_label(u));
            }
        },
    );
}

fn collision_combo(ui: &mut egui::Ui, val: &mut CollisionPolicy) {
    egui::ComboBox::from_id_salt("collision").selected_text(collision_label(*val)).show_ui(ui, |ui| {
        for p in [
            CollisionPolicy::Ask,
            CollisionPolicy::Overwrite,
            CollisionPolicy::Skip,
            CollisionPolicy::RenameNew,
        ] {
            ui.selectable_value(val, p, collision_label(p));
        }
    });
}

fn label_maybe_dim(ui: &mut egui::Ui, text: &str, dim: bool) {
    if dim {
        ui.label(RichText::new(text).weak());
    } else {
        ui.label(text);
    }
}

fn add_ext(list: &mut Vec<String>, raw: &str) {
    let e = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if !e.is_empty() && !list.contains(&e) {
        list.push(e);
    }
}

/// 結果に付ける補足タグ（通常移動やドライランは無印、注意すべき結果だけ表示）。
fn result_tag(outcome: &str) -> &'static str {
    if outcome.starts_with("RenamedToNew") {
        "  [連番回避]"
    } else if outcome.starts_with("Overwritten") {
        "  [上書き]"
    } else if outcome.starts_with("Skipped") {
        "  [スキップ]"
    } else {
        ""
    }
}

fn date_source_label(s: DateSource) -> &'static str {
    match s {
        DateSource::ExifOriginal => "撮影日時(Exif)",
        DateSource::Created => "作成日時",
        DateSource::Modified => "更新日時",
    }
}
fn gap_unit_label(u: GapUnit) -> &'static str {
    match u {
        GapUnit::Minutes => "分",
        GapUnit::Hours => "時間",
        GapUnit::Days => "日",
    }
}
fn collision_label(p: CollisionPolicy) -> &'static str {
    match p {
        CollisionPolicy::Ask => "確認",
        CollisionPolicy::Overwrite => "上書き",
        CollisionPolicy::Skip => "スキップ",
        CollisionPolicy::RenameNew => "連番",
    }
}

fn describe_condition(kind: &RuleKind) -> String {
    match kind {
        RuleKind::AutoByExtension { exclude, .. } => {
            if exclude.is_empty() {
                "拡張子ごとに自動".into()
            } else {
                format!("拡張子ごとに自動（除外: {}）", exclude.join(", "))
            }
        }
        RuleKind::Extensions { extensions, .. } => format!("拡張子: {}", extensions.join(", ")),
        RuleKind::DateTimeGroup { gap, .. } => {
            format!("日時グループ（{}{}あいたら別）", gap.value, gap_unit_label(gap.unit))
        }
        RuleKind::DateFolder { template, .. } => format!("日付フォルダ（{template}）"),
    }
}

fn describe_dest(kind: &RuleKind) -> String {
    match kind {
        RuleKind::AutoByExtension { base, .. } => format!("{}\\<拡張子>", base.display()),
        RuleKind::Extensions { destination, .. } => match destination {
            Destination::Fixed { path } => path.display().to_string(),
            Destination::Template { base, template } => format!("{}\\{}", base.display(), template),
        },
        RuleKind::DateTimeGroup { base, naming, .. } => match naming {
            GroupNaming::LeadingDateTime => format!("{}\\<日時>", base.display()),
            GroupNaming::CustomSerial { prefix } => format!("{}\\{}_NN", base.display(), prefix),
        },
        RuleKind::DateFolder { base, template, .. } => format!("{}\\{}", base.display(), template),
    }
}

/// 保存前チェック。対象拡張子の未指定や、固定フォルダの未入力だけを弾く。
/// 自動生成の起点フォルダは空欄OK（対象フォルダ内に作る）。
fn draft_problem(d: &RuleDraft) -> Option<String> {
    if d.method == Method::Extensions {
        if d.ext_list.is_empty() {
            return Some("対象拡張子を1つ以上追加してください。".into());
        }
        if !d.ext_is_template && d.ext_fixed.trim().is_empty() {
            return Some("移動先の固定フォルダを指定してください。".into());
        }
    }
    None
}

fn build_rule(d: &RuleDraft, enabled: bool) -> Rule {
    let kind = match d.method {
        Method::AutoExt => RuleKind::AutoByExtension {
            base: PathBuf::from(d.auto_base.trim()),
            exclude: d.auto_exclude.clone(),
        },
        Method::Extensions => {
            let destination = if d.ext_is_template {
                Destination::Template {
                    base: PathBuf::from(d.ext_tmpl_base.trim()),
                    template: d.ext_template.clone(),
                }
            } else {
                Destination::Fixed { path: PathBuf::from(d.ext_fixed.trim()) }
            };
            RuleKind::Extensions {
                extensions: d.ext_list.clone(),
                destination,
                date_basis: DateBasis::default(),
            }
        }
        Method::DateGroup => {
            let gap = Gap { value: d.dg_gap.trim().parse().unwrap_or(30), unit: d.dg_unit };
            let naming = if d.dg_custom {
                GroupNaming::CustomSerial { prefix: d.dg_prefix.clone() }
            } else {
                GroupNaming::LeadingDateTime
            };
            RuleKind::DateTimeGroup {
                basis: d.dg_basis,
                gap,
                base: PathBuf::from(d.dg_base.trim()),
                naming,
                only_extensions: Vec::new(),
            }
        }
        Method::DateFolder => RuleKind::DateFolder {
            basis: d.df_basis,
            base: PathBuf::from(d.df_base.trim()),
            template: d.df_template.clone(),
        },
    };
    Rule { name: d.name.clone(), enabled, kind, on_collision: d.collision }
}

fn draft_from_rule(rule: &Rule) -> RuleDraft {
    let mut d = RuleDraft { name: rule.name.clone(), collision: rule.on_collision, ..Default::default() };
    match &rule.kind {
        RuleKind::AutoByExtension { base, exclude } => {
            d.method = Method::AutoExt;
            d.auto_base = base.display().to_string();
            d.auto_exclude = exclude.clone();
        }
        RuleKind::Extensions { extensions, destination, .. } => {
            d.method = Method::Extensions;
            d.ext_list = extensions.clone();
            match destination {
                Destination::Fixed { path } => {
                    d.ext_is_template = false;
                    d.ext_fixed = path.display().to_string();
                }
                Destination::Template { base, template } => {
                    d.ext_is_template = true;
                    d.ext_tmpl_base = base.display().to_string();
                    d.ext_template = template.clone();
                }
            }
        }
        RuleKind::DateTimeGroup { basis, gap, base, naming, .. } => {
            d.method = Method::DateGroup;
            d.dg_basis = *basis;
            d.dg_gap = gap.value.to_string();
            d.dg_unit = gap.unit;
            d.dg_base = base.display().to_string();
            match naming {
                GroupNaming::LeadingDateTime => d.dg_custom = false,
                GroupNaming::CustomSerial { prefix } => {
                    d.dg_custom = true;
                    d.dg_prefix = prefix.clone();
                }
            }
        }
        RuleKind::DateFolder { basis, base, template } => {
            d.method = Method::DateFolder;
            d.df_basis = *basis;
            d.df_base = base.display().to_string();
            d.df_template = template.clone();
        }
    }
    d
}

fn new_task() -> Task {
    Task {
        id: format!("task-{}", chrono::Local::now().format("%Y%m%d%H%M%S%.3f")),
        name: "新しいタスク".into(),
        enabled: true,
        source_dir: PathBuf::new(),
        triggers: Triggers { manual: true, watch: false },
        rules: Vec::new(),
    }
}
