//! (the port's own) In-game Mods screen (modal id `mods`, from the home screen's MODS): lists the player's visual
//! mods from `<data>/mods` (`mods.json`), lets them toggle all mods or individual mods, reorder load priority, add
//! `.pak`/`.zip` files, inspect changes, clashes, ignored gameplay files and failures, and apply changes live without
//! restarting the game. Drawn on `WBP_CustomGame`'s tree with `list_look`, matching Replays and Custom Games.

use std::any::Any;

use serde_json::json;

use super::controller::{Controller, Cx, Handler};
use super::custom_text;
use super::list_look::{self, ACCENT, BODY_FACE, CREAM, CREAM_DIM, STATUS_FACE, TITLE_FACE};
use super::list_look::{add, block, fit, label, lean_row, mark_card, plain, row_card, set, sized};
use super::manager::{Manager, Modal};
use super::view::MenuView;
use super::widgets::common::{ModalBase, fill_page, palette_entry};
use super::widgets::controls::buttons::{ButtonMain, ButtonSecondary};
use super::widgets::controls::interactor::{self, batch_set_context, batch_set_scroll_box, set_focused};
use super::widgets::controls::{bind, find, set_id, slot_z_order};
use super::widgets::custom_game::{TOP_BUTTONS_PAD, TOP_GAP};
use super::widgets::nav::{GlobalNav, live};
use super::widgets::social::SocialPanel;
use crate::bundle::Rgba;
use crate::launcher::mods::{Applied, ModRow, ModsView};
use crate::launcher::{Note, Tone, words as w};
use crate::slate::{HAlign, Justify, Margin, VAlign, Vis, WidgetId};

/// The screen's class (drawn on `WBP_CustomGame`'s tree, `view.rs` TREE_OF) and its modal id.
pub const CLASS: &str = "ModsBrowser";
pub const MODAL_ID: &str = "mods";

/// What the in-game Mods screen asks of the program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModCmd {
    /// Toggles the master "All mods" switch.
    ToggleUse,
    /// Toggles one mod on or off.
    Toggle { file: String },
    /// Moves a mod to index `to` in the priority list (lower in the list wins).
    Move { file: String, to: usize },
    /// Opens `<data>/mods` in the file manager, selecting `select` when present.
    OpenFolder { select: Option<String> },
    /// Opens the OS file picker to add a `.pak` or `.zip` mod.
    Add,
    /// Builds the mod layer in the background and hot-reloads the store on completion.
    Apply,
    /// Cancels an in-progress background mod layer build.
    Cancel,
    /// Turns all mods off and applies to restore the clean beta store after a failed apply.
    DisableAllAndApply,
}

/// The Mods state shared between `mvs-app` and `ModsBrowser` through `Session`.
#[derive(Debug)]
pub struct ModsState {
    /// The current mod list, status, notes and report rows (shared with the launcher's model).
    pub view: ModsView,
    /// Live progress line while a background mod apply runs (empty when idle).
    pub progress: String,
    /// Whether the program has a usable beta paks source to apply mods against.
    pub can_apply: bool,
    /// Bumped whenever `view`, `progress` or `can_apply` changes.
    pub version: u64,
    /// True while the Mods modal is shown (the app polls the mods folder and accepts dropped files).
    pub open: bool,
    /// Set by the screen on open to ask the app for a fresh rescan and state push.
    pub wanted: bool,
    /// Pending commands drained by the app each frame.
    pub cmds: Vec<ModCmd>,
    /// Reopens the Mods screen right after a live store hot-reload finishes.
    pub reopen: bool,
    /// Selected mod file preserved across refreshes and hot-reloads.
    pub selected_file: Option<String>,
}

impl Default for ModsState {
    fn default() -> ModsState {
        ModsState {
            view: ModsView::default(),
            progress: String::new(),
            can_apply: true,
            version: 0,
            open: false,
            wanted: false,
            cmds: Vec::new(),
            reopen: false,
            selected_file: None,
        }
    }
}

impl ModsState {
    /// Updates the screen's snapshot; bumps `version` only when something changed.
    pub fn set_state(&mut self, view: ModsView, progress: String, can_apply: bool) {
        if self.view != view || self.progress != progress || self.can_apply != can_apply {
            self.view = view;
            self.progress = progress;
            self.can_apply = can_apply;
            self.version += 1;
        }
        self.wanted = false;
    }
}

// The look: 2560 x 1440 page (`WBP_CustomGame`), left mod list, right detail & apply panel.
const HEADER_MORE: f64 = 40.0;
const TOP_ALL_W: f64 = 320.0;
const TOP_ADD_W: f64 = 240.0;
const TOP_FOLDER_W: f64 = 290.0;
const ROW_H: f64 = 138.0;
const ROW_GAP: f64 = 12.0;
const STRIP_W: f64 = 10.0;
const BADGE_W: f64 = 176.0;
const ROW_PAD: f64 = 24.0;
const SIZE_W: f64 = 160.0;
const NAME_FONT: f64 = 42.0;
const SUB_FONT: f64 = 24.0;
const TAG_FONT: f64 = 21.0;
const SIZE_FONT: f64 = 32.0;
const BADGE_FONT: f64 = 26.0;
const FOCUS_OUT: f64 = 8.0;
const FOCUS_ROOM: f64 = 25.0;
const FADED: f64 = 0.48;

const PANEL_W: f64 = 780.0;
const PANEL_GAP: f64 = 36.0;
const PANEL_PAD: f64 = 30.0;
const PANEL_NAME_FONT: f64 = 40.0;
const PANEL_META_FONT: f64 = 24.0;
const HEADING_FONT: f64 = 22.0;
const DETAIL_FONT: f64 = 22.0;
const PATH_FONT: f64 = 20.0;
const STATUS_BODY_FONT: f64 = 23.0;
const STATUS_FONT: f64 = 40.0;
const HINT_FONT: f64 = 24.0;
const NOTE_FONT: f64 = 22.0;
const LIST_FILL: f64 = 3.0;
const BUTTON_H: f64 = 74.0;
const BUTTON_GAP: f64 = 14.0;

const PANEL_BG: Rgba = [0.006995, 0.008023, 0.022174, 0.86];
const OK_COLOR: Rgba = [0.18, 0.82, 0.52, 1.0];
const WARN_COLOR: Rgba = [0.95, 0.72, 0.22, 1.0];
const BAD_COLOR: Rgba = [0.94, 0.30, 0.32, 1.0];
const DIM_STRIP: Rgba = [0.30, 0.33, 0.38, 1.0];
const BADGE_ON_BG: Rgba = [0.05, 0.24, 0.26, 1.0];
const BADGE_OFF_BG: Rgba = [0.05, 0.06, 0.09, 1.0];
const NOTE_BG: Rgba = [0.015, 0.024, 0.055, 0.85];

/// Parts of `WBP_CustomGame` this screen leaves out.
const LEFT_OUT: [&str; 7] = [
    "SizeBox_4",
    "Image",
    "WBP_CustomGameTeam_ffa",
    "HorizontalBox_408",
    "SpectatorDivider",
    "AddSpectatorsBox",
    "LoadingIndicator",
];

const H_APPLY: u32 = 1;
const H_ALL_MODS: u32 = 2;
const H_ADD: u32 = 3;
const H_OPEN_FOLDER: u32 = 4;
const H_TOGGLE_SEL: u32 = 5;
const H_MOVE_UP: u32 = 6;
const H_MOVE_DOWN: u32 = 7;
const H_DISABLE_ALL: u32 = 8;
const H_SCROLL: u32 = 9;
const H_ROW_CLICK: u32 = 0x1_0000;
const H_ROW_FOCUS: u32 = 0x2_0000;
const H_ROW_UNFOCUS: u32 = 0x3_0000;
const ROW_IDS: u32 = 0x1_0000;

