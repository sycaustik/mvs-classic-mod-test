//! (the port's own) The look the list screens of the port's own share, Replays and Custom Games, both drawn on the
//! lobby screen's page (WBP_CustomGame): the header with its accent strip (a count after the title on Replays), and rows on a
//! card of the map's picture under a shade, leaning as the focus frame does. The parts are plain widgets of the menu
//! bundle's kinds, its brushes and faces.

use serde_json::json;

use super::controller::Cx;
use super::view::MenuView;
use super::widgets::common::palette_entry;
use super::widgets::controls::{find, quad_color, wd};
use crate::bundle::Rgba;
use crate::slate::{HAlign, Margin, Stretch, StretchDir, VAlign, Vis, Widget, WidgetId};

pub const TITLE_FACE: &str = "NormsCond-ExtraBoldItalic";
pub const BODY_FACE: &str = "NormsCond-Medium";
pub const STATUS_FACE: &str = "Display 1";
pub const CREAM: Rgba = [0.89627, 0.973446, 0.871367, 1.0];
pub const CREAM_DIM: Rgba = [0.89627, 0.973446, 0.871367, 0.7];
/// The row's lean (degrees, the top to the right), the focus frame's (UI_FocusedCommon's Wobbler draws its outline
/// leaning about this much): the card and its strip lean with it, the words and pictures on it stand upright.
pub const ROW_SLANT: f64 = 6.0;
/// The focused card's edge: a cream band this thick around the card, leaning with it. It stands in for the entry's
/// focus frame (UI_FocusedCommon, kept but not drawn), whose outline does not lean with the card: short on the left,
/// over the card's foot, and wide on the right.
const EDGE: f64 = 8.0;
/// A row's shade over its map's picture, and a row with no picture's own colour.
pub const SHADE: Rgba = [0.004, 0.006, 0.02, 0.62];
/// The selected (or focused) row's shade: lighter, its map picture brighter.
pub const SHADE_SELECTED: Rgba = [0.004, 0.006, 0.02, 0.4];
pub const NO_PICTURE: Rgba = [0.03, 0.045, 0.09, 1.0];
/// The palette entry of the screens' accent (UI-Interactive1: the buttons' outline teal).
pub const ACCENT: u8 = 7;
/// A header banner's colour and its big title's, tinted toward it.
pub type Banner = (Rgba, Rgba);
/// The Replays header: a deep teal in place of the lobby's blue.
pub const TEAL_BANNER: Banner = ([0.008, 0.05, 0.062, 1.0], [0.016, 0.1, 0.115, 1.0]);
/// The Custom Games header: a navy blue under the top buttons' teal outlines.
pub const NAVY_BANNER: Banner = ([0.02, 0.05, 0.16, 1.0], [0.04, 0.085, 0.24, 1.0]);
/// The Mods header: a deep indigo distinct from Replays and Custom Games.
pub const MODS_BANNER: Banner = ([0.036, 0.02, 0.11, 1.0], [0.072, 0.04, 0.185, 1.0]);
/// The header's strip (WBP_MenuHeader's own, shown): its thickness.
const STRIP_THICK: f64 = 14.0;
/// The header's count: its size and its gap after the title.
const COUNT_FONT: f64 = 34.0;
const COUNT_GAP: f64 = 40.0;

/// A plain widget of `kind`, in no parent yet.
pub fn plain(cx: &mut Cx<'_>, kind: &str, name: &str) -> WidgetId {
    let b = cx.view.bundle.clone();
    let w = cx.view.tree_mut().create_plain(&b, kind, name);
    wd(cx, w).vis = Vis::HitTestInvisible;
    w
}

/// A TextBlock in `face` at `size`.
pub fn label(cx: &mut Cx<'_>, name: &str, face: &str, size: f64, color: Rgba) -> WidgetId {
    let w = plain(cx, "TextBlock", name);
    let x = wd(cx, w);
    x.typeface = Some(face.to_string());
    x.font_size = size;
    x.color = color;
    w
}

