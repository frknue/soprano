//! Styled, selectable text with clickable links: GPUI's `StyledText` with highlight runs and
//! font overrides, taking part in the window's text selection (gpui-base `TextSelection`:
//! drag across any number of these and ⌘C copies the lot in reading order), and handing a
//! clicked link's destination to its owner.
//!
//! Selection needs the window's selection layer, which gpui-component's `Root` mounts.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, BorderStyle, Bounds, Corners, CursorStyle, DispatchPhase, Edges, Element, ElementId,
    GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId, InteractiveText,
    IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels,
    Point, SharedString, StyledText, TextLayout, TransformationMatrix, UnderlineStyle, Window, px, size,
    transparent_black,
};
use gpui_base::{TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};

use soprano_ui::SopranoTheme;
/// Receives a clicked link's destination, as the document wrote it.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// A press that moved further than this is a drag (a selection), not a click.
const CLICK_SLOP: f32 = 4.0;

/// An inline monochrome SVG drawn inside the reserved horizontal space of `range` in the text
/// (e.g. a slash-command/skill icon right before its label).
#[derive(Clone, Debug, PartialEq)]
pub struct InlineIcon {
    /// Byte range in `text` reserving the icon's horizontal room (and trailing gap).
    pub range: Range<usize>,
    /// Asset path served by `SopranoAssets` (e.g. `IconName::Box.path()`).
    pub path: SharedString,
    /// Tint color of the icon.
    pub color: Hsla,
}

/// Text laid out with the inherited text style (font, size, line height, color) and
/// `highlights` on top. Give each instance a stable `id`.
pub struct RichText {
    id: ElementId,
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    font_overrides: Vec<(Range<usize>, SharedString)>,
    links: Rc<Vec<(Range<usize>, SharedString)>>,
    /// A tooltip per link (its Markdown `title`), parallel to `links`.
    link_titles: Rc<Vec<Option<SharedString>>>,
    on_link: Option<LinkHandler>,
    underline_hovered_link: bool,
    document_order: u64,
    selection_color: Option<Hsla>,
    /// Ranges drawn on a rounded chip (inline code), and the chip's color.
    chips: Vec<Range<usize>>,
    chip_color: Option<Hsla>,
    /// Monochrome SVG icons painted inside reserved placeholder spans.
    inline_icons: Vec<InlineIcon>,
    inner: Option<Inner>,
}

/// The laid-out text: plain, or with tooltips over its titled links (GPUI's
/// `InteractiveText` shows a tooltip per character range).
enum Inner {
    Plain(StyledText),
    Titled(Box<InteractiveText>, TextLayout, Option<Hitbox>),
}

impl Inner {
    fn layout(&self) -> TextLayout {
        match self {
            Self::Plain(styled) => styled.layout().clone(),
            Self::Titled(_, layout, _) => layout.clone(),
        }
    }
}

impl RichText {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            highlights: Vec::new(),
            font_overrides: Vec::new(),
            links: Rc::new(Vec::new()),
            link_titles: Rc::new(Vec::new()),
            on_link: None,
            underline_hovered_link: false,
            document_order: 0,
            selection_color: None,
            chips: Vec::new(),
            chip_color: None,
            inline_icons: Vec::new(),
            inner: None,
        }
    }

    /// Styled ranges: sorted, non-overlapping, on character boundaries.
    pub fn highlights(mut self, highlights: Vec<(Range<usize>, HighlightStyle)>) -> Self {
        self.highlights = highlights;
        self
    }

    /// Ranges set in another font family (inline code): sorted, non-overlapping.
    pub fn font_overrides(mut self, overrides: Vec<(Range<usize>, SharedString)>) -> Self {
        self.font_overrides = overrides;
        self
    }

    /// Clickable ranges and their destinations; a click inside one calls `handler`.
    pub fn links(mut self, links: Vec<(Range<usize>, SharedString)>, handler: LinkHandler) -> Self {
        self.links = Rc::new(links);
        self.on_link = Some(handler);
        self
    }

    /// A tooltip for each link (in `links` order; `None` for none), shown while the pointer
    /// rests on it.
    pub fn link_titles(mut self, titles: Vec<Option<SharedString>>) -> Self {
        self.link_titles = Rc::new(titles);
        self
    }

    /// Underlines the link under the pointer (the reader's `a:hover`).
    pub fn underline_hovered_link(mut self, underline: bool) -> Self {
        self.underline_hovered_link = underline;
        self
    }

    /// Reading order among the other texts of the same document, for copying a selection.
    pub fn document_order(mut self, order: u64) -> Self {
        self.document_order = order;
        self
    }

    pub fn selection_color(mut self, color: Hsla) -> Self {
        self.selection_color = Some(color);
        self
    }

    /// Draws each of `ranges` on a rounded `color` chip, one per visual line it spans: the
    /// glyphs' height plus 12 %, so chips on adjacent lines keep a gap (Swift's inline code).
    pub fn chips(mut self, ranges: Vec<Range<usize>>, color: Hsla) -> Self {
        self.chips = ranges;
        self.chip_color = Some(color);
        self
    }

    /// Paints monochrome SVG icons inside reserved placeholder ranges of the text.
    pub fn inline_icons(mut self, icons: Vec<InlineIcon>) -> Self {
        self.inline_icons = icons;
        self
    }

    fn link_at(
        links: &[(Range<usize>, SharedString)],
        layout: &TextLayout,
        position: Point<Pixels>,
    ) -> Option<usize> {
        let index = layout.index_for_position(position).ok()?;
        links.iter().position(|(range, _)| range.contains(&index))
    }
}

