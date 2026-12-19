//! Colour maps, density/spill/gate palettes, fonts, visuals and the app icon.

use super::*;


/// Tiny inline bar sparkline of per-time-bin event counts — a clog shows as a dip.
pub(super) fn flow_sparkline(ui: &mut egui::Ui, bins: &[usize], flagged: bool) -> egui::Response {
    let (w, h) = (66.0_f32, 16.0_f32);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    if !bins.is_empty() {
        let mx = bins.iter().copied().max().unwrap_or(1).max(1) as f32;
        let bw = w / bins.len() as f32;
        let col = if flagged { Color32::from_rgb(220, 150, 50) } else { Color32::from_rgb(120, 165, 120) };
        let p = ui.painter();
        for (i, &c) in bins.iter().enumerate() {
            let bh = (c as f32 / mx) * h;
            let x = rect.left() + i as f32 * bw;
            p.rect_filled(
                egui::Rect::from_min_size(egui::pos2(x, rect.bottom() - bh), egui::vec2((bw - 1.0).max(1.0), bh)),
                0.0, col,
            );
        }
    }
    resp
}

// ── Colors ────────────────────────────────────────────────────────────────

/// Density-scatter colormap. Viridis/Magma/Cividis/Turbo are perceptually-uniform,
/// colorblind-safe maps (Viridis is the publication default); Jet is the legacy
/// rainbow, kept for familiarity but perceptually misleading.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum ColorMap { Viridis, Magma, Turbo, Cividis, Jet }

impl ColorMap {
    pub(super) const ALL: [ColorMap; 5] =
        [ColorMap::Viridis, ColorMap::Magma, ColorMap::Turbo, ColorMap::Cividis, ColorMap::Jet];
    pub(super) fn label(self) -> &'static str {
        match self {
            ColorMap::Viridis => "Viridis", ColorMap::Magma => "Magma", ColorMap::Turbo => "Turbo",
            ColorMap::Cividis => "Cividis", ColorMap::Jet => "Jet",
        }
    }
    pub(super) fn from_name(s: &str) -> Option<Self> {
        ColorMap::ALL.into_iter().find(|c| c.label() == s)
    }
}

pub(super) fn density_color(bucket: usize, n: usize, dark: bool, cmap: ColorMap) -> Color32 {
    let t = bucket as f32 / (n.saturating_sub(1).max(1)) as f32;
    density_color_t(t, dark, cmap)
}

/// Colormap lookup for a continuous density value t ∈ [0,1] (used by the filled heatmap).
pub(super) fn density_color_t(t: f32, dark: bool, cmap: ColorMap) -> Color32 {
    let (r, g, b) = match cmap {
        ColorMap::Jet => return jet_color(t, dark),
        ColorMap::Viridis => lerp_anchors(t, &VIRIDIS),
        ColorMap::Magma => lerp_anchors(t, &MAGMA),
        ColorMap::Cividis => lerp_anchors(t, &CIVIDIS),
        ColorMap::Turbo => turbo(t),
    };
    Color32::from_rgba_unmultiplied(r, g, b, 220)
}

/// Piecewise-linear interpolation across an anchor table.
pub(super) fn lerp_anchors(t: f32, a: &[(u8, u8, u8)]) -> (u8, u8, u8) {
    let n = a.len();
    let x = t.clamp(0.0, 1.0) * (n - 1) as f32;
    let i = (x.floor() as usize).min(n - 2);
    let f = x - i as f32;
    let m = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * f) as u8;
    (m(a[i].0, a[i + 1].0), m(a[i].1, a[i + 1].1), m(a[i].2, a[i + 1].2))
}

// 9-anchor samples of the matplotlib maps, sampled at t = k/8 from the reference
// 256-entry tables (verified against matplotlib's _cm_listed.py: max Δ ≤ 1/255).
pub(super) const VIRIDIS: [(u8, u8, u8); 9] = [
    (68, 1, 84), (71, 45, 123), (59, 82, 139), (44, 114, 142), (33, 145, 140),
    (39, 173, 129), (92, 200, 99), (170, 220, 50), (253, 231, 37),
];
pub(super) const MAGMA: [(u8, u8, u8); 9] = [
    (0, 0, 4), (29, 17, 71), (81, 18, 124), (131, 38, 129), (183, 55, 121),
    (229, 80, 100), (251, 135, 97), (254, 194, 135), (252, 253, 191),
];
pub(super) const CIVIDIS: [(u8, u8, u8); 9] = [
    (0, 34, 78), (26, 56, 111), (67, 78, 108), (97, 101, 111), (125, 124, 120),
    (154, 147, 118), (187, 173, 109), (221, 200, 88), (254, 232, 56),
];

