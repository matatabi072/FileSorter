//! Windows 日本語フォント & UI スタイル調整。

use egui::{FontData, FontDefinitions, FontFamily};

/// スクロールバーを常時はっきり見えるようにする（egui 0.29 の細いオーバーレイ回避）。
pub fn install_ui_style(ctx: &egui::Context) {
    ctx.style_mut(|style| {
        let sc = &mut style.spacing.scroll;
        sc.floating = false;
        sc.bar_width = 8.0;
        sc.foreground_color = true;
        sc.dormant_handle_opacity = 1.0;
        sc.interact_handle_opacity = 1.0;
        sc.active_handle_opacity = 1.0;
    });
}

/// Windows に入っている代表的な日本語フォントを優先順に試す。
pub fn install_japanese_font(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\YuGothM.ttc",
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];
    let Some(path) = candidates.iter().find(|p| std::path::Path::new(p).exists()) else {
        return;
    };
    let Ok(bytes) = std::fs::read(path) else { return };

    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert("jp".to_owned(), FontData::from_owned(bytes));
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "jp".to_owned());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "jp".to_owned());
    ctx.set_fonts(fonts);
}