fn tone_color(t: Tone) -> Rgba {
    match t {
        Tone::Plain => CREAM_DIM,
        Tone::Ok => OK_COLOR,
        Tone::Warn => WARN_COLOR,
        Tone::Bad => BAD_COLOR,
    }
}

/// The problem lines a mod row carries, in severity order.
pub fn row_marks(r: &ModRow) -> Vec<(Tone, String)> {
    let mut out = Vec::new();
    if let Some(why) = &r.refused {
        out.push((Tone::Bad, why.clone()));
    }
    if !r.failures.is_empty() {
        out.push((Tone::Bad, w::files_failed(r.failures.len())));
    }
    if !r.gameplay.is_empty() {
        out.push((Tone::Warn, w::gameplay_ignored(r.gameplay.len())));
    }
    for c in &r.clashes {
        out.push((Tone::Warn, c.clone()));
    }
    out
}

/// A row's summary subtitle line.
fn row_summary(row: &ModRow) -> String {
    if !row.applied {
        w::NOT_APPLIED.to_owned()
    } else if row.changes.is_empty() {
        w::MOD_NO_FILES.to_owned()
    } else {
        row.changes.clone()
    }
}

/// A row's status strip colour.
fn row_strip_color(cx: &Cx<'_>, row: &ModRow, use_mods: bool) -> Rgba {
    if row.refused.is_some() || !row.failures.is_empty() {
        BAD_COLOR
    } else if !row.gameplay.is_empty() || !row.clashes.is_empty() {
        WARN_COLOR
    } else if row.on && use_mods {
        palette_entry(cx, ACCENT)
    } else {
        DIM_STRIP
    }
}

/// The footer status line and its tone.
fn footer_status(view: &ModsView, progress: &str, can_apply: bool) -> (Tone, String) {
    if !can_apply {
        return (Tone::Warn, custom_text::MODS_NO_BETA.to_owned());
    }
    match &view.applied {
        Applied::Current if view.on == 0 => (Tone::Plain, w::MODS_NONE_ON.to_owned()),
        Applied::Current => (Tone::Ok, w::MODS_CURRENT.to_owned()),
        Applied::Pending => (Tone::Warn, w::MODS_PENDING.to_owned()),
        Applied::Applying => {
            if progress.is_empty() {
                (Tone::Plain, w::MODS_APPLYING.to_owned())
            } else {
                (Tone::Plain, format!("{}  {progress}", w::MODS_APPLYING))
            }
        }
        Applied::Failed(why) => (Tone::Bad, w::mods_failed(why)),
        Applied::StoreGiven => (Tone::Warn, custom_text::MODS_NO_BETA.to_owned()),
    }
}

/// One row of the mods list.
#[derive(Debug)]
struct Row {
    data: ModRow,
    entry: WidgetId,
    interactor: WidgetId,
    name_text: WidgetId,
    sub_text: WidgetId,
    tag_text: WidgetId,
    tag_color: Rgba,
    strip: WidgetId,
    strip_color: Rgba,
    shade: WidgetId,
}

/// The right-hand detail and apply panel.
#[derive(Debug, Default)]
struct Panel {
    header_name: Option<WidgetId>,
    header_meta: Option<WidgetId>,
    mod_buttons: Option<WidgetId>,
    detail_scroll: Option<WidgetId>,
    detail_box: Option<WidgetId>,
    status_dot: Option<WidgetId>,
    status_text: Option<WidgetId>,
    clear_slot: Option<WidgetId>,
}

/// The in-game Mods screen.
#[derive(Debug, Default)]
pub struct ModsBrowser {
    base: ModalBase,
    shown: bool,
    drawn: u64,
    all_mods_button: Option<WidgetId>,
    add_button: Option<WidgetId>,
    folder_button: Option<WidgetId>,
    toggle_button: Option<WidgetId>,
    up_button: Option<WidgetId>,
    down_button: Option<WidgetId>,
    disable_all_button: Option<WidgetId>,
    notes_box: Option<WidgetId>,
    hints_text: Option<WidgetId>,
    empty_box: Option<WidgetId>,
    count: Option<WidgetId>,
    rows: Vec<Row>,
    selected: Option<usize>,
    panel: Panel,
}

impl ModsBrowser {
    pub fn make(_cx: &mut Cx<'_>) -> Box<dyn Controller> {
        Box::new(ModsBrowser::default())
    }

    fn scroll(cx: &Cx<'_>) -> WidgetId {
        find(cx, "AddPlayerScrollContainer")
    }

    fn button_interactor(cx: &Cx<'_>, w: WidgetId) -> WidgetId {
        cx.view.tree().find_in(w, "UI_Interactor")
    }

    fn header(&mut self, cx: &mut Cx<'_>) {
        list_look::header(cx, custom_text::MODS_TITLE);
        list_look::header_taller(cx, HEADER_MORE);
        self.count = Some(list_look::header_count(cx, "ModsCount"));
    }

    /// A `UI_ButtonSecondary` at the header's top right, `right` in from the right edge.
    fn add_top_button(&self, cx: &mut Cx<'_>, name: &str, text: &str, width: f64, right: f64, click: u32) -> WidgetId {
        let w = MenuView::create(cx, "UI_ButtonSecondary");
        let back = find(cx, "CancelCustomGameButton");
        let mut props = cx.view.tree().props(back).clone();
        if let serde_json::Value::Object(o) = &mut props {
            o.insert("buttonLabel".into(), json!({ "CultureInvariantString": text }));
            o.insert("OverrideSize".into(), json!({ "X": width, "Y": BUTTON_H }));
            for (k, v) in o.clone() {
                cx.view.tree_mut().set_prop(w, &k, v);
            }
        }
        set(cx, w, |x| {
            x.name = name.to_string();
            x.h_align = HAlign::Right;
            x.v_align = VAlign::Top;
            x.pad = Margin { r: right, ..TOP_BUTTONS_PAD };
        });
        let overlay = find(cx, "Overlay_128");
        MenuView::add_child(cx, overlay, w, None);
        let me = cx.w;
        cx.visit::<ButtonSecondary, _>(w, |b, cx| {
            b.set_label(cx, text);
            b.on_click.add(Handler { owner: me, id: click });
        });
        w
    }

    /// A `UI_ButtonSecondary` inside a horizontal row in the right-hand panel.
    fn add_panel_button(
        cx: &mut Cx<'_>,
        parent: WidgetId,
        name: &str,
        text: &str,
        width: f64,
        first: bool,
        click: u32,
    ) -> WidgetId {
        let w = MenuView::create(cx, "UI_ButtonSecondary");
        let back = find(cx, "CancelCustomGameButton");
        let mut props = cx.view.tree().props(back).clone();
        if let serde_json::Value::Object(o) = &mut props {
            o.insert("buttonLabel".into(), json!({ "CultureInvariantString": text }));
            o.insert("OverrideSize".into(), json!({ "X": width, "Y": BUTTON_H }));
            for (k, v) in o.clone() {
                cx.view.tree_mut().set_prop(w, &k, v);
            }
        }
        set(cx, w, |x| {
            x.name = name.to_string();
            x.fill = 1.0;
            x.h_align = HAlign::Fill;
            x.pad = Margin { l: if first { 0.0 } else { BUTTON_GAP }, ..Margin::default() };
        });
        add(cx, parent, w);
        let me = cx.w;
        cx.visit::<ButtonSecondary, _>(w, |b, cx| {
            b.set_label(cx, text);
            b.on_click.add(Handler { owner: me, id: click });
        });
        w
    }