/// Turbo via the standard degree-5 polynomial approximation (Mikhailov/Google).
/// Evaluated in f64 so the published coefficients keep full precision.
pub(super) fn turbo(t: f32) -> (u8, u8, u8) {
    let t = t.clamp(0.0, 1.0) as f64;
    let (t2, t3, t4, t5) = (t * t, t * t * t, t * t * t * t, t * t * t * t * t);
    let r = 0.13572138 + 4.61539260 * t - 42.66032258 * t2 + 132.13108234 * t3 - 152.94239396 * t4 + 59.28637943 * t5;
    let g = 0.09140261 + 2.19418839 * t + 4.84296658 * t2 - 14.18503333 * t3 + 4.27729857 * t4 + 2.82956604 * t5;
    let b = 0.10667330 + 12.64194608 * t - 60.58204836 * t2 + 110.36276771 * t3 - 89.90310912 * t4 + 27.34824973 * t5;
    let u = |x: f64| (x.clamp(0.0, 1.0) * 255.0) as u8;
    (u(r), u(g), u(b))
}

pub(super) fn jet_color(t: f32, dark: bool) -> Color32 {
    let (r, g, b) = if t < 0.25 {
        let s = t / 0.25; (0.0, s, 1.0)
    } else if t < 0.5 {
        let s = (t - 0.25) / 0.25; (0.0, 1.0, 1.0 - s)
    } else if t < 0.75 {
        let s = (t - 0.5) / 0.25; (s, 1.0, 0.0)
    } else {
        let s = (t - 0.75) / 0.25; (1.0, 1.0 - s * 0.8, 0.0)
    };
    // On a light background, lift the floor so the lowest-density blue isn't invisible.
    let floor = if dark { 0.0 } else { 0.15 };
    let scale = 1.0 - floor;
    Color32::from_rgba_unmultiplied(
        ((floor + r * scale) * 255.0) as u8,
        ((floor + g * scale) * 255.0) as u8,
        ((floor + b * scale) * 255.0) as u8,
        220,
    )
}

/// Heat tint for a spillover-matrix cell: neutral gray on the diagonal,
/// orange→red proportional to spillover magnitude off-diagonal (saturating at ~25%).
pub(super) fn spill_cell_color(v: f64, is_diag: bool, dark: bool) -> Color32 {
    if is_diag {
        return if dark { Color32::from_rgb(55, 62, 72) } else { Color32::from_rgb(205, 212, 222) };
    }
    let a = (v.abs() / 0.25).clamp(0.0, 1.0);
    if a < 0.01 { return Color32::TRANSPARENT; }
    Color32::from_rgba_unmultiplied(230, 90, 40, (a * 210.0) as u8)
}

/// Stable color for a gate, keyed by its (immutable) `id` so a population keeps
/// its color across deletes/reorders — not by list position, which would
/// reshuffle every other gate's color whenever one is removed.
pub(super) fn gate_color(id: u32) -> (Color32, Color32) {
    const BASES: [(u8, u8, u8); 8] = [
        (220, 40, 40), (30, 160, 30), (40, 90, 230),
        (210, 130, 0), (170, 0, 170), (0, 150, 160),
        (230, 90, 0), (120, 0, 220),
    ];
    let (r, g, b) = BASES[(id as usize) % 8];
    (Color32::from_rgb(r, g, b), Color32::from_rgba_unmultiplied(r, g, b, 26))
}