/// `highlights` with `range` underlined in `color`, still sorted and non-overlapping.
pub fn underline_range(
    highlights: &[(Range<usize>, HighlightStyle)],
    range: Range<usize>,
    color: Option<Hsla>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let underline = UnderlineStyle { thickness: px(1.0), color, wavy: false };
    overlay_range(highlights, range, |style| HighlightStyle { underline: Some(underline), ..style })
}

/// `highlights` with `apply` run on the style of every part of `range` (unstyled parts start
/// from the default style), still sorted and non-overlapping.
pub fn overlay_range(
    highlights: &[(Range<usize>, HighlightStyle)],
    range: Range<usize>,
    apply: impl Fn(HighlightStyle) -> HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    overlay_ranges(highlights, &[range], apply)
}

/// Linear-pass merge of sorted, non-overlapping `highlights` and sorted, non-overlapping
/// overlay `ranges`, applying `apply` wherever an overlay range covers a segment.
pub fn overlay_ranges(
    highlights: &[(Range<usize>, HighlightStyle)],
    ranges: &[Range<usize>],
    apply: impl Fn(HighlightStyle) -> HighlightStyle,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if ranges.is_empty() {
        return highlights.to_vec();
    }
    let mut result = Vec::with_capacity(highlights.len() + ranges.len() * 2);
    let (mut hi, mut ri) = (0usize, 0usize);
    let mut pos = 0usize;

    loop {
        while hi < highlights.len() && highlights[hi].0.end <= pos {
            hi += 1;
        }
        while ri < ranges.len() && ranges[ri].end <= pos {
            ri += 1;
        }
        let h = highlights.get(hi);
        let r = ranges.get(ri);
        let next_start = match (h, r) {
            (Some((hs, _)), Some(rs)) => hs.start.min(rs.start),
            (Some((hs, _)), None) => hs.start,
            (None, Some(rs)) => rs.start,
            (None, None) => break,
        };
        if pos < next_start {
            pos = next_start;
        }
        let in_h = h.filter(|(hs, _)| hs.start <= pos && pos < hs.end);
        let in_r = r.filter(|rs| rs.start <= pos && pos < rs.end);
        let mut next_end = usize::MAX;
        if let Some((hs, _)) = in_h {
            next_end = next_end.min(hs.end);
        } else if let Some((hs, _)) = h {
            next_end = next_end.min(hs.start);
        }
        if let Some(rs) = in_r {
            next_end = next_end.min(rs.end);
        } else if let Some(rs) = r {
            next_end = next_end.min(rs.start);
        }
        if next_end == usize::MAX || next_end <= pos {
            break;
        }
        match (in_h, in_r) {
            (Some((_, style)), Some(_)) => result.push((pos..next_end, apply(*style))),
            (None, Some(_)) => result.push((pos..next_end, apply(HighlightStyle::default()))),
            (Some((_, style)), None) => result.push((pos..next_end, *style)),
            (None, None) => {}
        }
        pos = next_end;
    }
    result
}