    /// Builds the left column's notes strip & hints strip, and the right-hand details/apply panel.
    fn build_layout(&mut self, cx: &mut Cx<'_>) {
        let accent = palette_entry(cx, ACCENT);
        let body = find(cx, "HorizontalBox_281");
        let list_col = find(cx, "VerticalBox_0");
        set(cx, list_col, |x| x.fill = 1.0);

        // Notes banner above the list (shown when non-empty: add feedback, deep folder warning, save error)
        let notes_wrap = plain(cx, "Overlay", "ModsNotesWrap");
        set(cx, notes_wrap, |x| {
            x.pad = Margin { l: 25.0, t: 0.0, r: 25.0, b: 14.0 };
            x.vis = Vis::Collapsed;
        });
        let notes_bg = block(cx, "ModsNotesBg", NOTE_BG);
        add(cx, notes_wrap, notes_bg);
        let notes_col = plain(cx, "VerticalBox", "ModsNotesBox");
        set(cx, notes_col, |x| x.pad = Margin { l: 22.0, t: 14.0, r: 22.0, b: 14.0 });
        add(cx, notes_wrap, notes_col);
        MenuView::add_child(cx, list_col, notes_wrap, Some(0));
        self.notes_box = Some(notes_wrap);

        // Hints line under the list
        let hints = label(cx, "ModsHints", BODY_FACE, HINT_FONT, CREAM_DIM);
        set(cx, hints, |x| {
            x.text = format!("{}  \u{00B7}  {}  \u{00B7}  {}", w::MODS_ORDER, w::MODS_SIG, w::MODS_TEAM_COLOURS);
            x.wrap_at = 1400.0;
            x.pad = Margin { l: 25.0, t: 10.0, r: 25.0, b: 10.0 };
        });
        add(cx, list_col, hints);
        self.hints_text = Some(hints);

        // Right-hand details and apply panel
        let root = sized(cx, "ModsPanel", PANEL_W, f64::NAN);
        set(cx, root, |x| {
            x.vis = Vis::SelfHitTestInvisible;
            x.pad = Margin { l: PANEL_GAP, ..Margin::default() };
            x.fill = 0.0;
            x.v_align = VAlign::Fill;
        });
        add(cx, body, root);
        let ov = plain(cx, "Overlay", "ModsPanelOverlay");
        set(cx, ov, |x| x.vis = Vis::SelfHitTestInvisible);
        add(cx, root, ov);
        let back = block(cx, "ModsPanelBack", PANEL_BG);
        add(cx, ov, back);
        let edge = sized(cx, "ModsPanelEdge", f64::NAN, STRIP_W);
        set(cx, edge, |x| x.v_align = VAlign::Top);
        let edge_fill = block(cx, "ModsPanelEdgeFill", accent);
        add(cx, edge, edge_fill);
        add(cx, ov, edge);

        let col = plain(cx, "VerticalBox", "ModsPanelCol");
        set(cx, col, |x| {
            x.vis = Vis::SelfHitTestInvisible;
            x.pad = Margin { l: PANEL_PAD, t: PANEL_PAD + STRIP_W, r: PANEL_PAD, b: PANEL_PAD };
        });
        add(cx, ov, col);

        // Selected mod header
        let header_name = label(cx, "ModDetailName", TITLE_FACE, PANEL_NAME_FONT, CREAM);
        set(cx, header_name, |x| x.upper = true);
        let name_fit = fit(cx, header_name);
        add(cx, col, name_fit);
        let header_meta = label(cx, "ModDetailMeta", BODY_FACE, PANEL_META_FONT, CREAM_DIM);
        set(cx, header_meta, |x| {
            x.wrap_at = PANEL_W - 2.0 * PANEL_PAD;
            x.pad = Margin { t: 4.0, b: 16.0, ..Margin::default() };
        });
        add(cx, col, header_meta);

        // Selected mod action buttons row (populated in post_show)
        let mod_buttons = plain(cx, "HorizontalBox", "ModActionsRow");
        set(cx, mod_buttons, |x| {
            x.vis = Vis::SelfHitTestInvisible;
            x.pad = Margin { b: 18.0, ..Margin::default() };
        });
        add(cx, col, mod_buttons);

        // Scrollable detail body (changes, problems, clashes, files)
        let detail_scroll = plain(cx, "ScrollBox", "ModDetailScroll");
        set(cx, detail_scroll, |x| {
            x.vis = Vis::Visible;
            x.fill = 1.0;
            x.clip = true;
            x.pad = Margin { b: 18.0, ..Margin::default() };
        });
        add(cx, col, detail_scroll);
        let detail_box = plain(cx, "VerticalBox", "ModDetailBox");
        add(cx, detail_scroll, detail_box);

        // Divider above apply footer
        let div = sized(cx, "ModsFooterDivider", f64::NAN, 2.0);
        set(cx, div, |x| x.pad = Margin { b: 16.0, ..Margin::default() });
        let div_fill = block(cx, "ModsFooterDividerFill", [1.0, 1.0, 1.0, 0.16]);
        add(cx, div, div_fill);
        add(cx, col, div);

        // Status row (dot + text)
        let status_row = plain(cx, "HorizontalBox", "ModsStatusRow");
        set(cx, status_row, |x| x.pad = Margin { b: 14.0, ..Margin::default() });
        add(cx, col, status_row);
        let dot_box = sized(cx, "ModsStatusDotBox", 14.0, 14.0);
        set(cx, dot_box, |x| {
            x.v_align = VAlign::Center;
            x.pad = Margin { r: 12.0, ..Margin::default() };
        });
        let status_dot = block(cx, "ModsStatusDot", CREAM_DIM);
        add(cx, dot_box, status_dot);
        add(cx, status_row, dot_box);
        let status_text = label(cx, "ModsStatusText", BODY_FACE, STATUS_BODY_FONT, CREAM);
        set(cx, status_text, |x| {
            x.fill = 1.0;
            x.wrap_at = PANEL_W - 2.0 * PANEL_PAD - 30.0;
            x.v_align = VAlign::Center;
        });
        add(cx, status_row, status_text);

        // Recovery button slot (visible only when an apply failed)
        let clear_slot = plain(cx, "HorizontalBox", "ModsClearSlot");
        set(cx, clear_slot, |x| {
            x.vis = Vis::Collapsed;
            x.pad = Margin { b: BUTTON_GAP, ..Margin::default() };
        });
        add(cx, col, clear_slot);

        // Primary APPLY NOW / CANCEL button (`Btn_StartMatch` moved into the panel's foot)
        let apply = find(cx, "Btn_StartMatch");
        cx.view.tree_mut().insert(col, apply, None);
        set(cx, apply, |x| {
            x.h_align = HAlign::Fill;
            x.v_align = VAlign::Bottom;
            x.pad = Margin::default();
            x.fill = 0.0;
        });

        self.panel = Panel {
            header_name: Some(header_name),
            header_meta: Some(header_meta),
            mod_buttons: Some(mod_buttons),
            detail_scroll: Some(detail_scroll),
            detail_box: Some(detail_box),
            status_dot: Some(status_dot),
            status_text: Some(status_text),
            clear_slot: Some(clear_slot),
        };
    }