/// Bundle the Inter UI font (Regular + SemiBold for headings) and the Phosphor icon
/// font, so the whole app renders with crisp, consistent typography and line-icons
/// instead of the built-in font + platform emoji.
pub(super) fn setup_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "Inter".to_owned(),
        std::sync::Arc::new(FontData::from_static(include_bytes!("../../assets/fonts/Inter-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "Inter-SemiBold".to_owned(),
        std::sync::Arc::new(FontData::from_static(include_bytes!("../../assets/fonts/Inter-SemiBold.ttf"))),
    );
    // Inter as the primary proportional face; keep egui's bundled font as a fallback
    // for any glyph Inter lacks.
    fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "Inter".to_owned());
    // A dedicated SemiBold family for headings.
    fonts.families.insert(
        FontFamily::Name("heading".into()),
        vec!["Inter-SemiBold".to_owned(), "Inter".to_owned()],
    );
    // Phosphor icon glyphs. `add_to_fonts` registers the "phosphor" font and inserts
    // it at index 1 of the Proportional family (right after Inter, ahead of egui's
    // default fallback fonts) so PUA icon codepoints resolve to Phosphor.
    //
    // NOTE: the bundled Inter TTFs are subset to DROP their Private-Use-Area glyphs.
    // Upstream Inter maps ~745 PUA codepoints; since Inter sits at index 0 it would
    // otherwise shadow the Phosphor icons (which live in the same PUA range) with
    // blank/placeholder glyphs — the cause of the "weird icon" rendering. With those
    // stripped, the index-1 Phosphor face is reached for every icon. Regenerate the
    // subset with `assets/fonts/strip-pua.py` if the Inter TTFs are ever updated.
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    // `add_to_fonts` only touches Proportional; add Phosphor to the heading and
    // monospace families too, since headings (e.g. the QC tab) and some labels embed
    // inline icons.
    fonts.families.entry(FontFamily::Name("heading".into())).or_default().insert(1, "phosphor".to_owned());
    fonts.families.entry(FontFamily::Monospace).or_default().insert(1, "phosphor".to_owned());
    ctx.set_fonts(fonts);
}

/// One-time style setup: spacing, padding, rounded widgets, readable text sizes.
/// (Spacing/text persist across the per-frame `set_visuals` calls.)
pub(super) fn setup_style(ctx: &egui::Context) {
    use egui::{FontFamily::{self, Monospace, Proportional}, FontId, TextStyle};
    let mut style = (*ctx.global_style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(8.0, 4.0);
    style.spacing.interact_size.y = 24.0;
    style.spacing.menu_margin = egui::Margin::same(6); // physical pixels in 0.38
    style.text_styles = [
        (TextStyle::Heading, FontId::new(16.5, FontFamily::Name("heading".into()))),
        (TextStyle::Body, FontId::new(14.0, Proportional)),
        (TextStyle::Button, FontId::new(14.0, Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, Monospace)),
        (TextStyle::Small, FontId::new(11.0, Proportional)),
    ].into();
    ctx.set_global_style(style);
}

/// Dark/light visuals with a teal accent (matching the app icon), cohesive panel
/// tones, soft shadows, and accent-tinted widget states. Rebuilt each frame because
/// `set_visuals` resets visuals.
pub(super) fn themed_visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let accent = Color32::from_rgb(38, 162, 156);
    v.selection.bg_fill = accent.linear_multiply(if dark { 0.55 } else { 0.35 });
    v.selection.stroke = Stroke::new(1.0_f32, accent);
    v.hyperlink_color = accent;

    if dark {
        let panel = Color32::from_rgb(30, 34, 41);
        let widget = Color32::from_rgb(42, 47, 56);
        let widget_hi = Color32::from_rgb(52, 58, 69);
        v.window_fill = Color32::from_rgb(24, 27, 33);
        v.panel_fill = panel;
        v.faint_bg_color = Color32::from_rgb(37, 42, 50);     // table stripe / faint fills
        v.extreme_bg_color = Color32::from_rgb(18, 20, 25);   // text edits, plot background
        v.widgets.noninteractive.bg_fill = panel;
        v.widgets.noninteractive.weak_bg_fill = panel;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(46, 51, 60));
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(192, 198, 207));
        v.widgets.inactive.bg_fill = widget;
        v.widgets.inactive.weak_bg_fill = widget;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(58, 64, 75));
        v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(208, 213, 221));
        v.widgets.hovered.bg_fill = widget_hi;
        v.widgets.hovered.weak_bg_fill = widget_hi;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, accent.linear_multiply(0.75));
        v.widgets.active.bg_fill = accent.linear_multiply(0.9);
        v.widgets.active.weak_bg_fill = accent.linear_multiply(0.9);
        v.widgets.active.bg_stroke = Stroke::new(1.0_f32, accent);
    } else {
        let panel = Color32::from_rgb(252, 252, 253);
        let widget = Color32::from_rgb(255, 255, 255);
        let widget_hi = Color32::from_rgb(236, 245, 244);
        v.window_fill = Color32::from_rgb(246, 247, 250);
        v.panel_fill = panel;
        v.faint_bg_color = Color32::from_rgb(241, 243, 246);
        v.extreme_bg_color = Color32::from_rgb(255, 255, 255);
        v.widgets.noninteractive.bg_fill = panel;
        v.widgets.noninteractive.weak_bg_fill = panel;
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(223, 227, 233));
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(58, 64, 72));
        v.widgets.inactive.bg_fill = widget;
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(244, 246, 248);
        v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(214, 219, 226));
        v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(44, 49, 57));
        v.widgets.hovered.bg_fill = widget_hi;
        v.widgets.hovered.weak_bg_fill = widget_hi;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, accent.linear_multiply(0.8));
        v.widgets.active.bg_fill = accent.linear_multiply(0.22);
        v.widgets.active.weak_bg_fill = accent.linear_multiply(0.22);
        v.widgets.active.bg_stroke = Stroke::new(1.0_f32, accent);
    }

    let r = egui::CornerRadius::same(6);
    for w in [
        &mut v.widgets.noninteractive, &mut v.widgets.inactive,
        &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open,
    ] {
        w.corner_radius = r;
    }
    v.window_corner_radius = egui::CornerRadius::same(10);
    v.menu_corner_radius = egui::CornerRadius::same(8);
    v.window_shadow = egui::epaint::Shadow {
        offset: [0, 4],   // physical pixels in 0.38
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 96 } else { 38 }),
    };
    v.popup_shadow = egui::epaint::Shadow {
        offset: [0, 3],
        blur: 12,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 90 } else { 30 }),
    };
    v
}