/// The link pressed (its index and where), until the button comes up.
type Press = Rc<Cell<Option<(usize, Point<Pixels>)>>>;

struct RichTextState {
    handle: TextSelectionHandle,
    press: Press,
    hovered: Rc<Cell<Option<usize>>>,
}

pub struct RichTextLayout {
    handle: TextSelectionHandle,
    press: Press,
    hovered: Rc<Cell<Option<usize>>>,
}

impl IntoElement for RichText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for RichText {
    type RequestLayoutState = RichTextLayout;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let global_id = global_id.expect("RichText has an element id");
        let text = self.text.clone();
        let layout = window.with_element_state(global_id, |state: Option<RichTextState>, _| {
            let state = state.unwrap_or_else(|| RichTextState {
                handle: TextSelectionHandle::new(text.to_string(), cx),
                press: Rc::default(),
                hovered: Rc::default(),
            });
            let layout = RichTextLayout {
                handle: state.handle.clone(),
                press: state.press.clone(),
                hovered: state.hovered.clone(),
            };
            (layout, state)
        });
        layout.handle.set_fallback_copy_text(self.text.to_string(), cx);

        let mut highlights = std::mem::take(&mut self.highlights);
        if self.underline_hovered_link
            && let Some(range) =
                layout.hovered.get().and_then(|index| self.links.get(index)).map(|(r, _)| r.clone())
        {
            highlights = underline_range(&highlights, range, None);
        }
        let mut styled = StyledText::new(self.text.clone());
        if !highlights.is_empty() {
            styled = styled.with_highlights(highlights);
        }
        if !self.font_overrides.is_empty() {
            styled = styled.with_font_family_overrides(std::mem::take(&mut self.font_overrides));
        }
        let titled = self.link_titles.iter().any(Option::is_some);
        let (layout_id, inner) = if titled {
            let text_layout = styled.layout().clone();
            let (links, titles) = (self.links.clone(), self.link_titles.clone());
            let mut interactive =
                InteractiveText::new(self.id.clone(), styled).tooltip(move |index, window, cx| {
                    let link = links.iter().position(|(range, _)| range.contains(&index))?;
                    let title = titles.get(link).cloned().flatten()?;
                    Some(soprano_ui::tooltip(title)(window, cx))
                });
            let (layout_id, ()) = interactive.request_layout(Some(global_id), inspector_id, window, cx);
            (layout_id, Inner::Titled(Box::new(interactive), text_layout, None))
        } else {
            let (layout_id, ()) = styled.request_layout(None, inspector_id, window, cx);
            (layout_id, Inner::Plain(styled))
        };
        self.inner = Some(inner);
        (layout_id, layout)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        match self.inner.as_mut() {
            Some(Inner::Plain(styled)) => styled.prepaint(None, inspector_id, bounds, &mut (), window, cx),
            Some(Inner::Titled(interactive, _, hitbox)) => {
                *hitbox = Some(interactive.prepaint(global_id, inspector_id, bounds, &mut (), window, cx));
            }
            None => {}
        }
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_document_order(self.document_order)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&state.handle, window, cx);
        state.handle.register(registration, window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(inner) = self.inner.take() else { return };
        let layout = inner.layout();
        let projection = state.handle.update_runs(
            &[TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                .with_document_order(self.document_order)],
            cx,
        );
        if let Some(color) = self.chip_color {
            for range in &self.chips {
                paint_chips(&layout, &self.text, range.clone(), color, window);
            }
        }
        let fallback = || cx.try_global::<SopranoTheme>().map(|theme| theme.selection);
        if let Some(color) = self.selection_color.or_else(fallback) {
            for range in projection.ranges().iter().flatten().cloned() {
                paint_selection(&layout, range, color, window);
            }
        }
        match inner {
            Inner::Plain(mut styled) => {
                styled.paint(None, inspector_id, bounds, &mut (), &mut (), window, cx)
            }
            Inner::Titled(mut interactive, _, Some(mut text_hitbox)) => {
                interactive.paint(global_id, inspector_id, bounds, &mut (), &mut text_hitbox, window, cx)
            }
            Inner::Titled(_, _, None) => {}
        }
        if !self.inline_icons.is_empty() {
            paint_inline_icons(&layout, &self.inline_icons, window, cx);
        }

        let Some(handler) = self.on_link.clone() else { return };
        if self.links.is_empty() {
            return;
        }
        let links = self.links.clone();
        if hitbox.is_hovered(window) && Self::link_at(&links, &layout, window.mouse_position()).is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        window.on_mouse_event({
            let (links, layout, hitbox, press) =
                (links.clone(), layout.clone(), hitbox.clone(), state.press.clone());
            move |event: &MouseDownEvent, phase, window, _| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let link = hitbox
                    .is_hovered(window)
                    .then(|| Self::link_at(&links, &layout, event.position))
                    .flatten();
                press.set(link.map(|link| (link, event.position)));
            }
        });
        window.on_mouse_event({
            let (links, layout, hitbox, press) =
                (links.clone(), layout.clone(), hitbox.clone(), state.press.clone());
            move |event: &MouseUpEvent, phase, window, cx| {
                if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                    return;
                }
                let Some((link, at)) = press.take() else { return };
                let moved = (event.position.x - at.x).abs().max((event.position.y - at.y).abs());
                if hitbox.is_hovered(window)
                    && moved <= px(CLICK_SLOP)
                    && Self::link_at(&links, &layout, event.position) == Some(link)
                {
                    let destination = links[link].1.clone();
                    handler(&destination, window, cx);
                }
            }
        });
        window.on_mouse_event({
            let (hitbox, hovered) = (hitbox.clone(), state.hovered.clone());
            let underline = self.underline_hovered_link;
            move |event: &MouseMoveEvent, phase, window, _| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let current = hitbox
                    .is_hovered(window)
                    .then(|| Self::link_at(&links, &layout, event.position))
                    .flatten();
                if current != hovered.get() {
                    hovered.set(current);
                    if underline {
                        window.refresh();
                    }
                }
            }
        });
    }
}