    fn update_empty(&mut self, cx: &mut Cx<'_>, empty: bool, folder: &str) {
        let t = find(cx, "ErrorInfoText");
        set(cx, t, |w| {
            w.typeface = Some(STATUS_FACE.to_string());
            w.font_size = STATUS_FONT;
            w.color = CREAM;
            w.justify = Justify::Center;
            w.h_align = HAlign::Center;
            w.v_align = VAlign::Top;
            w.pad = Margin { t: 90.0, ..Margin::default() };
            w.text = if empty { custom_text::MODS_EMPTY.to_string() } else { String::new() };
            w.vis = if empty { Vis::HitTestInvisible } else { Vis::Collapsed };
        });
        if self.empty_box.is_none()
            && let Some(parent) = cx.view.tree().widget(t).parent
        {
            let col = plain(cx, "VerticalBox", "ModsEmptyGuide");
            set(cx, col, |x| {
                x.h_align = HAlign::Center;
                x.v_align = VAlign::Top;
                x.pad = Margin { l: 80.0, t: 170.0, r: 80.0, b: 0.0 };
            });
            add(cx, parent, col);
            self.empty_box = Some(col);
        }
        if let Some(col) = self.empty_box {
            for c in cx.view.tree().widget(col).children.clone() {
                MenuView::discard(cx, c);
            }
            set(cx, col, |x| x.vis = if empty { Vis::HitTestInvisible } else { Vis::Collapsed });
            if empty {
                let wrap = 1220.0;
                let accent = palette_entry(cx, ACCENT);
                for text in [w::MODS_WHAT, w::MODS_WORKS] {
                    let p = label(cx, "EmptyPara", BODY_FACE, 26.0, CREAM_DIM);
                    set(cx, p, |x| {
                        x.text = text.to_string();
                        x.wrap_at = wrap;
                        x.pad = Margin { b: 14.0, ..Margin::default() };
                    });
                    add(cx, col, p);
                }
                let how = label(cx, "EmptyHow", TITLE_FACE, 26.0, accent);
                set(cx, how, |x| {
                    x.text = w::MODS_HOW.to_uppercase();
                    x.pad = Margin { t: 14.0, b: 10.0, ..Margin::default() };
                });
                add(cx, col, how);
                for (k, way) in w::MODS_WAYS.iter().enumerate() {
                    let line = label(cx, "EmptyWay", BODY_FACE, 25.0, CREAM);
                    set(cx, line, |x| {
                        x.text = format!("{}.  {way}", k + 1);
                        x.wrap_at = wrap;
                        x.pad = Margin { b: 8.0, ..Margin::default() };
                    });
                    add(cx, col, line);
                }
                if !folder.is_empty() {
                    let path = label(cx, "EmptyFolder", BODY_FACE, 22.0, CREAM_DIM);
                    set(cx, path, |x| {
                        x.text = format!("{}: {folder}", w::MODS_FOLDER);
                        x.wrap_at = wrap;
                        x.pad = Margin { t: 16.0, ..Margin::default() };
                    });
                    add(cx, col, path);
                }
            }
        }
        let b = find(cx, "Overlay_87");
        set(cx, b, |x| x.fill = if empty { LIST_FILL } else { 0.0 });
        let s = Self::scroll(cx);
        set(cx, s, |x| x.vis = if empty { Vis::Collapsed } else { Vis::Visible });
        if let Some(h) = self.hints_text {
            set(cx, h, |x| x.vis = if empty { Vis::Collapsed } else { Vis::HitTestInvisible });
        }
    }

    fn update_notes(&self, cx: &mut Cx<'_>, notes: &[Note]) {
        let Some(wrap) = self.notes_box else { return };
        let col = cx.view.tree().find_in(wrap, "ModsNotesBox");
        for c in cx.view.tree().widget(col).children.clone() {
            MenuView::discard(cx, c);
        }
        set(cx, wrap, |x| x.vis = if notes.is_empty() { Vis::Collapsed } else { Vis::HitTestInvisible });
        for n in notes {
            let line = label(cx, "ModNote", BODY_FACE, NOTE_FONT, tone_color(n.tone));
            set(cx, line, |x| {
                x.text = n.text.clone();
                x.wrap_at = 1360.0;
                x.pad = Margin { b: 4.0, ..Margin::default() };
            });
            add(cx, col, line);
        }
    }

    fn take_state(&mut self, cx: &mut Cx<'_>) {
        if !self.shown || cx.view.session.mods.version == self.drawn {
            return;
        }
        self.drawn = cx.view.session.mods.version;
        let view = cx.view.session.mods.view.clone();
        let progress = cx.view.session.mods.progress.clone();
        let can_apply = cx.view.session.mods.can_apply;
        self.draw(cx, &view, &progress, can_apply);
    }

    fn draw(&mut self, cx: &mut Cx<'_>, view: &ModsView, progress: &str, can_apply: bool) {
        let focused = cx.view.manager.get_currently_focused(0);
        let had_row_focus = self.rows.iter().any(|r| Some(r.interactor) == focused);
        let was = self
            .selected
            .and_then(|i| self.rows.get(i))
            .map(|r| r.data.file.clone())
            .or_else(|| cx.view.session.mods.selected_file.clone());
        let at = self.selected.unwrap_or(0);
        for r in std::mem::take(&mut self.rows) {
            MenuView::discard(cx, r.entry);
        }
        for (i, row) in view.rows.iter().enumerate() {
            let r = self.add_row(cx, i, row, view.use_mods);
            self.rows.push(r);
        }
        if let Some(c) = self.count {
            let line =
                if view.rows.is_empty() { String::new() } else { custom_text::mods_count(view.rows.len(), view.on) };
            set(cx, c, |x| x.text = line);
        }
        let applying = matches!(view.applied, Applied::Applying);
        if let Some(b) = self.all_mods_button {
            let text = if view.use_mods { custom_text::MODS_ALL_ON } else { custom_text::MODS_ALL_OFF };
            cx.visit::<ButtonSecondary, _>(b, |b, cx| b.set_label(cx, text));
            interactor::set_interactable(cx, Self::button_interactor(cx, b), !applying);
        }
        if let Some(b) = self.add_button {
            interactor::set_interactable(cx, Self::button_interactor(cx, b), !applying);
        }
        self.update_notes(cx, &view.notes);
        self.update_empty(cx, self.rows.is_empty(), &view.folder);
        self.selected = was
            .and_then(|f| self.rows.iter().position(|r| r.data.file == f))
            .or_else(|| (!self.rows.is_empty()).then(|| at.min(self.rows.len() - 1)));
        cx.view.session.mods.selected_file = self.selected.and_then(|i| self.rows.get(i)).map(|r| r.data.file.clone());
        let ctx = self.base.context.clone();
        self.update_context(cx, &ctx);
        self.refresh_footer(cx, view, progress, can_apply);
        self.refresh_panel(cx, view);
        if let Some(i) = self.selected {
            self.mark(cx, i, true);
        }
        if (had_row_focus || focused.is_none())
            && let Some(r) = self.selected.and_then(|i| self.rows.get(i))
        {
            let target = r.interactor;
            set_focused(cx, target, false);
        }
    }

