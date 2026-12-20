//! Native macOS menu bar, built from the egui-free MenuState description.

#[allow(unused_imports)] // every item here is #[cfg(target_os = "macos")]
use super::*;


// ── Entry point ────────────────────────────────────────────────────────────

// ── Native macOS menu bar (muda) ─────────────────────────────────────────────

/// Menu item ids we dispatch on. Holds the live `Menu` so the native menu isn't
/// torn down. Actions mirror the in-app toolbar/keyboard so nothing diverges.
#[cfg(target_os = "macos")]
pub(super) struct MenuState {
    _menu: muda::Menu, // kept alive; never read
    // pub(super): `handle_menu_events` in the sibling `gui::ui_shell` module
    // dispatches on these ids (private fields would be E0616 across modules).
    pub(super) open: muda::MenuId,
    pub(super) save_gates: muda::MenuId,
    pub(super) save_session: muda::MenuId,
    pub(super) load_session: muda::MenuId,
    pub(super) save_plot: muda::MenuId,
    pub(super) report: muda::MenuId,
    pub(super) check_updates: muda::MenuId,
    pub(super) undo: muda::MenuId,
    pub(super) redo: muda::MenuId,
    pub(super) theme: muda::MenuId,
    pub(super) zoom_in: muda::MenuId,
    pub(super) zoom_out: muda::MenuId,
    pub(super) zoom_reset: muda::MenuId,
    pub(super) help: muda::MenuId,
    pub(super) tabs: [muda::MenuId; 7], // Plot, Histogram, Stats, Batch, Spillover, QC, Titration
}

#[cfg(target_os = "macos")]
pub(super) fn build_menu() -> MenuState {
    use muda::{accelerator::Accelerator, AboutMetadata, IsMenuItem, Menu, MenuItem,
               PredefinedMenuItem, Submenu};
    let acc = |s: &str| s.parse::<Accelerator>().ok();
    let menu = Menu::new();

    // Application menu (About / Hide / Quit).
    let app_m = Submenu::new("flowcyto", true);
    let about = PredefinedMenuItem::about(Some("About flowcyto"), Some(AboutMetadata {
        name: Some("flowcyto".into()),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        ..Default::default()
    }));
    let check_updates = MenuItem::new("Check for Updates…", true, None);
    let _ = app_m.append_items(&[
        &about, &check_updates, &PredefinedMenuItem::separator(),
        &PredefinedMenuItem::hide(None), &PredefinedMenuItem::quit(None),
    ]);

    // File.
    let file_m = Submenu::new("File", true);
    let open = MenuItem::new("Open FCS…", true, acc("CmdOrCtrl+O"));
    let save_gates = MenuItem::new("Save Gates…", true, acc("CmdOrCtrl+S"));
    let save_session = MenuItem::new("Save Session…", true, acc("CmdOrCtrl+Shift+S"));
    let load_session = MenuItem::new("Load Session…", true, None);
    let save_plot = MenuItem::new("Save Plot as PNG…", true, None);
    let report = MenuItem::new("Export Report…", true, None);
    let _ = file_m.append_items(&[
        &open, &PredefinedMenuItem::separator(),
        &save_gates, &save_session, &load_session,
        &PredefinedMenuItem::separator(), &save_plot, &report,
    ]);

    // Edit.
    let edit_m = Submenu::new("Edit", true);
    let undo = MenuItem::new("Undo", true, acc("CmdOrCtrl+Z"));
    let redo = MenuItem::new("Redo", true, acc("CmdOrCtrl+Shift+Z"));
    let _ = edit_m.append_items(&[&undo, &redo]);

    // View (tab switches + theme).
    let view_m = Submenu::new("View", true);
    let names = ["Plot", "Histogram", "Stats", "Batch", "Spillover", "QC", "Titration"];
    let tab_items: Vec<MenuItem> = names.iter().enumerate()
        .map(|(i, n)| MenuItem::new(*n, true, acc(&format!("CmdOrCtrl+{}", i + 1)))).collect();
    let theme = MenuItem::new("Toggle Light/Dark", true, None);
    let zoom_in = MenuItem::new("Zoom In", true, acc("CmdOrCtrl+Plus"));
    let zoom_out = MenuItem::new("Zoom Out", true, acc("CmdOrCtrl+-"));
    let zoom_reset = MenuItem::new("Actual Size", true, acc("CmdOrCtrl+0"));
    let tab_refs: Vec<&dyn IsMenuItem> = tab_items.iter().map(|m| m as &dyn IsMenuItem).collect();
    let _ = view_m.append_items(&tab_refs);
    let _ = view_m.append_items(&[
        &PredefinedMenuItem::separator() as &dyn IsMenuItem, &theme,
        &PredefinedMenuItem::separator(), &zoom_in, &zoom_out, &zoom_reset,
    ]);

    // Help (no accelerator on the item: F1 / `?` is handled in-app by egui,
    // and a muda accelerator for the same key would toggle it twice).
    let help_m = Submenu::new("Help", true);
    let help = MenuItem::new("Keyboard Shortcuts…", true, None);
    let _ = help_m.append_items(&[&help]);

    let _ = menu.append_items(&[&app_m, &file_m, &edit_m, &view_m, &help_m]);
    menu.init_for_nsapp();

    MenuState {
        open: open.id().clone(),
        save_gates: save_gates.id().clone(),
        save_session: save_session.id().clone(),
        load_session: load_session.id().clone(),
        save_plot: save_plot.id().clone(),
        report: report.id().clone(),
        check_updates: check_updates.id().clone(),
        undo: undo.id().clone(),
        redo: redo.id().clone(),
        theme: theme.id().clone(),
        zoom_in: zoom_in.id().clone(),
        zoom_out: zoom_out.id().clone(),
        zoom_reset: zoom_reset.id().clone(),
        help: help.id().clone(),
        tabs: std::array::from_fn(|i| tab_items[i].id().clone()),
        _menu: menu,
    }
}