/// Paints each inline monochrome SVG vertically centered in the reserved space of its range.
fn paint_inline_icons(layout: &TextLayout, icons: &[InlineIcon], window: &mut Window, cx: &App) {
    let line_left = layout.bounds().left();
    let line_height = layout.line_height();
    for icon in icons {
        let Some(start) = layout.position_for_index(icon.range.start) else { continue };
        let Some(end) = layout.position_for_index(icon.range.end) else { continue };
        let (left, right, top) =
            if end.y > start.y { (line_left, end.x, end.y) } else { (start.x, end.x, start.y) };
        let available = (right - left).max(px(0.0));
        if available <= px(0.0) {
            continue;
        }
        let Some(line) = layout
            .line_layout_for_index(icon.range.end)
            .or_else(|| layout.line_layout_for_index(icon.range.start))
        else {
            continue;
        };
        let side = line.font_size().min(available);
        let y = top + (line_height - side) / 2.0;
        let bounds = Bounds::new(Point::new(left, y), size(side, side));
        let _ =
            window.paint_svg(bounds, icon.path.clone(), None, TransformationMatrix::unit(), icon.color, cx);
    }
}

/// The chips behind `range` of `layout`, one per visual line, under the text.
fn paint_chips(layout: &TextLayout, text: &str, range: Range<usize>, color: Hsla, window: &mut Window) {
    let Some(line) = layout.line_layout_for_index(range.start) else { return };
    let font_size = line.font_size();
    let glyph_height = line.ascent() + line.descent().abs();
    let left = layout.bounds().left();
    let line_height = layout.line_height();
    let radius = font_size * (4.0 / 14.0);
    for segment in chip_segments(text, range, left, |index| layout.position_for_index(index)) {
        window.paint_quad(PaintQuad {
            bounds: chip_bounds(segment, line_height, glyph_height, font_size * (3.0 / 14.0)),
            background: color.into(),
            corner_radii: Corners::all(radius),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::default(),
        });
    }
}