    fn add_row(&mut self, cx: &mut Cx<'_>, index: usize, row: &ModRow, use_mods: bool) -> Row {
        let w = MenuView::create(cx, "UI_MatchHistoryEntry");
        let tree = cx.view.tree();
        let interactor = tree.find_in(w, "UI_Interactor");
        let frame = tree.find_in(w, "Overlay_1");
        let hb = tree.find_in(w, "HorizontalBox_0");
        let text_col = tree.find_in(w, "VerticalBox_0");
        let portraits = tree.find_in(w, "Overlay_0");
        let backing = tree.find_in(w, "Image_145");
        let result_col = tree.find_in(w, "VerticalBox_1");
        let mode_text_w = tree.find_in(w, "GameModeText");
        let map_text = tree.find_in(w, "MapText");
        let tag_w = tree.find_in(w, "Spectate_VictoryTextHeader");
        let focus = tree.find_in(w, "UI_FocusedCommon");

        let (card, shade) = row_card(cx, frame, "ModCard", None);
        let strip_color = row_strip_color(cx, row, use_mods);

        // Status strip on the left
        let strip = sized(cx, "ModStrip", STRIP_W, ROW_H);
        let strip_fill = block(cx, "ModStripFill", strip_color);
        add(cx, strip, strip_fill);
        MenuView::add_child(cx, hb, strip, Some(0));

        // Priority + ON/OFF badge
        let active = row.on && use_mods;
        let badge = sized(cx, "ModBadge", BADGE_W, ROW_H);
        let badge_ov = plain(cx, "Overlay", "ModBadgeOv");
        let badge_bg = block(cx, "ModBadgeBg", if active { BADGE_ON_BG } else { BADGE_OFF_BG });
        add(cx, badge_ov, badge_bg);
        let badge_lbl = label(cx, "ModBadgeText", TITLE_FACE, BADGE_FONT, if active { CREAM } else { CREAM_DIM });
        set(cx, badge_lbl, |x| {
            x.text = custom_text::mod_slot_label(index, row.on);
            x.h_align = HAlign::Center;
            x.v_align = VAlign::Center;
            x.justify = Justify::Center;
        });
        add(cx, badge_ov, badge_lbl);
        add(cx, badge, badge_ov);
        MenuView::add_child(cx, hb, badge, Some(1));

        // Mod name, summary and first problem mark
        set(cx, text_col, |x| {
            x.fill = 1.0;
            x.clip = true;
            x.v_align = VAlign::Center;
            x.pad = Margin { l: ROW_PAD, t: 0.0, r: ROW_PAD, b: 0.0 };
        });
        set(cx, map_text, |x| {
            x.text = row.name.clone();
            x.font_size = NAME_FONT;
            x.color = if active { CREAM } else { CREAM_DIM };
            x.upper = true;
        });
        let at = cx.view.tree().widget(text_col).children.iter().position(|&c| c == map_text);
        let name_fit = fit(cx, map_text);
        cx.view.tree_mut().insert(text_col, name_fit, at);

        let summary = row_summary(row);
        set(cx, mode_text_w, |x| {
            x.text = summary;
            x.font_size = SUB_FONT;
            x.color = CREAM_DIM;
        });
        cx.view.tree_mut().insert(text_col, mode_text_w, None);

        let marks = row_marks(row);
        let (tag_line, tag_color) = marks.first().map_or((String::new(), palette_entry(cx, ACCENT)), |(t, s)| {
            let line = if marks.len() > 1 { format!("{s} (+{})", marks.len() - 1) } else { s.clone() };
            (line, tone_color(*t))
        });
        cx.view.tree_mut().insert(text_col, tag_w, None);
        set(cx, tag_w, |x| {
            x.text = tag_line.clone();
            x.upper = false;
            x.font_size = TAG_FONT;
            x.color = tag_color;
            x.pad = Margin { t: 4.0, ..Margin::default() };
            x.vis = if tag_line.is_empty() { Vis::Collapsed } else { Vis::HitTestInvisible };
        });

        set(cx, result_col, |x| x.vis = Vis::Collapsed);
        set(cx, backing, |x| x.vis = Vis::Collapsed);
        set(cx, portraits, |x| x.vis = Vis::Collapsed);

        // File size on the right
        let size_box = sized(cx, "ModSizeBox", SIZE_W, f64::NAN);
        set(cx, size_box, |x| {
            x.v_align = VAlign::Center;
            x.pad = Margin { l: 12.0, t: 0.0, r: ROW_PAD, b: 0.0 };
        });
        let size_lbl = label(cx, "ModSize", TITLE_FACE, SIZE_FONT, CREAM_DIM);
        set(cx, size_lbl, |x| {
            x.text = row.size.clone();
            x.h_align = HAlign::Right;
            x.justify = Justify::Right;
        });
        add(cx, size_box, size_lbl);
        add(cx, hb, size_box);

        set(cx, hb, |x| x.pad = Margin::default());
        lean_row(cx, &[card, hb], &[badge_lbl, text_col, size_box]);

        set(cx, focus, |x| x.pad = Margin { l: -FOCUS_OUT, t: -FOCUS_OUT, r: -FOCUS_OUT, b: -FOCUS_OUT });
        let scroll = Self::scroll(cx);
        batch_set_scroll_box(cx, &[interactor], scroll);
        set_id(cx, interactor, &row.file);
        let i = u32::try_from(index).unwrap_or(ROW_IDS - 1).min(ROW_IDS - 1);
        bind(cx, interactor, |s| &mut s.on_focus, H_ROW_FOCUS + i);
        bind(cx, interactor, |s| &mut s.on_unfocus, H_ROW_UNFOCUS + i);
        bind(cx, interactor, |s| &mut s.on_click, H_ROW_CLICK + i);
        MenuView::add_child(cx, scroll, w, None);
        set(cx, w, |x| {
            x.pad = Margin { l: FOCUS_ROOM, t: FOCUS_OUT, r: FOCUS_ROOM, b: ROW_GAP };
            if !active && row.refused.is_none() {
                x.opacity = FADED;
            }
        });
        Row {
            data: row.clone(),
            entry: w,
            interactor,
            name_text: map_text,
            sub_text: mode_text_w,
            tag_text: tag_w,
            tag_color,
            strip: strip_fill,
            strip_color,
            shade,
        }
    }

    fn refresh_footer(&mut self, cx: &mut Cx<'_>, view: &ModsView, progress: &str, can_apply: bool) {
        let (t, text) = footer_status(view, progress, can_apply);
        if let Some(dot) = self.panel.status_dot {
            set(cx, dot, |x| x.brush_color = tone_color(t));
        }
        if let Some(lbl) = self.panel.status_text {
            set(cx, lbl, |x| {
                x.text = text;
                x.color = if t == Tone::Bad { BAD_COLOR } else { CREAM };
            });
        }
        let applying = matches!(view.applied, Applied::Applying);
        let failed = matches!(view.applied, Applied::Failed(_));
        if let Some(slot) = self.panel.clear_slot {
            set(cx, slot, |x| x.vis = if failed && can_apply { Vis::SelfHitTestInvisible } else { Vis::Collapsed });
        }
        if let Some(b) = self.disable_all_button {
            let i = Self::button_interactor(cx, b);
            interactor::set_interactable(cx, i, failed && can_apply);
        }
        let apply = find(cx, "Btn_StartMatch");
        let label_text = if applying { custom_text::MODS_CANCEL } else { custom_text::MODS_APPLY };
        cx.visit::<ButtonMain, _>(apply, |b, cx| b.set_label(cx, label_text));
        let enabled = applying || (can_apply && matches!(view.applied, Applied::Pending | Applied::Failed(_)));
        let wi = Self::button_interactor(cx, apply);
        interactor::set_interactable(cx, wi, enabled);
    }