/// The application icon, embedded once and shared by every platform's icon path
/// (the eframe window icon below + the macOS Dock setter). Same source PNG the
/// `.app` bundle's `.icns` and the Windows `.exe` resource are generated from.
pub(super) const APP_ICON_PNG: &[u8] = include_bytes!("../../packaging/icon.png");

/// Decode the embedded icon into eframe's `IconData` for the window/taskbar icon.
/// Used by winit's `with_icon` (effective on **Windows** and Linux/X11; a no-op on
/// macOS, where `set_dock_icon` handles it). Returns `None` if decoding fails so a
/// bad icon never blocks the GUI.
pub(super) fn app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData { rgba: img.into_raw(), width, height })
}

/// True when this process is running from a macOS `.app` bundle (vs a bare binary
/// launched from a terminal). The bundle layout is `…/Foo.app/Contents/MacOS/foo`.
#[cfg(target_os = "macos")]
pub(super) fn running_in_app_bundle() -> bool {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().contains("/Contents/MacOS/"))
        .unwrap_or(false)
}

/// Set the macOS Dock / application icon at runtime from the embedded PNG.
///
/// winit does not support setting the dock icon on macOS (`with_icon` is a no-op
/// there), and the bundle's `.icns` only covers the installed `.app` — so the bare
/// binary (e.g. `cargo run` / `flowcyto gui file.fcs` from a terminal) otherwise
/// shows a generic icon.
///
/// Done **only for the bare binary**. Inside a `.app` we leave the Dock on the
/// bundle's own `.icns`: it's the same artwork, and the Dock renders a bundle icon
/// consistently between the pinned (idle) and running states. (The icon art carries
/// the standard macOS ~10% margin — `packaging/icon.png` is the 824/1024 grid — so
/// it renders at the same size as neighboring apps; a full-bleed icon looked
/// oversized when running vs pinned, which was the reported bug.)
///
/// Called from `update()` (not the `run_native` closure — a closure-time set is
/// clobbered when eframe finishes launching and macOS installs the default icon).
/// Every step is guarded and bails silently on failure — a missing icon must never
/// panic the GUI.
#[cfg(target_os = "macos")]
pub(super) fn set_dock_icon() {
    use objc2::ClassType; // brings `alloc` into scope
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{MainThreadMarker, NSData};

    if running_in_app_bundle() { return; }

    let Some(mtm) = MainThreadMarker::new() else { return };
    let data = NSData::with_bytes(APP_ICON_PNG);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else { return };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: called on the main thread with a valid NSImage we just constructed;
    // setting the application icon image has no other invariants.
    unsafe { app.setApplicationIconImage(Some(&image)); }
}