/// The part of `range` on each visual line, as `(left, right, line top)`. `position` gives a
/// character boundary's place; at a wrap it reports the end of the earlier line, so a
/// character whose end lies on a lower line starts that line (at `line_left`).
fn chip_segments(
    text: &str,
    range: Range<usize>,
    line_left: Pixels,
    position: impl Fn(usize) -> Option<Point<Pixels>>,
) -> Vec<(Pixels, Pixels, Pixels)> {
    let mut segments: Vec<(Pixels, Pixels, Pixels)> = Vec::new();
    let Some(slice) = text.get(range.clone()) else { return segments };
    for (offset, ch) in slice.char_indices() {
        if ch == '\n' {
            continue;
        }
        let start = range.start + offset;
        let (Some(a), Some(b)) = (position(start), position(start + ch.len_utf8())) else { continue };
        let (left, top) = if b.y > a.y { (line_left, b.y) } else { (a.x, a.y) };
        match segments.last_mut() {
            Some(segment) if segment.2 == top => segment.1 = b.x,
            _ => segments.push((left, b.x, top)),
        }
    }
    segments
}

/// A chip around one segment: `glyph_height` plus 12 % centered on its line (at most the line
/// less 3 px, so adjacent lines' chips never touch), widened by `pad` either side.
fn chip_bounds(
    (left, right, top): (Pixels, Pixels, Pixels),
    line_height: Pixels,
    glyph_height: Pixels,
    pad: Pixels,
) -> Bounds<Pixels> {
    let height = (glyph_height * 1.12).min(line_height - px(3.0)).max(px(0.0));
    let y = top + (line_height - height) / 2.0;
    Bounds::from_corners(Point::new(left - pad, y), Point::new(right + pad, y + height))
}

/// The selection behind `range` of `layout`: line by line, from the start to the end edge.
fn paint_selection(layout: &TextLayout, range: Range<usize>, color: Hsla, window: &mut Window) {
    let (Some(start), Some(end)) =
        (layout.position_for_index(range.start), layout.position_for_index(range.end))
    else {
        return;
    };
    let bounds = layout.bounds();
    let line_height = layout.line_height();
    let mut quads = Vec::new();
    if start.y == end.y {
        quads.push(Bounds::from_corners(start, Point::new(end.x, end.y + line_height)));
    } else {
        quads.push(Bounds::from_corners(start, Point::new(bounds.right(), start.y + line_height)));
        if end.y > start.y + line_height {
            quads.push(Bounds::from_corners(
                Point::new(bounds.left(), start.y + line_height),
                Point::new(bounds.right(), end.y),
            ));
        }
        quads.push(Bounds::from_corners(
            Point::new(bounds.left(), end.y),
            Point::new(end.x, end.y + line_height),
        ));
    }
    for quad in quads {
        window.paint_quad(PaintQuad {
            bounds: quad,
            background: color.into(),
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
            border_color: transparent_black(),
            border_style: BorderStyle::default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::FontWeight;

    #[test]
    fn inline_code_on_adjacent_wrapped_lines_draws_separate_rounded_chips() {
        // "aa bbbb cc" at 10 px a character, wrapped after "bb": "aa bb" | "bb cc".
        let text = "aa bbbb cc";
        let position = |index: usize| {
            let (x, y) = if index <= 5 { (index, 0) } else { (index - 5, 1) };
            Some(Point::new(px(x as f32 * 10.0), px(y as f32 * 20.0)))
        };
        let segments = chip_segments(text, 3..7, px(0.0), position);
        assert_eq!(segments, [(px(30.0), px(50.0), px(0.0)), (px(0.0), px(20.0), px(20.0))]);
        let first = chip_bounds(segments[0], px(20.0), px(18.0), px(3.0));
        let second = chip_bounds(segments[1], px(20.0), px(18.0), px(3.0));
        assert!(first.bottom() < second.top(), "{first:?} {second:?}");
        assert_eq!((first.left(), first.right()), (px(27.0), px(53.0)));
    }

    #[test]
    fn underlining_a_link_splits_the_runs_around_it() {
        let bold = HighlightStyle { font_weight: Some(FontWeight::BOLD), ..Default::default() };
        let result = underline_range(&[(0..10, bold)], 4..6, None);
        let ranges: Vec<Range<usize>> = result.iter().map(|(range, _)| range.clone()).collect();
        assert_eq!(ranges, [0..4, 4..6, 6..10]);
        assert!(result[1].1.underline.is_some());
        assert_eq!(result[1].1.font_weight, Some(FontWeight::BOLD));
        assert!(result[0].1.underline.is_none());
        // A link over unstyled text still gets its underline.
        assert_eq!(underline_range(&[], 2..5, None).len(), 1);
    }
}