    fn refresh_panel(&mut self, cx: &mut Cx<'_>, view: &ModsView) {
        let accent = palette_entry(cx, ACCENT);
        let sel = self.selected.and_then(|i| self.rows.get(i).map(|r| (i, &r.data)));
        let count = self.rows.len();
        let applying = matches!(view.applied, Applied::Applying);
        let wrap = PANEL_W - 2.0 * PANEL_PAD - 24.0;

        if let Some(b) = self.toggle_button {
            let lbl = sel.map_or(custom_text::MODS_ENABLE, |(_, r)| {
                if r.on { custom_text::MODS_DISABLE } else { custom_text::MODS_ENABLE }
            });
            cx.visit::<ButtonSecondary, _>(b, |b, cx| b.set_label(cx, lbl));
            interactor::set_interactable(cx, Self::button_interactor(cx, b), sel.is_some() && !applying);
        }
        if let Some(b) = self.up_button {
            let can = sel.is_some_and(|(i, _)| i > 0) && !applying;
            interactor::set_interactable(cx, Self::button_interactor(cx, b), can);
        }
        if let Some(b) = self.down_button {
            let can = sel.is_some_and(|(i, _)| i + 1 < count) && !applying;
            interactor::set_interactable(cx, Self::button_interactor(cx, b), can);
        }

        let Some(detail_box) = self.panel.detail_box else { return };
        for c in cx.view.tree().widget(detail_box).children.clone() {
            MenuView::discard(cx, c);
        }

        let Some((idx, row)) = sel else {
            if let Some(n) = self.panel.header_name {
                set(cx, n, |x| x.text = custom_text::MODS_TITLE.to_string());
            }
            if let Some(m) = self.panel.header_meta {
                set(cx, m, |x| x.text = custom_text::MODS_NONE_PICKED.to_string());
            }
            if !view.folder.is_empty() {
                let h = label(cx, "FolderHeading", TITLE_FACE, HEADING_FONT, accent);
                set(cx, h, |x| {
                    x.text = custom_text::MODS_FOLDER_HEADING.to_string();
                    x.pad = Margin { t: 8.0, b: 6.0, ..Margin::default() };
                });
                add(cx, detail_box, h);
                let p = label(cx, "FolderPath", BODY_FACE, PATH_FONT, CREAM_DIM);
                set(cx, p, |x| {
                    x.text = view.folder.clone();
                    x.wrap_at = wrap;
                });
                add(cx, detail_box, p);
            }
            return;
        };

        if let Some(n) = self.panel.header_name {
            set(cx, n, |x| x.text = row.name.clone());
        }
        if let Some(m) = self.panel.header_meta {
            let state = if row.on { custom_text::MODS_ON } else { custom_text::MODS_OFF };
            set(cx, m, |x| {
                x.text = format!("#{}  \u{00B7}  {state}  \u{00B7}  {}  \u{00B7}  {}", idx + 1, row.file, row.size)
            });
        }

        // Changes section
        let summary = if !row.applied { w::NOT_APPLIED } else { row.changes.as_str() };
        if !summary.is_empty() {
            let h = label(cx, "ChangesHeading", TITLE_FACE, HEADING_FONT, accent);
            set(cx, h, |x| {
                x.text = custom_text::MODS_CHANGES_HEADING.to_string();
                x.pad = Margin { b: 4.0, ..Margin::default() };
            });
            add(cx, detail_box, h);
            let p = label(cx, "ChangesBody", BODY_FACE, DETAIL_FONT, CREAM);
            set(cx, p, |x| {
                x.text = summary.to_string();
                x.wrap_at = wrap;
                x.pad = Margin { b: 14.0, ..Margin::default() };
            });
            add(cx, detail_box, p);
        }

        // Problems / warnings / notes section
        let has_notes = row.refused.is_some()
            || !row.gameplay.is_empty()
            || row.looks
            || !row.failures.is_empty()
            || !row.clashes.is_empty();
        if has_notes {
            let h = label(cx, "ProblemsHeading", TITLE_FACE, HEADING_FONT, accent);
            set(cx, h, |x| {
                x.text = custom_text::MODS_PROBLEMS_HEADING.to_string();
                x.pad = Margin { b: 6.0, ..Margin::default() };
            });
            add(cx, detail_box, h);
            if let Some(why) = &row.refused {
                let p = label(cx, "RefusedLine", BODY_FACE, DETAIL_FONT, BAD_COLOR);
                set(cx, p, |x| {
                    x.text = why.clone();
                    x.wrap_at = wrap;
                    x.pad = Margin { b: 8.0, ..Margin::default() };
                });
                add(cx, detail_box, p);
            }
            if !row.gameplay.is_empty() {
                let p = label(cx, "GameplayWarn", BODY_FACE, DETAIL_FONT, WARN_COLOR);
                set(cx, p, |x| {
                    x.text = w::MOD_GAMEPLAY.to_string();
                    x.wrap_at = wrap;
                    x.pad = Margin { b: 4.0, ..Margin::default() };
                });
                add(cx, detail_box, p);
                for g in &row.gameplay {
                    let line = label(cx, "GameplayPath", BODY_FACE, PATH_FONT, CREAM_DIM);
                    set(cx, line, |x| {
                        x.text = g.clone();
                        x.wrap_at = wrap - 12.0;
                        x.pad = Margin { l: 12.0, b: 2.0, ..Margin::default() };
                    });
                    add(cx, detail_box, line);
                }
            }
            if row.looks {
                let p = label(cx, "LooksNote", BODY_FACE, DETAIL_FONT, CREAM_DIM);
                set(cx, p, |x| {
                    x.text = w::MOD_LOOK_FIELDS.to_string();
                    x.wrap_at = wrap;
                    x.pad = Margin { t: 4.0, b: 8.0, ..Margin::default() };
                });
                add(cx, detail_box, p);
            }
            for f in &row.failures {
                let fp = label(cx, "FailPath", BODY_FACE, PATH_FONT, BAD_COLOR);
                set(cx, fp, |x| {
                    x.text = f.path.clone();
                    x.wrap_at = wrap;
                });
                add(cx, detail_box, fp);
                let fr = label(cx, "FailReason", BODY_FACE, PATH_FONT, BAD_COLOR);
                set(cx, fr, |x| {
                    x.text = format!("{}: {}", f.kind, f.reason);
                    x.wrap_at = wrap - 12.0;
                    x.pad = Margin { l: 12.0, b: 8.0, ..Margin::default() };
                });
                add(cx, detail_box, fr);
            }
            for clash in &row.clashes {
                let c = label(cx, "ClashLine", BODY_FACE, DETAIL_FONT, WARN_COLOR);
                set(cx, c, |x| {
                    x.text = clash.clone();
                    x.wrap_at = wrap;
                    x.pad = Margin { b: 6.0, ..Margin::default() };
                });
                add(cx, detail_box, c);
            }
        }

        // Files section
        let fh = label(cx, "FilesHeading", TITLE_FACE, HEADING_FONT, accent);
        set(cx, fh, |x| {
            x.text = custom_text::MODS_FILES_HEADING.to_string();
            x.pad = Margin { t: 10.0, b: 6.0, ..Margin::default() };
        });
        add(cx, detail_box, fh);
        if !row.applied {
            let p = label(cx, "FilesLater", BODY_FACE, DETAIL_FONT, CREAM_DIM);
            set(cx, p, |x| {
                x.text = w::MOD_FILES_LATER.to_string();
                x.wrap_at = wrap;
            });
            add(cx, detail_box, p);
        } else if row.files.is_empty() {
            let p = label(cx, "FilesNone", BODY_FACE, DETAIL_FONT, CREAM_DIM);
            set(cx, p, |x| {
                x.text = w::MOD_NO_FILES.to_string();
                x.wrap_at = wrap;
            });
            add(cx, detail_box, p);
        } else {
            for (path, part) in &row.files {
                let ignored = row.gameplay.iter().any(|g| g.eq_ignore_ascii_case(path));
                let failed = row.failures.iter().any(|f| f.path.eq_ignore_ascii_case(path));
                let part_lbl = if ignored { w::MOD_IGNORED } else { part.as_str() };
                let color = if failed {
                    BAD_COLOR
                } else if ignored {
                    WARN_COLOR
                } else {
                    CREAM_DIM
                };
                let line = label(cx, "ModFileLine", BODY_FACE, PATH_FONT, color);
                set(cx, line, |x| {
                    x.text = format!("{path}  ({part_lbl})");
                    x.wrap_at = wrap;
                    x.pad = Margin { b: 3.0, ..Margin::default() };
                });
                add(cx, detail_box, line);
            }
        }
        if let Some(ds) = self.panel.detail_scroll {
            crate::menu::scroll::set_scroll_offset(cx.view.tree_mut(), ds, 0.0);
        }
    }

    fn mark(&self, cx: &mut Cx<'_>, i: usize, on: bool) {
        let Some(r) = self.rows.get(i) else { return };
        let active = r.data.on && cx.view.session.mods.view.use_mods;
        let (name, strip, strip_color, shade) = (r.name_text, r.strip, r.strip_color, r.shade);
        set(cx, name, |x| x.color = if active { CREAM } else { CREAM_DIM });
        set(cx, strip, |x| x.brush_color = strip_color);
        mark_card(cx, shade, on);
        self.plain_words(cx, i);
    }