/// A ScaleBox that shrinks `text` to its width when the words are longer (never grows it), the words at its left.
/// The caller puts the box where the text goes; the text is already in it.
pub fn fit(cx: &mut Cx<'_>, text: WidgetId) -> WidgetId {
    let sb = plain(cx, "ScaleBox", "Fit");
    set(cx, sb, |x| {
        x.stretch = Stretch::ScaleToFitX;
        x.stretch_dir = StretchDir::DownOnly;
        x.h_align = HAlign::Fill;
    });
    add(cx, sb, text);
    set(cx, text, |x| {
        x.h_align = HAlign::Left;
        x.v_align = VAlign::Center;
    });
    sb
}

/// A Border of one colour (a solid brush).
pub fn block(cx: &mut Cx<'_>, name: &str, color: Rgba) -> WidgetId {
    let w = plain(cx, "Border", name);
    let x = wd(cx, w);
    x.solid = true;
    x.tex = None;
    x.box_margin = None;
    x.brush_color = color;
    w
}

/// A SizeBox of `w` x `h` (NaN: no override on that side).
pub fn sized(cx: &mut Cx<'_>, name: &str, w: f64, h: f64) -> WidgetId {
    let b = plain(cx, "SizeBox", name);
    let x = wd(cx, b);
    x.w_override = w;
    x.h_override = h;
    b
}

/// A picture that covers its box, cropped: an Image in a ScaleBox that fills (its parent clips). Its box asks for no
/// room (1 x 1): the parent's other children size it, the picture fills what they make.
pub fn cover_picture(cx: &mut Cx<'_>, name: &str) -> (WidgetId, WidgetId) {
    let room = sized(cx, name, 1.0, 1.0);
    let sb = plain(cx, "ScaleBox", "PictureScale");
    add(cx, room, sb);
    {
        let x = wd(cx, sb);
        x.stretch = Stretch::ScaleToFill;
        x.h_align = HAlign::Fill;
        x.v_align = VAlign::Fill;
    }
    let img = plain(cx, "Image", "Picture");
    {
        let x = wd(cx, img);
        x.brush_w = 1600.0;
        x.brush_h = 900.0;
        x.color = [1.0; 4];
        x.brush_tint = [1.0; 4];
        x.h_align = HAlign::Center;
        x.v_align = VAlign::Center;
    }
    add(cx, sb, img);
    (room, img)
}

/// A row's card in its entry's `frame` (UI_MatchHistoryEntry's Overlay_1), after the focus frame so the frame shows
/// as an edge around it: the map's picture `tex` cropped to the row (None: the card's own colour), a shade over it.
/// Returns the card (to lean) and the shade (`mark_card`).
pub fn row_card(cx: &mut Cx<'_>, frame: WidgetId, name: &str, tex: Option<String>) -> (WidgetId, WidgetId) {
    let focus = cx.view.tree().find_in(frame, "UI_FocusedCommon");
    set(cx, focus, |x| x.opacity = 0.0);
    let edge = block(cx, "CardEdge", CREAM);
    set(cx, edge, |x| {
        x.pad = Margin { l: -EDGE, t: -EDGE, r: -EDGE, b: -EDGE };
        x.transform.shear = [-ROW_SLANT, 0.0];
        x.vis = Vis::Hidden;
    });
    MenuView::add_child(cx, frame, edge, Some(1));
    let card = plain(cx, "Overlay", name);
    set(cx, card, |x| {
        x.clip = true;
        x.pad = Margin::default();
    });
    MenuView::add_child(cx, frame, card, Some(2));
    let back = block(cx, "CardBack", NO_PICTURE);
    add(cx, card, back);
    if let Some(tex) = tex {
        cx.view.load_texture(&tex);
        let (sb, img) = cover_picture(cx, "CardPicture");
        set(cx, img, |x| x.tex = Some(tex));
        add(cx, card, sb);
    }
    let shade = block(cx, "CardShade", SHADE);
    add(cx, card, shade);
    (card, shade)
}

