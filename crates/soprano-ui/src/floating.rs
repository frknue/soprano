//! What floats over a view at a point: the small pill offered beside a selection ("Quote",
//! "Comment").

use gpui::{
    Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels, Point, SharedString,
    Stateful, Styled, anchored, deferred, div, px,
};

use crate::fonts::UI_FONT_FAMILY;
use crate::fonts::size;
use crate::icons::{IconName, icon};
use crate::theme::SopranoTheme;

/// Draws `content` over everything else with its top left at `position` (window coordinates),
/// moved inside the window where it would leave it.
pub fn floating(position: Point<Pixels>, content: impl IntoElement) -> impl IntoElement {
    deferred(anchored().position(position).snap_to_window_with_margin(px(8.)).child(content)).with_priority(1)
}

/// Where a pill for a selection that ended at `pointer` goes: above and right of it, clear of
/// the line the pointer is on.
pub fn beside_pointer(pointer: Point<Pixels>, scale: f32, theme: &SopranoTheme) -> Point<Pixels> {
    gpui::point(pointer.x + theme.z(8.0 * scale), pointer.y - theme.z(38.0 * scale))
}

/// A floating pill with an icon and a label. It takes the presses on it, so the selection
/// beneath stays. `scale` multiplies its lengths on top of the window zoom (a chat passes its
/// chat zoom factor).
pub fn floating_pill(
    id: impl Into<ElementId>,
    glyph: IconName,
    label: impl Into<SharedString>,
    scale: f32,
    theme: &SopranoTheme,
) -> Stateful<Div> {
    let z = |designed: f32| theme.z(designed * scale);
    let hover = theme.raised;
    div()
        .id(id)
        .occlude()
        .flex()
        .items_center()
        .gap(z(6.0))
        .h(z(28.0))
        .pl(z(9.0))
        .pr(z(11.0))
        .rounded(z(8.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.popover)
        .shadow_md()
        .hover(move |pill| pill.bg(hover))
        .font_family(UI_FONT_FAMILY)
        .text_size(z(size::SMALL))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme.foreground)
        .whitespace_nowrap()
        .child(icon(glyph).size(13.0 * scale).color(theme.muted))
        .child(label.into())
}