    fn plain_words(&self, cx: &mut Cx<'_>, i: usize) {
        let Some(r) = self.rows.get(i) else { return };
        let (sub, tag, tag_color) = (r.sub_text, r.tag_text, r.tag_color);
        set(cx, sub, |x| x.color = CREAM_DIM);
        set(cx, tag, |x| x.color = tag_color);
    }

    fn pointed(&self, cx: &Cx<'_>, i: usize) -> bool {
        let Some(r) = self.rows.get(i) else { return false };
        let m = &cx.view.manager;
        m.interactor(r.interactor).is_some_and(|s| s.hovered) && (m.input_type[0] == 2 || m.cursor_mode[0])
    }

    fn select(&mut self, cx: &mut Cx<'_>, i: usize) {
        if let Some(old) = self.selected.filter(|&o| o != i) {
            self.mark(cx, old, false);
        }
        let moved = self.selected != Some(i);
        self.selected = Some(i);
        cx.view.session.mods.selected_file = self.rows.get(i).map(|r| r.data.file.clone());
        self.mark(cx, i, true);
        if moved {
            let view = cx.view.session.mods.view.clone();
            self.refresh_panel(cx, &view);
        }
    }

    fn toggle_selected(&mut self, cx: &mut Cx<'_>) {
        if matches!(cx.view.session.mods.view.applied, Applied::Applying) {
            return;
        }
        let Some(file) = self.selected.and_then(|i| self.rows.get(i)).map(|r| r.data.file.clone()) else { return };
        cx.post("ui_menu_confirm");
        cx.view.session.mods.cmds.push(ModCmd::Toggle { file });
    }

    fn move_selected(&mut self, cx: &mut Cx<'_>, delta: isize) {
        if matches!(cx.view.session.mods.view.applied, Applied::Applying) {
            return;
        }
        let Some(i) = self.selected else { return };
        let Some(r) = self.rows.get(i) else { return };
        let next = i.saturating_add_signed(delta);
        if next >= self.rows.len() || next == i {
            return;
        }
        cx.post("ui_menu_confirm");
        cx.view.session.mods.cmds.push(ModCmd::Move { file: r.data.file.clone(), to: next });
    }

    fn panel_button_focused(&self, cx: &Cx<'_>) -> bool {
        let focused = cx.view.manager.get_currently_focused(0);
        let apply = Self::button_interactor(cx, find(cx, "Btn_StartMatch"));
        let mut ids = vec![apply];
        for b in [self.toggle_button, self.up_button, self.down_button, self.disable_all_button].into_iter().flatten() {
            ids.push(Self::button_interactor(cx, b));
        }
        focused.is_some_and(|f| ids.contains(&f))
    }

    pub fn update_context(&mut self, cx: &mut Cx<'_>, ctx: &str) {
        self.base.context = ctx.to_string();
        let mut list = vec![Self::button_interactor(cx, find(cx, "Btn_StartMatch"))];
        list.extend(self.rows.iter().map(|r| r.interactor));
        for b in [
            self.all_mods_button,
            self.add_button,
            self.folder_button,
            self.toggle_button,
            self.up_button,
            self.down_button,
            self.disable_all_button,
        ]
        .into_iter()
        .flatten()
        {
            list.push(Self::button_interactor(cx, b));
        }
        batch_set_context(cx, &list, ctx);
        let social = find(cx, "UI_SocialPanel_CustomGame");
        cx.visit::<SocialPanel, _>(social, |p, cx| p.update_context(cx, ctx));
        let nav = find(cx, "WBP_GlobalNav_CustomGame");
        cx.visit::<GlobalNav, _>(nav, |n, cx| n.update_context_global_nav(cx, ctx, true, false));
        for other in live(cx, "WBP_GlobalNav").into_iter().filter(|&o| o != nav) {
            cx.visit::<GlobalNav, _>(other, |n, _| n.refresh_context_paused = true);
        }
    }
}

impl Modal for ModsBrowser {
    fn pre_show(&mut self, cx: &mut Cx<'_>, id: &str) {
        self.base.pre_show(cx, id);
        let me = cx.w;
        cx.view.manager.on_scroll.add(Handler { owner: me, id: H_SCROLL });
        let s = Self::scroll(cx);
        cx.view.manager.register_scrollbox(s);
        if let Some(ds) = self.panel.detail_scroll {
            cx.view.manager.register_scrollbox(ds);
        }
    }

    fn post_show(&mut self, cx: &mut Cx<'_>, _instructions: &str, _extra_data: &str) {
        self.shown = true;
        let apply = find(cx, "Btn_StartMatch");
        cx.visit::<ButtonMain, _>(apply, |b, cx| b.set_label(cx, custom_text::MODS_APPLY));
        let wb = cx.view.tree().find_in(apply, "SizeBox_0");
        set(cx, wb, |x| x.w_override = PANEL_W - 2.0 * PANEL_PAD);

        // Hide the page's BACK button (nav bar back arrow and cancel dismiss); kept as the ButtonSecondary template.
        let back = find(cx, "CancelCustomGameButton");
        set(cx, back, |x| x.vis = Vis::Collapsed);
        let bi = Self::button_interactor(cx, back);
        interactor::set_interactable(cx, bi, false);

        if self.folder_button.is_none() {
            let r_folder = TOP_BUTTONS_PAD.r;
            let r_add = r_folder + TOP_FOLDER_W + TOP_GAP;
            let r_all = r_add + TOP_ADD_W + TOP_GAP;
            self.folder_button = Some(self.add_top_button(
                cx,
                "buttonOpenModsFolder",
                custom_text::MODS_OPEN_FOLDER,
                TOP_FOLDER_W,
                r_folder,
                H_OPEN_FOLDER,
            ));
            self.add_button =
                Some(self.add_top_button(cx, "buttonAddMod", custom_text::MODS_ADD, TOP_ADD_W, r_add, H_ADD));
            self.all_mods_button =
                Some(self.add_top_button(cx, "buttonAllMods", custom_text::MODS_ALL_ON, TOP_ALL_W, r_all, H_ALL_MODS));
            if let Some(row) = self.panel.mod_buttons {
                let third = (PANEL_W - 2.0 * PANEL_PAD - 2.0 * BUTTON_GAP) / 3.0;
                self.toggle_button = Some(Self::add_panel_button(
                    cx,
                    row,
                    "buttonModToggle",
                    custom_text::MODS_ENABLE,
                    third,
                    true,
                    H_TOGGLE_SEL,
                ));
                self.up_button = Some(Self::add_panel_button(
                    cx,
                    row,
                    "buttonModUp",
                    custom_text::MODS_MOVE_UP,
                    third,
                    false,
                    H_MOVE_UP,
                ));
                self.down_button = Some(Self::add_panel_button(
                    cx,
                    row,
                    "buttonModDown",
                    custom_text::MODS_MOVE_DOWN,
                    third,
                    false,
                    H_MOVE_DOWN,
                ));
            }
            if let Some(slot) = self.panel.clear_slot {
                let full = PANEL_W - 2.0 * PANEL_PAD;
                self.disable_all_button = Some(Self::add_panel_button(
                    cx,
                    slot,
                    "buttonModsDisableAll",
                    custom_text::MODS_DISABLE_ALL,
                    full,
                    true,
                    H_DISABLE_ALL,
                ));
            }
            list_look::header_colors(cx, list_look::MODS_BANNER);
        }

        let guid = cx.view.manager.new_guid();
        self.update_context(cx, &guid);

        let st = &mut cx.view.session.mods;
        st.open = true;
        st.wanted = true;
        // Draw whatever snapshot is already present immediately, then refresh when the app serves `wanted`.
        let view = st.view.clone();
        let progress = st.progress.clone();
        let can_apply = st.can_apply;
        self.drawn = st.version;
        self.draw(cx, &view, &progress, can_apply);
    }