/// The card's shade, lighter while its row is selected, and its edge shown.
pub fn mark_card(cx: &mut Cx<'_>, shade: WidgetId, on: bool) {
    set(cx, shade, |x| x.brush_color = if on { SHADE_SELECTED } else { SHADE });
    let tree = cx.view.tree();
    if let Some(frame) = tree.widget(shade).parent.and_then(|card| tree.widget(card).parent) {
        let edge = tree.find_in(frame, "CardEdge");
        set(cx, edge, |x| x.vis = if on { Vis::HitTestInvisible } else { Vis::Hidden });
    }
}

/// The row's lean: `lean` (the card, the row's box) leans with the focus frame, `upright` (what stands on it) leans
/// back.
pub fn lean_row(cx: &mut Cx<'_>, lean: &[WidgetId], upright: &[WidgetId]) {
    for &w in lean {
        set(cx, w, |x| x.transform.shear = [-ROW_SLANT, 0.0]);
    }
    for &w in upright {
        set(cx, w, |x| x.transform.shear = [ROW_SLANT, 0.0]);
    }
}

/// The page's header: `title` and WBP_MenuHeader's strip shown. Its colours are `header_colors`'s, once the header
/// has been constructed.
pub fn header(cx: &mut Cx<'_>, title: &str) {
    let header = find(cx, "WBP_MenuHeader");
    let t = json!({ "CultureInvariantString": title });
    let tree = cx.view.tree_mut();
    tree.set_prop(header, "PageTitle", t.clone());
    tree.set_prop(header, "BackgroundTitle", t);
    tree.set_prop(header, "ShowStrip", json!(true));
    tree.set_prop(header, "StripWidth", json!(STRIP_THICK));
    tree.set_prop(header, "Strip_LeftSidePosition", json!(0.36));
    tree.set_prop(header, "Strip_RightSidePosition", json!(0.18));
}

/// The header's banner `more` taller than WBP_MenuHeader's HeaderHeight (its PreConstruct sizes the banner by it).
pub fn header_taller(cx: &mut Cx<'_>, more: f64) {
    let header = find(cx, "WBP_MenuHeader");
    let h = cx.view.tree().props(header).get("HeaderHeight").and_then(serde_json::Value::as_f64).unwrap_or(0.0);
    cx.view.tree_mut().set_prop(header, "HeaderHeight", json!(h + more));
}

/// A count after the header's title (returned, empty) in the accent.
pub fn header_count(cx: &mut Cx<'_>, count_name: &str) -> WidgetId {
    let header = find(cx, "WBP_MenuHeader");
    let row = cx.view.tree().find_in(header, "CollectionHomeHeader");
    let accent = palette_entry(cx, ACCENT);
    let count = label(cx, count_name, TITLE_FACE, COUNT_FONT, accent);
    set(cx, count, |x| {
        x.v_align = VAlign::Center;
        x.pad = Margin { l: COUNT_GAP, t: 8.0, r: 0.0, b: 0.0 };
        x.letter_spacing = -20.0;
    });
    add(cx, row, count);
    count
}

/// The header's colours: its strip in the accent (the quads' colour, after their own PreConstruct), the banner and
/// its big title `banner`'s.
pub fn header_colors(cx: &mut Cx<'_>, banner: Banner) {
    let accent = palette_entry(cx, ACCENT);
    let header = find(cx, "WBP_MenuHeader");
    for n in ["StripQuadLeft", "StripQuadRight"] {
        let q = cx.view.tree().find_in(header, n);
        quad_color(cx, q, accent);
    }
    let bg = cx.view.tree().find_in(header, "HeaderBGColor");
    set(cx, bg, |x| x.color = banner.0);
    let title = cx.view.tree().find_in(header, "txt_BackgroundTitle");
    set(cx, title, |x| x.color = banner.1);
}

pub fn add(cx: &mut Cx<'_>, parent: WidgetId, child: WidgetId) {
    MenuView::add_child(cx, parent, child, None);
}

pub fn set(cx: &mut Cx<'_>, w: WidgetId, f: impl FnOnce(&mut Widget)) {
    f(wd(cx, w));
}