    fn pre_dismiss(&mut self, cx: &mut Cx<'_>) {
        self.base.pre_dismiss(cx);
    }

    fn post_dismiss(&mut self, cx: &mut Cx<'_>) {
        self.shown = false;
        cx.view.session.mods.open = false;
        for n in live(cx, "WBP_GlobalNav") {
            cx.visit::<GlobalNav, _>(n, |n, _| n.refresh_context_paused = false);
        }
        let s = Self::scroll(cx);
        cx.view.manager.unregister_scrollbox(s);
        if let Some(ds) = self.panel.detail_scroll {
            cx.view.manager.unregister_scrollbox(ds);
        }
    }

    fn request_dismiss(&mut self, cx: &mut Cx<'_>, _reason: &str, _from_cancel: bool) {
        let id = self.base.modal_id.clone();
        Manager::dismiss_modal(cx, &id);
    }

    fn get_modal_context(&self) -> String {
        self.base.get_modal_context()
    }
}

impl Controller for ModsBrowser {
    fn on_initialized(&mut self, cx: &mut Cx<'_>) {
        for n in LEFT_OUT {
            if let Some(w) = cx.view.tree().find_opt(cx.w, n) {
                cx.view.tree_mut().remove(w);
            }
        }
        self.header(cx);
        self.build_layout(cx);
        let me = cx.w;
        let apply = find(cx, "Btn_StartMatch");
        cx.visit::<ButtonMain, _>(apply, |b, _| b.on_click.add(Handler { owner: me, id: H_APPLY }));
        let s = Self::scroll(cx);
        let p = cx.view.tree().widget(s).pad;
        set(cx, s, |x| x.pad = Margin { l: p.l - FOCUS_ROOM, r: p.r - FOCUS_ROOM, ..p });
    }

    fn construct(&mut self, cx: &mut Cx<'_>) {
        slot_z_order(cx, &["WBP_GlobalNav_CustomGame", "UI_SocialPanel_CustomGame"], 1);
        let b = find(cx, "SizeBox_242");
        fill_page(cx, b);
    }

    fn tick(&mut self, cx: &mut Cx<'_>, _dt: f64) {
        let b = find(cx, "SizeBox_242");
        fill_page(cx, b);
        self.take_state(cx);
    }

    fn destruct(&mut self, cx: &mut Cx<'_>) {
        self.shown = false;
        cx.view.session.mods.open = false;
        let me = cx.w;
        cx.view.manager.on_scroll.remove(Handler { owner: me, id: H_SCROLL });
    }

    fn handle(&mut self, cx: &mut Cx<'_>, id: u32, arg: &dyn Any) {
        match id {
            H_APPLY => {
                cx.post("ui_menu_confirm");
                if matches!(cx.view.session.mods.view.applied, Applied::Applying) {
                    cx.view.session.mods.cmds.push(ModCmd::Cancel);
                } else {
                    cx.view.session.mods.cmds.push(ModCmd::Apply);
                }
            }
            H_ALL_MODS => {
                cx.post("ui_menu_confirm");
                cx.view.session.mods.cmds.push(ModCmd::ToggleUse);
            }
            H_ADD => {
                cx.post("ui_menu_confirm");
                cx.view.session.mods.cmds.push(ModCmd::Add);
            }
            H_OPEN_FOLDER => {
                let select = self.selected.and_then(|i| self.rows.get(i)).map(|r| r.data.file.clone());
                cx.view.session.mods.cmds.push(ModCmd::OpenFolder { select });
            }
            H_TOGGLE_SEL => self.toggle_selected(cx),
            H_MOVE_UP => self.move_selected(cx, -1),
            H_MOVE_DOWN => self.move_selected(cx, 1),
            H_DISABLE_ALL => {
                cx.post("ui_menu_confirm");
                cx.view.session.mods.cmds.push(ModCmd::DisableAllAndApply);
            }
            id if (H_ROW_FOCUS..H_ROW_FOCUS + ROW_IDS).contains(&id) => {
                let i = (id - H_ROW_FOCUS) as usize;
                if self.selected.is_some() && self.pointed(cx, i) {
                    self.mark(cx, i, self.selected == Some(i));
                } else {
                    self.select(cx, i);
                }
            }
            id if (H_ROW_UNFOCUS..H_ROW_UNFOCUS + ROW_IDS).contains(&id) => {
                let i = (id - H_ROW_UNFOCUS) as usize;
                self.mark(cx, i, self.selected == Some(i));
                self.plain_words(cx, i);
            }
            id if (H_ROW_CLICK..H_ROW_CLICK + ROW_IDS).contains(&id) => {
                let i = (id - H_ROW_CLICK) as usize;
                if self.selected == Some(i) {
                    self.toggle_selected(cx);
                } else {
                    self.select(cx, i);
                }
            }
            H_SCROLL => {
                let Some((p, _, amount)) = arg.downcast_ref::<(i32, i32, f64)>() else { return };
                if cx.view.manager.get_current_context(*p) != self.base.context {
                    return;
                }
                let target = if self.panel_button_focused(cx) {
                    self.panel.detail_scroll.unwrap_or_else(|| Self::scroll(cx))
                } else {
                    Self::scroll(cx)
                };
                crate::menu::scroll::scroll_list(cx.view.tree_mut(), target, *amount);
            }
            _ => {}
        }
    }

    fn as_modal(&mut self) -> Option<&mut dyn Modal> {
        Some(self)
    }
}

/// Opens the in-game Mods screen (the home screen's MODS button, and the main menu right after a mod hot-reload).
pub fn open(cx: &mut Cx<'_>) {
    if cx.view.manager.get_modal(MODAL_ID).is_none() {
        Manager::show_modal(cx, CLASS, MODAL_ID, "", "");
    }
}

#[cfg(test)]
mod tests {
    use mvs_pak::mods::ModFailure;

    use super::*;

    #[test]
    fn set_state_bumps_version_only_on_change() {
        let mut st = ModsState { wanted: true, ..ModsState::default() };
        st.set_state(ModsView::default(), String::new(), true);
        assert_eq!((st.version, st.wanted), (0, false));
        st.set_state(ModsView { use_mods: true, ..ModsView::default() }, String::new(), true);
        assert_eq!(st.version, 1);
        st.set_state(ModsView { use_mods: true, ..ModsView::default() }, "Building textures 1 / 4".into(), true);
        assert_eq!(st.version, 2);
        st.set_state(ModsView { use_mods: true, ..ModsView::default() }, "Building textures 1 / 4".into(), true);
        assert_eq!(st.version, 2);
    }

    #[test]
    fn row_marks_orders_errors_before_warnings() {
        let r = ModRow {
            refused: Some(w::MOD_2024.into()),
            gameplay: vec!["/Game/A".into()],
            failures: vec![ModFailure { path: "/Game/B".into(), kind: "texture".into(), reason: "bad".into() }],
            clashes: vec!["B wins over A: textures".into()],
            ..ModRow::default()
        };
        let marks = row_marks(&r);
        assert_eq!(marks.len(), 4);
        assert_eq!(marks[0].0, Tone::Bad);
        assert_eq!(marks[1].0, Tone::Bad);
        assert_eq!(marks[2].0, Tone::Warn);
        assert_eq!(marks[3].0, Tone::Warn);
    }

    #[test]
    fn footer_status_reflects_progress_and_missing_beta() {
        let v = ModsView { applied: Applied::Applying, ..ModsView::default() };
        let (t, line) = footer_status(&v, "Building textures 3 / 10", true);
        assert_eq!(t, Tone::Plain);
        assert!(line.contains("Building textures 3 / 10"));

        let (t, line) = footer_status(&ModsView::default(), "", false);
        assert_eq!(t, Tone::Warn);
        assert_eq!(line, custom_text::MODS_NO_BETA);
    }
}
