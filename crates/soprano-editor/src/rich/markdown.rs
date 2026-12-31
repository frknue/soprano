//! Markdown drawn natively from soprano-text's block model, in two flavors:
//!
//! - the chat (`MarkdownRenderer.swift` + `MarkdownView.swift`): assistant prose 14 on a 1.625
//!   line at 90 % of the foreground, user bubbles and reasoning lines; headings +6/+4/+2
//!   semibold, lists with a 20 px marker gutter, quotes on a 2 px rule, code blocks, tables
//!   with row rules, images as their alt text;
//! - the reader (`MarkdownPaneView`'s style sheet): 16/26 in a 920 px column, h1 28/34, h2
//!   21/28 over a rule, h3 17/22, links that resolve inside the document's access root,
//!   relative images, source HTML shown as muted source.
//!
//! Nothing in a document is executed: HTML is text, links only reach what the owner allows,
//! code is highlighted text.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use base64::Engine as _;
use gpui::{
    AnyElement, App, Bounds, ElementId, FontStyle, FontWeight, Global, HighlightStyle, Hsla, Image,
    ImageFormat, InteractiveElement, IntoElement, ParentElement, Pixels, RenderOnce, ScrollHandle,
    SharedString, StatefulInteractiveElement, StrikethroughStyle, Styled, StyledImage, Window, canvas, div,
    img, prelude::FluentBuilder, px,
};
use soprano_text::markdown::{
    self as model, ImageSource, LinkTarget, MarkdownBlock, MarkdownInline, MarkdownListItem, MarkdownTable,
    TableAlignment, TableCell,
};
use soprano_ui::fonts::{TERMINAL_FONT_FAMILY, UI_FONT_FAMILY};
use soprano_ui::{IconName, SopranoTheme, icon};

use crate::colors::SurfaceColors;
use crate::rich::code::CodeBlock;
use crate::rich::inline::{InlineLink, InlinePiece, InlineSpan, InlineText, flatten, flatten_text};
use crate::rich::text::{InlineIcon, LinkHandler, RichText, overlay_ranges};

/// How a piece of Markdown is set (Swift `MarkdownStyle`, plus the reader's style sheet).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MarkdownStyle {
    pub font_size: f32,
    /// Line height as a multiple of the font size.
    pub line_height: f32,
    /// Text color as a fraction of the foreground.
    pub foreground_alpha: f32,
    /// User bubbles use the message foreground.
    pub uses_message_foreground: bool,
    /// Soft line breaks become hard ones (user messages).
    pub line_breaks: bool,
    /// The Markdown reader's typography, links, images and source HTML.
    pub reader: bool,
}

impl MarkdownStyle {
    /// The chat's assistant prose: 14 on a 1.625 line, foreground at 90 %.
    pub const ASSISTANT: Self = Self {
        font_size: 14.0,
        line_height: 1.625,
        foreground_alpha: 0.9,
        uses_message_foreground: false,
        line_breaks: false,
        reader: false,
    };
    /// A user bubble: full foreground, lines kept.
    pub const USER: Self =
        Self { foreground_alpha: 1.0, uses_message_foreground: true, line_breaks: true, ..Self::ASSISTANT };
    /// A reasoning line: foreground at 80 %, lines kept.
    pub const THOUGHT: Self = Self { foreground_alpha: 0.8, line_breaks: true, ..Self::ASSISTANT };
    /// The Markdown reader: 16/26.
    pub const READER: Self = Self {
        font_size: 16.0,
        line_height: 26.0 / 16.0,
        foreground_alpha: 1.0,
        uses_message_foreground: false,
        line_breaks: false,
        reader: true,
    };

    /// The chat's block margin: 0.65 rem at 14 pt prose ≈ 10.
    pub fn block_margin(&self) -> f32 {
        (self.font_size * 0.65 / 0.875).round()
    }
}

/// The document a reader shows: links and images resolve against it, inside `access_root`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReaderDocument {
    pub path: PathBuf,
    pub access_root: PathBuf,
}

impl ReaderDocument {
    /// `path`, with the access root `soprano_text::markdown::access_root` finds for it.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let access_root = model::access_root(&path);
        Self { path, access_root }
    }

    pub fn resolve_link(&self, destination: &str) -> Option<LinkTarget> {
        model::resolve_link(destination, &self.path, &self.access_root)
    }

    pub fn resolve_image(&self, source: &str) -> Option<ImageSource> {
        model::resolve_image(source, &self.path, &self.access_root)
    }
}

// MARK: - Anchors

/// Where the headings of a rendered document are, and the heading to scroll to: a
/// `#fragment` link brings the heading itself (not the block holding it) to the top, 20 px
/// below the edge (the reader's `scroll-margin-top`).
#[derive(Default)]
pub struct AnchorTracker {
    headings: RefCell<HashMap<String, Bounds<Pixels>>>,
    pending: RefCell<Option<String>>,
}

/// The space kept above a heading scrolled to.
pub const ANCHOR_MARGIN: f32 = 20.0;

impl AnchorTracker {
    pub fn new() -> Rc<Self> {
        Rc::default()
    }

    /// Scrolls to the heading `anchor` when the document is next drawn.
    pub fn scroll_to(&self, anchor: &str) {
        *self.pending.borrow_mut() = Some(anchor.to_string());
    }

    pub fn is_pending(&self) -> bool {
        self.pending.borrow().is_some()
    }

    /// Where heading `anchor` was last drawn, in window coordinates.
    pub fn heading_bounds(&self, anchor: &str) -> Option<Bounds<Pixels>> {
        self.headings.borrow().get(anchor).copied()
    }

    fn heading_painted(
        &self,
        anchor: &str,
        bounds: Bounds<Pixels>,
        scroll: &ScrollHandle,
        zoom: f32,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.headings.borrow_mut().insert(anchor.to_string(), bounds);
        if self.pending.borrow().as_deref() != Some(anchor) {
            return;
        }
        *self.pending.borrow_mut() = None;
        let viewport = scroll.bounds();
        let offset = scroll.offset();
        let distance = bounds.top() - (viewport.top() + px(ANCHOR_MARGIN * zoom));
        let max = scroll.max_offset().y;
        let y = (offset.y - distance).clamp(-max, px(0.0));
        scroll.set_offset(gpui::point(offset.x, y));
        // Draw again at the new offset once this frame is done.
        window.defer(cx, |window, _| window.refresh());
    }
}

// MARK: - Parse cache

/// Parsed documents per text and style; streaming messages keep a small rolling cache so
/// concurrent streams (e.g. a thought and an answer, or split chat panes) do not evict each
/// other on every redraw. Emptied past 600 completed entries, as in Swift.
#[derive(Default)]
struct MarkdownCache {
    entries: HashMap<CacheKey, Arc<[MarkdownBlock]>>,
    streaming: HashMap<CacheKey, Arc<[MarkdownBlock]>>,
    /// Frozen completed prefixes for active streams so ticks only parse the active tail.
    streaming_prefixes: Vec<model::StreamingPrefix>,
    /// Shared syntax-highlight cache for code blocks across streaming ticks and final parse.
    code_highlights: model::CodeHighlightCache,
    /// Bounded cache of decoded `data:image/` URIs so frames never re-decode base64.
    data_images: Rc<RefCell<HashMap<String, Option<Arc<Image>>>>>,
}

/// The source text and whether soft breaks were hard.
type CacheKey = (SharedString, bool);

impl Global for MarkdownCache {}

const CACHE_LIMIT: usize = 600;
const STREAMING_CACHE_LIMIT: usize = 16;
const DATA_IMAGE_CACHE_LIMIT: usize = 64;

/// The blocks of `text`, from the cache when it was parsed before.
pub fn parsed(text: &SharedString, line_breaks: bool, streaming: bool, cx: &mut App) -> Arc<[MarkdownBlock]> {
    let key = (text.clone(), line_breaks);
    let cache = cx.default_global::<MarkdownCache>();
    if let Some(blocks) = cache.entries.get(&key) {
        return blocks.clone();
    }
    if streaming && let Some(blocks) = cache.streaming.get(&key) {
        return blocks.clone();
    }
    if streaming {
        // Find the best matching frozen prefix for this growing stream.
        let prev_index = cache
            .streaming_prefixes
            .iter()
            .enumerate()
            .filter(|(_, p)| p.matches_prefix(text, line_breaks))
            .max_by_key(|(_, p)| p.prefix_len())
            .map(|(idx, _)| idx);
        let prev = prev_index.map(|idx| cache.streaming_prefixes[idx].clone());
        let (parsed_blocks, next_prefix) =
            model::parse_incremental(text, line_breaks, prev.as_ref(), &mut cache.code_highlights);
        if let Some(next_prefix) = next_prefix {
            if let Some(idx) = prev_index {
                cache.streaming_prefixes[idx] = next_prefix;
            } else {
                if cache.streaming_prefixes.len() >= STREAMING_CACHE_LIMIT {
                    cache.streaming_prefixes.remove(0);
                }
                cache.streaming_prefixes.push(next_prefix);
            }
        }
        let blocks: Arc<[MarkdownBlock]> = parsed_blocks.into();
        if cache.streaming.len() >= STREAMING_CACHE_LIMIT {
            cache.streaming.clear();
        }
        cache.streaming.insert(key, blocks.clone());
        blocks
    } else {
        let blocks: Arc<[MarkdownBlock]> =
            model::parse_with_code_cache(text, line_breaks, &mut cache.code_highlights).into();
        if cache.entries.len() > CACHE_LIMIT {
            cache.entries.clear();
        }
        cache.entries.insert(key, blocks.clone());
        blocks
    }
}

// MARK: - Element

#[derive(Clone)]
enum Source {
    Text(SharedString),
    Blocks(Arc<[MarkdownBlock]>),
}

/// Rendered Markdown, filling its parent's width (or shrinking to its content with
/// [`Markdown::shrink_to_fit`]). Text is selectable across blocks and copies with ⌘C (the
/// window needs gpui-component's `Root`, which mounts the selection layer).
#[derive(IntoElement)]
pub struct Markdown {
    id: ElementId,
    source: Source,
    style: MarkdownStyle,
    streaming: bool,
    on_link: Option<LinkHandler>,
    text_color: Option<Hsla>,
    shrink_to_fit: bool,
    document: Option<Rc<ReaderDocument>>,
    scroll: Option<ScrollHandle>,
    anchors: Option<Rc<AnchorTracker>>,
    column: Option<(f32, [f32; 3])>,
    scale: Option<f32>,
    slash_commands: Option<Arc<HashSet<String>>>,
}

/// Rendered Markdown from an already parsed block model.
pub struct MarkdownBlocks;

impl MarkdownBlocks {
    // The chat and reader name pre-parsed Markdown by this type; the element is `Markdown`.
    #[allow(clippy::new_ret_no_self)]
    pub fn new(id: impl Into<ElementId>, blocks: Arc<[MarkdownBlock]>, style: MarkdownStyle) -> Markdown {
        Markdown::with_source(id.into(), Source::Blocks(blocks), style)
    }
}

impl Markdown {
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>, style: MarkdownStyle) -> Self {
        Self::with_source(id.into(), Source::Text(text.into()), style)
    }

    fn with_source(id: ElementId, source: Source, style: MarkdownStyle) -> Self {
        Self {
            id,
            source,
            style,
            streaming: false,
            on_link: None,
            text_color: None,
            shrink_to_fit: false,
            document: None,
            scroll: None,
            anchors: None,
            column: None,
            scale: None,
            slash_commands: None,
        }
    }

    /// The text is still arriving: only its latest parse is kept.
    pub fn streaming(mut self, streaming: bool) -> Self {
        self.streaming = streaming;
        self
    }

    /// Overrides the default chat handler for web, email and local file links.
    pub fn on_link(mut self, handler: impl Fn(&str, &mut Window, &mut App) + 'static) -> Self {
        self.on_link = Some(Rc::new(handler));
        self
    }

    /// Overrides the body text color.
    pub fn text_color(mut self, color: Hsla) -> Self {
        self.text_color = Some(color);
        self
    }

    /// Sizes to the content (up to the parent's width) instead of filling the parent: prose
    /// shrink-wraps, code blocks and tables take the width they are given.
    pub fn shrink_to_fit(mut self, shrink: bool) -> Self {
        self.shrink_to_fit = shrink;
        self
    }

    /// The reader's document: links resolve against it (only resolvable ones are links) and
    /// relative images load from inside its access root.
    pub fn document(mut self, document: ReaderDocument) -> Self {
        self.document = Some(Rc::new(document));
        self
    }

    /// Makes the element its own vertical scroll container; each top-level block is one
    /// child, so `handle.scroll_to_top_of_item(block_index)` scrolls to a block.
    pub fn track_scroll(mut self, handle: &ScrollHandle) -> Self {
        self.scroll = Some(handle.clone());
        self
    }

    /// Centers the blocks in a column at most `width` wide, padded `[top, sides, bottom]`.
    /// Records where each heading is drawn and scrolls to the one [`AnchorTracker::scroll_to`]
    /// asks for (with [`Markdown::track_scroll`]).
    pub fn anchors(mut self, tracker: Rc<AnchorTracker>) -> Self {
        self.anchors = Some(tracker);
        self
    }

    pub fn column(mut self, width: f32, padding: [f32; 3]) -> Self {
        self.column = Some((width, padding));
        self
    }

    /// Overrides the theme zoom scale used for typography, spacing, and nested code blocks.
    pub fn scale(mut self, zoom: f32) -> Self {
        self.scale = Some(zoom);
        self
    }

    /// Highlights known `/command` (and `$command`) references in prose as inline box-icon
    /// badges (code spans and fenced code blocks stay literal).
    pub fn slash_commands(mut self, commands: Arc<HashSet<String>>) -> Self {
        self.slash_commands = Some(commands);
        self
    }
}

/// Let the host open local files, including links clicked in the Agents window.
/// Never pass a file URL directly to the system URL handler.
#[derive(Clone, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = soprano_reader, no_json)]
pub struct OpenChatFile(pub String);

/// Whether the chat hands a link to its default app (`MarkdownTextView.opensExternally`).
pub fn opens_externally(destination: &str) -> bool {
    let scheme = destination.split(':').next().unwrap_or_default().to_ascii_lowercase();
    destination.contains(':') && matches!(scheme.as_str(), "http" | "https" | "mailto")
}

impl RenderOnce for Markdown {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let blocks = match &self.source {
            Source::Text(text) => parsed(text, self.style.line_breaks, self.streaming, cx),
            Source::Blocks(blocks) => blocks.clone(),
        };
        let data_images = cx.default_global::<MarkdownCache>().data_images.clone();
        let colors = SurfaceColors::of(cx);
        let theme_zoom = cx.try_global::<SopranoTheme>().map_or(1.0, SopranoTheme::zoom);
        let zoom = self.scale.unwrap_or(theme_zoom);
        let body = self.text_color.unwrap_or_else(|| colors.foreground.opacity(self.style.foreground_alpha));
        let on_link = self.on_link.clone().unwrap_or_else(|| {
            Rc::new(|destination: &str, window: &mut Window, cx: &mut App| {
                if opens_externally(destination) {
                    cx.open_url(destination);
                } else if destination
                    .split_once(':')
                    .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("file"))
                {
                    window.dispatch_action(Box::new(OpenChatFile(destination.to_owned())), cx);
                }
            })
        });
        let ctx = Ctx {
            style: self.style,
            colors,
            body,
            zoom,
            icon_scale: zoom / theme_zoom,
            on_link,
            document: self.document.clone(),
            order: std::cell::Cell::new(0),
            text_system: cx.text_system().clone(),
            anchors: self.anchors.clone().zip(self.scroll.clone()),
            data_images,
            slash_commands: self.slash_commands.clone(),
        };
        let rendered = ctx.blocks(&blocks, Nest::default());
        let style = self.style;
        let column = self.column;
        let mut root = div()
            .id(self.id)
            .flex()
            .flex_col()
            .font_family(UI_FONT_FAMILY)
            .text_size(ctx.z(style.font_size))
            .line_height(ctx.z(style.font_size * style.line_height))
            .text_color(body)
            .map(|root| if self.shrink_to_fit { root.max_w_full() } else { root.w_full() })
            .when_some(column, |root, (_, [top, sides, bottom])| {
                root.items_center().pt(ctx.z(top)).px(ctx.z(sides)).pb(ctx.z(bottom))
            })
            .when_some(self.scroll.as_ref(), |root, handle| {
                root.size_full().overflow_y_scroll().track_scroll(handle)
            });
        let mut previous_bottom: Option<f32> = None;
        for block in rendered {
            let spacing = previous_bottom.map_or(0.0, |bottom| bottom.max(block.top));
            previous_bottom = Some(block.bottom);
            root = root.child(
                div()
                    .mt(ctx.z(spacing))
                    .flex_shrink_0()
                    .map(|child| match column {
                        Some((width, _)) => child.w_full().max_w(ctx.z(width)),
                        None if self.shrink_to_fit => child.max_w_full(),
                        None => child.w_full(),
                    })
                    .child(block.element),
            );
        }
        root
    }
}

// MARK: - Rendering

struct Ctx {
    style: MarkdownStyle,
    colors: SurfaceColors,
    body: Hsla,
    zoom: f32,
    /// What an `Icon` size is multiplied by: `Icon` applies the theme's zoom itself, so only
    /// the part of `zoom` beyond it (the chat's own zoom).
    icon_scale: f32,
    on_link: LinkHandler,
    document: Option<Rc<ReaderDocument>>,
    order: std::cell::Cell<u64>,
    anchors: Option<(Rc<AnchorTracker>, ScrollHandle)>,
    /// Measures table cells for their columns' widths.
    text_system: Arc<gpui::TextSystem>,
    /// Persistent cache of decoded `data:image/` images.
    data_images: Rc<RefCell<HashMap<String, Option<Arc<Image>>>>>,
    /// Known slash command / skill names rendered as inline box-icon badges in prose.
    slash_commands: Option<Arc<HashSet<String>>>,
}

/// Where a block sits: inside a list item (tight spacing), how deep in lists and quotes.
#[derive(Clone, Copy, Default)]
struct Nest {
    tight: bool,
    bullet_depth: usize,
    ordered_depth: usize,
    in_quote: bool,
}

struct Rendered {
    element: AnyElement,
    top: f32,
    bottom: f32,
}

/// Font, size, line height and color of one run of prose.
#[derive(Clone, Copy)]
struct TextLook {
    size: f32,
    line_height: f32,
    weight: FontWeight,
    color: Hsla,
}

impl Ctx {
    fn z(&self, value: f32) -> Pixels {
        px(value * self.zoom)
    }

    fn next_id(&self) -> (ElementId, u64) {
        let order = self.order.get();
        self.order.set(order + 1);
        (ElementId::NamedInteger("markdown-text".into(), order), order)
    }

    fn reader(&self) -> bool {
        self.style.reader
    }

    fn body_look(&self, nest: Nest) -> TextLook {
        let size = self.style.font_size;
        TextLook {
            size,
            line_height: size * self.style.line_height,
            weight: FontWeight::NORMAL,
            color: if self.reader() && nest.in_quote { self.colors.muted } else { self.body },
        }
    }

    /// Margins (top, bottom) of a prose-like block.
    fn block_margins(&self, nest: Nest) -> (f32, f32) {
        if self.reader() {
            (0.0, 16.0)
        } else {
            let margin = if nest.tight { 4.0 } else { self.style.block_margin() };
            (margin, margin)
        }
    }

    fn blocks(&self, blocks: &[MarkdownBlock], nest: Nest) -> Vec<Rendered> {
        blocks.iter().map(|block| self.block(block, nest)).collect()
    }

    /// Blocks stacked with collapsed margins; the container's own margins come from its
    /// first and last child (the reader drops a last child's bottom margin, as `li >
    /// :last-child` and `blockquote > :last-child` do).
    fn stack(&self, rendered: Vec<Rendered>) -> Rendered {
        let top = rendered.first().map_or(0.0, |first| first.top);
        let bottom = if self.reader() { 0.0 } else { rendered.last().map_or(0.0, |last| last.bottom) };
        let mut column = div().flex().flex_col().w_full().min_w_0();
        let mut previous: Option<f32> = None;
        for block in rendered {
            let spacing = previous.map_or(0.0, |bottom| bottom.max(block.top));
            previous = Some(block.bottom);
            column = column.child(div().mt(self.z(spacing)).w_full().child(block.element));
        }
        Rendered { element: column.into_any_element(), top, bottom }
    }

    fn block(&self, block: &MarkdownBlock, nest: Nest) -> Rendered {
        let (top, bottom) = self.block_margins(nest);
        match block {
            MarkdownBlock::Paragraph(inlines) => {
                Rendered { element: self.paragraph(inlines, self.body_look(nest)), top, bottom }
            }
            MarkdownBlock::Heading { level, inlines, anchor } => {
                let mut rendered = self.heading(*level, inlines, nest);
                rendered.element = self.track_anchor(anchor, rendered.element);
                rendered
            }
            MarkdownBlock::List { ordered, start, items } => self.list(*ordered, *start, items, nest),
            MarkdownBlock::Blockquote(blocks) => self.quote(blocks, nest),
            MarkdownBlock::Code { language, code, tokens } => {
                let (id, order) = self.next_id();
                let element = CodeBlock::new(id, language.as_deref(), code, tokens)
                    .wrap(!self.reader())
                    .document_order(order)
                    .scale(self.zoom);
                let margin = if self.reader() {
                    (0.0, 16.0)
                } else {
                    (self.style.block_margin(), self.style.block_margin())
                };
                Rendered { element: element.into_any_element(), top: margin.0, bottom: margin.1 }
            }
            MarkdownBlock::Table(table) => {
                let margin = if self.reader() {
                    (0.0, 16.0)
                } else {
                    (self.style.block_margin(), self.style.block_margin())
                };
                Rendered { element: self.table(table), top: margin.0, bottom: margin.1 }
            }
            MarkdownBlock::ThematicBreak => {
                let margin = if self.reader() { 24.0 } else { 16.0 };
                let rule = div().w_full().h(px(1.0)).bg(self.colors.border);
                Rendered { element: rule.into_any_element(), top: margin, bottom: margin }
            }
            MarkdownBlock::Html(source) => {
                let source = source.strip_suffix('\n').unwrap_or(source);
                let inlines = [MarkdownInline::Text(source.to_string())];
                if self.reader() {
                    let look = TextLook { color: self.colors.muted, ..self.body_look(nest) };
                    let element =
                        div().font_family(TERMINAL_FONT_FAMILY).child(self.paragraph(&inlines, look));
                    Rendered { element: element.into_any_element(), top, bottom }
                } else {
                    let margin = self.style.block_margin();
                    Rendered {
                        element: self.paragraph(&inlines, self.body_look(nest)),
                        top: margin,
                        bottom: margin,
                    }
                }
            }
        }
    }

    /// Reports where a heading is drawn to the [`AnchorTracker`], which scrolls a requested
    /// heading to the top.
    fn track_anchor(&self, anchor: &str, element: AnyElement) -> AnyElement {
        let Some((tracker, scroll)) = self.anchors.clone() else { return element };
        let anchor = anchor.to_string();
        let zoom = self.zoom;
        div()
            .relative()
            .w_full()
            .child(element)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        tracker.heading_painted(&anchor, bounds, &scroll, zoom, window, cx)
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .into_any_element()
    }

    fn heading(&self, level: u8, inlines: &[MarkdownInline], nest: Nest) -> Rendered {
        if self.reader() {
            // h1 28/34, h2 21/28 over a rule, h3 17/22 medium, h4–h6 16/26 semibold.
            let (size, line_height, weight, top, bottom) = match level {
                1 => (28.0, 34.0, FontWeight::NORMAL, 0.0, 12.0),
                2 => (21.0, 28.0, FontWeight::NORMAL, 28.0, 10.0),
                3 => (17.0, 22.0, FontWeight::MEDIUM, 24.0, 8.0),
                _ => (16.0, 26.0, FontWeight::SEMIBOLD, 20.0, 6.0),
            };
            let look = TextLook { size, line_height, weight, color: self.colors.foreground };
            let text = self.paragraph(inlines, look);
            let element = if level == 2 {
                div()
                    .w_full()
                    .pb(self.z(6.0))
                    .border_b_1()
                    .border_color(self.colors.border)
                    .child(text)
                    .into_any_element()
            } else {
                text
            };
            return Rendered { element, top, bottom };
        }
        let base = self.style.font_size;
        let size = match level {
            1 => base + 6.0,
            2 => base + 4.0,
            3 => base + 2.0,
            _ => base,
        };
        let color = if level == 6 { self.colors.muted } else { self.colors.foreground };
        let look = TextLook { size, line_height: (size * 1.3).round(), weight: FontWeight::SEMIBOLD, color };
        let _ = nest;
        Rendered { element: self.paragraph(inlines, look), top: 20.0, bottom: 8.0 }
    }

    /// One paragraph: its text runs and (in the reader) its images, in order.
    fn paragraph(&self, inlines: &[MarkdownInline], look: TextLook) -> AnyElement {
        let pieces = flatten(inlines, self.reader());
        let mut column = div()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .text_size(self.z(look.size))
            .line_height(self.z(look.line_height))
            .font_weight(look.weight)
            .text_color(look.color);
        for piece in pieces {
            column = column.child(match piece {
                InlinePiece::Text(text) => self.rich_text(text, look),
                InlinePiece::Image { source, alt, title, link } => {
                    self.image(&source, &alt, title.as_deref(), link.as_deref(), look)
                }
            });
        }
        column.into_any_element()
    }

    /// A run of inline text: marks as highlights, inline code in the code font on a rounded
    /// `foreground 10%` chip, links in the link color (the reader: only links that lead
    /// somewhere), and known `/command` references as inline purple box-icon badges.
    fn rich_text(&self, text: InlineText, look: TextLook) -> AnyElement {
        let (text, inline_icons, command_ranges) = match self.slash_commands.as_deref() {
            Some(commands) if !commands.is_empty() => {
                decorate_slash_commands(text, commands, self.colors.skill)
            }
            _ => (text, Vec::new(), Vec::new()),
        };
        let chip = self.colors.foreground.opacity(0.1);
        let link_color = self.colors.info;
        let skill_color = self.colors.skill;
        let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        let mut overrides: Vec<(std::ops::Range<usize>, SharedString)> = Vec::new();
        let mut chips: Vec<std::ops::Range<usize>> = Vec::new();
        for span in &text.spans {
            let marks = span.marks;
            let mut style = HighlightStyle::default();
            if marks.strong {
                style.font_weight = Some(if look.weight.0 >= FontWeight::SEMIBOLD.0 {
                    FontWeight::BOLD
                } else {
                    FontWeight::SEMIBOLD
                });
            }
            if marks.emphasis {
                style.font_style = Some(FontStyle::Italic);
            }
            if marks.strike {
                style.strikethrough = Some(StrikethroughStyle { thickness: px(1.0), color: None });
            }
            if marks.code {
                // A run background would be a square slab as tall as the line, merging with
                // the next line's; the chip is drawn by `RichText` instead.
                style.color = Some(self.colors.foreground);
                chips.push(span.range.clone());
                overrides.push((span.range.clone(), TERMINAL_FONT_FAMILY.into()));
            }
            if marks.link && !self.reader() {
                style.color = Some(link_color);
            }
            if style != HighlightStyle::default() {
                highlights.push((span.range.clone(), style));
            }
        }
        let mut links: Vec<(std::ops::Range<usize>, SharedString)> = Vec::new();
        let mut titles: Vec<Option<SharedString>> = Vec::new();
        let mut link_ranges: Vec<std::ops::Range<usize>> = Vec::new();
        for link in &text.links {
            let allowed = self
                .document
                .as_ref()
                .is_none_or(|document| document.resolve_link(&link.destination).is_some());
            if !allowed {
                continue;
            }
            if self.reader() {
                link_ranges.push(link.range.clone());
            }
            links.push((link.range.clone(), SharedString::from(link.destination.clone())));
            titles.push(link.title.clone().filter(|title| !title.is_empty()).map(SharedString::from));
        }
        if self.reader() && !link_ranges.is_empty() {
            highlights = overlay_ranges(&highlights, &link_ranges, |style| HighlightStyle {
                color: Some(link_color),
                ..style
            });
        }
        if !command_ranges.is_empty() {
            highlights = overlay_ranges(&highlights, &command_ranges, |style| {
                let weight = match style.font_weight {
                    Some(existing) if existing.0 >= FontWeight::MEDIUM.0 => Some(existing),
                    _ => Some(FontWeight::MEDIUM),
                };
                HighlightStyle { color: Some(skill_color), font_weight: weight, ..style }
            });
        }
        let (id, order) = self.next_id();
        let mut element = RichText::new(id, SharedString::from(text.text))
            .highlights(highlights)
            .font_overrides(overrides)
            .document_order(order)
            .selection_color(self.colors.selection)
            .chips(chips, chip)
            .inline_icons(inline_icons)
            .underline_hovered_link(self.reader());
        if !links.is_empty() {
            element = element.links(links, self.on_link.clone()).link_titles(titles);
        }
        element.into_any_element()
    }

    /// A reader image: workspace files, `https` and `data:image/` sources; anything else (and
    /// the chat) shows the alt text, as does an image that fails to load. An image inside a
    /// link opens it on a click; its title is its tooltip.
    fn image(
        &self,
        source: &str,
        alt: &str,
        title: Option<&str>,
        link: Option<&str>,
        look: TextLook,
    ) -> AnyElement {
        let alt_text = |ctx: &Self| {
            ctx.rich_text(InlineText { text: alt.to_string(), spans: Vec::new(), links: Vec::new() }, look)
        };
        let resolved = self.document.as_ref().and_then(|document| document.resolve_image(source));
        let image = match resolved {
            Some(ImageSource::File(path)) => Some(img(path)),
            Some(ImageSource::Remote(url)) => Some(img(url)),
            Some(ImageSource::Data(uri)) => self.cached_data_image(&uri).map(img),
            None => None,
        };
        let Some(image) = image else { return alt_text(self) };
        // GPUI's fallback is built when loading fails; it shows the alt text in the body style.
        let fallback_text = SharedString::from(alt.to_string());
        let fallback_color = look.color;
        let image = image.max_w_full().rounded(self.z(8.0)).overflow_hidden().with_fallback(move || {
            div().text_color(fallback_color).child(fallback_text.clone()).into_any_element()
        });
        let (id, _) = self.next_id();
        let link = link
            .filter(|destination| {
                self.document.as_ref().is_none_or(|document| document.resolve_link(destination).is_some())
            })
            .map(str::to_string);
        let on_link = self.on_link.clone();
        div()
            .id(id)
            .w_full()
            .child(image)
            .when_some(title.filter(|title| !title.is_empty()).map(str::to_string), |image, title| {
                image.tooltip(soprano_ui::tooltip(title))
            })
            .when_some(link, move |image, destination| {
                image.cursor_pointer().on_click(move |_, window, cx| on_link(&destination, window, cx))
            })
            .into_any_element()
    }

    fn cached_data_image(&self, uri: &str) -> Option<Arc<Image>> {
        let mut cache = self.data_images.borrow_mut();
        if let Some(cached) = cache.get(uri) {
            return cached.clone();
        }
        let decoded = decode_data_image(uri).map(Arc::new);
        if cache.len() >= DATA_IMAGE_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(uri.to_owned(), decoded.clone());
        decoded
    }

    fn list(&self, ordered: bool, start: u64, items: &[MarkdownListItem], nest: Nest) -> Rendered {
        let gutter = if self.reader() { 24.0 } else { 20.0 };
        let look = self.body_look(nest);
        let mut column = div().flex().flex_col().w_full();
        for (index, item) in items.iter().enumerate() {
            let mut inner = nest;
            inner.tight = true;
            if ordered {
                inner.ordered_depth += 1;
            } else {
                inner.bullet_depth += 1;
            }
            let marker: AnyElement = match item.checkbox {
                Some(checked) => self.checkbox(checked, look),
                None => {
                    let text = if ordered {
                        model::ordered_marker(start + index as u64, nest.ordered_depth)
                    } else {
                        model::bullet(nest.bullet_depth).to_string()
                    };
                    let single = text.chars().count() == 1;
                    let color = if single && !self.reader() { look.color.opacity(0.6) } else { look.color };
                    div().text_color(color).whitespace_nowrap().child(text).into_any_element()
                }
            };
            let content = self.stack(self.blocks(&item.blocks, inner));
            let row = div()
                .flex()
                .flex_row()
                .items_start()
                .w_full()
                .child(
                    div()
                        .flex_shrink_0()
                        .w(self.z(gutter))
                        .h(self.z(look.line_height))
                        .pr(self.z(6.0))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .text_size(self.z(look.size))
                        .line_height(self.z(look.line_height))
                        .child(marker),
                )
                .child(div().flex_1().min_w_0().child(content.element));
            column = column.child(div().when(index > 0, |row| row.mt(self.z(4.0))).w_full().child(row));
        }
        let (top, bottom) = self.block_margins(nest);
        Rendered { element: column.into_any_element(), top, bottom }
    }

    /// A task box: a filled accent square with a check, or an empty muted square.
    fn checkbox(&self, checked: bool, look: TextLook) -> AnyElement {
        let side = self.z((look.size - 2.0).max(10.0));
        let tint = if checked { self.colors.merged } else { self.colors.muted };
        div()
            .debug_selector(|| "markdown-task-box".into())
            .size(side)
            .flex_shrink_0()
            .rounded(self.z(3.0))
            .border_1()
            .border_color(tint)
            .flex()
            .items_center()
            .justify_center()
            .when(checked, |square| {
                square.bg(tint).child(
                    div().debug_selector(|| "markdown-task-check".into()).child(
                        icon(IconName::Check)
                            .size((look.size - 4.0).max(8.0) * self.icon_scale)
                            .color(self.colors.background),
                    ),
                )
            })
            .into_any_element()
    }

    fn quote(&self, blocks: &[MarkdownBlock], nest: Nest) -> Rendered {
        let inner = Nest { in_quote: true, ..nest };
        let content = self.stack(self.blocks(blocks, inner));
        let rule_color =
            if self.reader() { self.colors.foreground.opacity(0.35) } else { self.body.opacity(0.35) };
        let element = div()
            .flex()
            .flex_row()
            .w_full()
            .child(div().flex_shrink_0().w(px(2.0)).bg(rule_color))
            .child(div().flex_1().min_w_0().pl(self.z(12.8)).child(content.element));
        let (top, bottom) = if self.reader() {
            (0.0, 16.0)
        } else {
            let margin = self.style.block_margin();
            (margin.max(content.top), margin.max(content.bottom))
        };
        Rendered { element: element.into_any_element(), top, bottom }
    }

    /// A GFM table with row rules only; cells wrap (chat) or the table scrolls sideways at
    /// its natural width (reader).
    fn table(&self, table: &MarkdownTable) -> AnyElement {
        let spans_rows = std::iter::once(&table.header)
            .chain(&table.rows)
            .any(|row| row.iter().any(|cell| cell.rowspan > 1));
        if self.reader() || spans_rows { self.grid_table(table) } else { self.chat_table(table) }
    }

    /// A table on a grid: the reader's (at its natural width) and a chat table whose cells
    /// span rows, in equal columns.
    fn grid_table(&self, table: &MarkdownTable) -> AnyElement {
        let count = table.column_count().max(1);
        let reader = self.reader();
        let (size, line_height) = if reader {
            (13.0, 18.0)
        } else {
            (self.style.font_size, (self.style.font_size * self.style.line_height).round())
        };
        let rule = if reader { self.colors.border } else { self.colors.border.opacity(0.6) };
        let rows: Vec<(bool, &Vec<TableCell>)> = (!table.header.is_empty())
            .then_some((true, &table.header))
            .into_iter()
            .chain(table.rows.iter().map(|row| (false, row)))
            .collect();
        let row_count = rows.len();
        let mut grid = div()
            .grid()
            .map(|grid| {
                if reader {
                    grid.grid_cols_max_content(count as u16).min_w_full()
                } else {
                    grid.grid_cols(count as u16).w_full()
                }
            })
            .text_size(self.z(size))
            .line_height(self.z(line_height));
        let empty = TableCell::new(Vec::new());
        for (row_index, (header, cells)) in rows.into_iter().enumerate() {
            for column in 0..count {
                // A cell covered by a neighbor's span is not drawn; a short row gets empty cells.
                let cell = cells.get(column).unwrap_or(&empty);
                if cell.is_covered() {
                    continue;
                }
                let colspan = cell.colspan.clamp(1, count - column);
                let rowspan = cell.rowspan.clamp(1, row_count - row_index);
                let look = TextLook {
                    size,
                    line_height,
                    weight: if header { FontWeight::SEMIBOLD } else { FontWeight::NORMAL },
                    color: if header { self.colors.foreground } else { self.body },
                };
                let vertical = if header {
                    9.0
                } else if reader {
                    8.0
                } else {
                    7.0
                };
                let last_column = column + colspan == count;
                let (left, right) = if reader {
                    (12.0, 12.0)
                } else {
                    (if column == 0 { 0.0 } else { 12.0 }, if last_column { 0.0 } else { 12.0 })
                };
                let text = self.paragraph(&cell.inlines, look);
                let cell = div()
                    .min_w_0()
                    .row_start(row_index as i16 + 1)
                    .row_span(rowspan as u16)
                    .col_start(column as i16 + 1)
                    .col_span(colspan as u16)
                    .py(self.z(vertical))
                    .pl(self.z(left))
                    .pr(self.z(right))
                    .when(row_index + rowspan < row_count, |cell| cell.border_b_1().border_color(rule))
                    .map(|cell| match table.alignment(column) {
                        Some(TableAlignment::Center) => cell.text_center(),
                        Some(TableAlignment::Right) => cell.text_right(),
                        _ => cell,
                    })
                    .child(text);
                grid = grid.child(cell);
            }
        }
        if reader {
            let (id, _) = self.next_id();
            div().id(id).w_full().overflow_x_scroll().child(grid).into_any_element()
        } else {
            grid.into_any_element()
        }
    }

    /// The rows of a chat table and how each cell looks.
    fn table_rows<'a>(&self, table: &'a MarkdownTable) -> Vec<(TextLook, &'a [TableCell])> {
        let size = self.style.font_size;
        let line_height = (size * self.style.line_height).round();
        let look = |header: bool| TextLook {
            size,
            line_height,
            weight: if header { FontWeight::SEMIBOLD } else { FontWeight::NORMAL },
            color: if header { self.colors.foreground } else { self.body },
        };
        (!table.header.is_empty())
            .then(|| (look(true), table.header.as_slice()))
            .into_iter()
            .chain(table.rows.iter().map(|row| (look(false), row.as_slice())))
            .collect()
    }

    /// A chat table as rows of cells whose columns take their natural widths when they fit
    /// and otherwise shrink toward their longest word (Swift `MarkdownTableView.columnWidths`):
    /// short columns stay narrow and a path stays whole. Each column is the same flex track in
    /// every row, so the columns line up.
    fn chat_table(&self, table: &MarkdownTable) -> AnyElement {
        let count = table.column_count().max(1);
        let rows = self.table_rows(table);
        let pad = |column: usize, span: usize| {
            (if column == 0 { 0.0 } else { 12.0 }, if column + span == count { 0.0 } else { 12.0 })
        };
        let mut natural = vec![0.0f32; count];
        let mut minimum = vec![0.0f32; count];
        let mut fonts: HashMap<(bool, u16), gpui::FontId> = HashMap::new();
        // Flatten each cell once and reuse the flattened `InlineText` for both measurement
        // and rendering.
        type FlattenedRow = (TextLook, Vec<Option<(usize, InlineText)>>);
        let mut flattened_rows: Vec<FlattenedRow> = Vec::with_capacity(rows.len());
        let empty = TableCell::new(Vec::new());
        for (look, cells) in &rows {
            let mut flattened_cells = Vec::with_capacity(count);
            for column in 0..count {
                let cell = cells.get(column).unwrap_or(&empty);
                if cell.is_covered() {
                    flattened_cells.push(None);
                    continue;
                }
                let span = cell.colspan.clamp(1, count - column);
                let text = flatten_text(&cell.inlines);
                if span == 1 {
                    let (left, right) = pad(column, 1);
                    let (whole, word) = self.measure_flattened(&text, *look, &mut fonts);
                    natural[column] = natural[column].max(whole + left + right);
                    minimum[column] = minimum[column].max(word + left + right);
                }
                flattened_cells.push(Some((span, text)));
            }
            flattened_rows.push((*look, flattened_cells));
        }
        let tracks = column_tracks(&natural, &minimum);
        let rule = self.colors.border.opacity(0.6);
        let row_count = flattened_rows.len();
        let mut column_box = div().flex().flex_col().w_full();
        for (row_index, (look, cells)) in flattened_rows.into_iter().enumerate() {
            let header = look.weight == FontWeight::SEMIBOLD;
            let mut row = div()
                .w_full()
                .flex()
                .flex_row()
                .text_size(self.z(look.size))
                .line_height(self.z(look.line_height))
                .when(row_index + 1 < row_count, |row| row.border_b_1().border_color(rule));
            for (column, entry) in cells.into_iter().enumerate() {
                let Some((span, text)) = entry else {
                    continue;
                };
                let (basis, grow) = tracks[column..column + span]
                    .iter()
                    .fold((0.0, 0.0), |(basis, grow), track| (basis + track.0, grow + track.1));
                let (left, right) = pad(column, span);
                let content = div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .min_w_0()
                    .text_size(self.z(look.size))
                    .line_height(self.z(look.line_height))
                    .font_weight(look.weight)
                    .text_color(look.color)
                    .child(self.rich_text(text, look));
                let cell_box = div()
                    .debug_selector(|| format!("markdown-table-cell-{row_index}-{column}"))
                    .flex_basis(self.z(basis))
                    .flex_grow(grow)
                    .flex_shrink(1.0)
                    .min_w_0()
                    .py(self.z(if header { 9.0 } else { 7.0 }))
                    .pl(self.z(left))
                    .pr(self.z(right))
                    .map(|cell_box| match table.alignment(column) {
                        Some(TableAlignment::Center) => cell_box.text_center(),
                        Some(TableAlignment::Right) => cell_box.text_right(),
                        _ => cell_box,
                    })
                    .child(content);
                row = row.child(cell_box);
            }
            column_box = column_box.child(row);
        }
        column_box.into_any_element()
    }

    /// How wide a flattened cell is on one line in `look`, and its longest word (designed
    /// px): inline code in the code font, strong text in its weight. Uses a shared font map
    /// and a single forward span cursor.
    fn measure_flattened(
        &self,
        text: &InlineText,
        look: TextLook,
        fonts: &mut HashMap<(bool, u16), gpui::FontId>,
    ) -> (f32, f32) {
        let (mut widest_line, mut longest_word) = (0.0f32, 0.0f32);
        let (mut line, mut word) = (0.0f32, 0.0f32);
        let mut span_ix = 0usize;
        let spans = &text.spans;
        for (index, ch) in text.text.char_indices() {
            if ch == '\n' {
                widest_line = widest_line.max(line);
                longest_word = longest_word.max(word);
                (line, word) = (0.0, 0.0);
                continue;
            }
            while span_ix < spans.len() && spans[span_ix].range.end <= index {
                span_ix += 1;
            }
            let marks = spans
                .get(span_ix)
                .filter(|span| span.range.start <= index && index < span.range.end)
                .map(|span| span.marks);
            let code = marks.is_some_and(|marks| marks.code);
            let weight = match marks {
                Some(marks) if marks.strong && look.weight.0 >= FontWeight::SEMIBOLD.0 => FontWeight::BOLD,
                Some(marks) if marks.strong => FontWeight::SEMIBOLD,
                _ => look.weight,
            };
            let font_id = *fonts.entry((code, weight.0 as u16)).or_insert_with(|| {
                let family = if code { TERMINAL_FONT_FAMILY } else { UI_FONT_FAMILY };
                self.text_system.resolve_font(&gpui::Font { weight, ..gpui::font(family) })
            });
            let advance = self
                .text_system
                .advance(font_id, px(look.size), ch)
                .map_or(look.size * 0.6, |size| f32::from(size.width));
            line += advance;
            if ch.is_whitespace() {
                longest_word = longest_word.max(word);
                word = 0.0;
            } else {
                word += advance;
            }
        }
        widest_line = widest_line.max(line);
        longest_word = longest_word.max(word);
        (widest_line, longest_word)
    }
}

/// Non-breaking space placeholder reserving room for a 1em inline cube icon plus a small gap
/// right before a slash command name, glued to the name so line wrapping never splits them.
const INLINE_COMMAND_ICON_SPACER: &str = "\u{00A0}\u{00A0}\u{00A0}\u{00A0}\u{00A0}";

fn is_command_left_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | '[' | '{' | '"' | '\'')
}

fn is_command_token_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '/' | ')' | ']' | '}' | '"' | '\'' | ',' | ';' | '!' | '?')
}

/// Replaces known `/command` (and `$command`) references in non-code, non-link prose spans with
/// an inline box-icon placeholder + command name, returning the rewritten `InlineText`, the
/// `InlineIcon`s to paint, and the byte ranges of the command names to tint.
fn decorate_slash_commands(
    text: InlineText,
    commands: &HashSet<String>,
    color: Hsla,
) -> (InlineText, Vec<InlineIcon>, Vec<std::ops::Range<usize>>) {
    if !text.text.contains('/') && !text.text.contains('$') {
        return (text, Vec::new(), Vec::new());
    }

    let original = &text.text;
    let mut new_text = String::with_capacity(original.len());
    let mut new_spans: Vec<InlineSpan> = Vec::with_capacity(text.spans.len());
    let mut icons: Vec<InlineIcon> = Vec::new();
    let mut label_ranges: Vec<std::ops::Range<usize>> = Vec::new();
    let mut offset_map: Vec<(usize, usize)> = vec![(0, 0)];

    let push_span = |spans: &mut Vec<InlineSpan>, range: std::ops::Range<usize>, marks| {
        if range.is_empty() {
            return;
        }
        match spans.last_mut() {
            Some(last) if last.marks == marks && last.range.end == range.start => {
                last.range.end = range.end;
            }
            _ => spans.push(InlineSpan { range, marks }),
        }
    };
    let record_offset = |map: &mut Vec<(usize, usize)>, old: usize, new: usize| {
        if let Some(last) = map.last_mut()
            && last.0 == old
        {
            last.1 = new;
        } else {
            map.push((old, new));
        }
    };

    let icon_path = SharedString::from(IconName::Box.path());
    let mut cursor = 0usize;

    for span in &text.spans {
        if span.range.start > cursor {
            new_text.push_str(&original[cursor..span.range.start]);
            cursor = span.range.start;
            record_offset(&mut offset_map, cursor, new_text.len());
        }
        let slice = &original[span.range.clone()];
        if span.marks.code || span.marks.link {
            let start = new_text.len();
            new_text.push_str(slice);
            push_span(&mut new_spans, start..new_text.len(), span.marks);
            cursor = span.range.end;
            record_offset(&mut offset_map, cursor, new_text.len());
            continue;
        }

        let bytes = slice.as_bytes();
        let mut pos = 0usize;
        let mut copied = 0usize;
        while pos < bytes.len() {
            if matches!(bytes[pos], b'/' | b'$') {
                let global_pos = span.range.start + pos;
                let at_boundary = global_pos == 0
                    || original[..global_pos].chars().next_back().is_some_and(is_command_left_boundary);
                if at_boundary {
                    let name_start = pos + 1;
                    let rest = &slice[name_start..];
                    let raw_end = rest.find(is_command_token_stop).unwrap_or(rest.len());
                    let stopped_at_slash = rest.as_bytes().get(raw_end) == Some(&b'/');
                    if !stopped_at_slash && raw_end > 0 {
                        let mut candidate_end = raw_end;
                        let mut matched_end = None;
                        loop {
                            let candidate = &rest[..candidate_end];
                            if commands.contains(candidate) {
                                matched_end = Some(name_start + candidate_end);
                                break;
                            }
                            match candidate.chars().next_back() {
                                Some('.' | ':') => candidate_end -= 1,
                                _ => break,
                            }
                            if candidate_end == 0 {
                                break;
                            }
                        }
                        if let Some(token_end) = matched_end {
                            if pos > copied {
                                let before_start = new_text.len();
                                new_text.push_str(&slice[copied..pos]);
                                push_span(&mut new_spans, before_start..new_text.len(), span.marks);
                            }
                            let icon_start = new_text.len();
                            record_offset(&mut offset_map, span.range.start + pos, icon_start);
                            new_text.push_str(INLINE_COMMAND_ICON_SPACER);
                            let icon_end = new_text.len();
                            let label_start = icon_end;
                            new_text.push_str(&slice[name_start..token_end]);
                            let label_end = new_text.len();
                            push_span(&mut new_spans, icon_start..label_end, span.marks);
                            icons.push(InlineIcon {
                                range: icon_start..icon_end,
                                path: icon_path.clone(),
                                color,
                            });
                            label_ranges.push(label_start..label_end);
                            copied = token_end;
                            pos = token_end;
                            record_offset(&mut offset_map, span.range.start + token_end, label_end);
                            continue;
                        }
                    }
                }
            }
            let ch = slice[pos..].chars().next().unwrap();
            pos += ch.len_utf8();
        }
        if copied < slice.len() {
            let tail_start = new_text.len();
            new_text.push_str(&slice[copied..]);
            push_span(&mut new_spans, tail_start..new_text.len(), span.marks);
        }
        cursor = span.range.end;
        record_offset(&mut offset_map, cursor, new_text.len());
    }

    if icons.is_empty() {
        return (text, Vec::new(), Vec::new());
    }

    let remap = |old: usize| -> usize {
        match offset_map.binary_search_by_key(&old, |&(o, _)| o) {
            Ok(idx) => offset_map[idx].1,
            Err(idx) => {
                let (o, n) = offset_map[idx.saturating_sub(1)];
                n + (old - o)
            }
        }
    };
    let new_links = text
        .links
        .into_iter()
        .map(|link| InlineLink {
            range: remap(link.range.start)..remap(link.range.end),
            destination: link.destination,
            title: link.title,
        })
        .collect();

    (InlineText { text: new_text, spans: new_spans, links: new_links }, icons, label_ranges)
}

/// Each column's flex track, `(basis, grow)` in designed px: it starts at its longest word and
/// grows by what its other words need, so columns reach their natural widths together once
/// the table fits and short or single-word columns never take more. One extra pixel absorbs
/// shaping that measures a hair wider than the summed advances.
fn column_tracks(natural: &[f32], minimum: &[f32]) -> Vec<(f32, f32)> {
    natural
        .iter()
        .zip(minimum)
        .map(|(&natural, &minimum)| (minimum.ceil() + 1.0, (natural - minimum).max(0.0)))
        .collect()
}

/// A `data:image/…;base64,…` URI as an image GPUI can draw.
fn decode_data_image(uri: &str) -> Option<Image> {
    let (header, payload) = uri.split_once(',')?;
    let mime = header.strip_prefix("data:")?.split(';').next()?.to_ascii_lowercase();
    let format = ImageFormat::from_mime_type(&mime)?;
    let bytes = if header.to_ascii_lowercase().ends_with(";base64") {
        base64::engine::general_purpose::STANDARD.decode(payload.trim()).ok()?
    } else {
        // A plain data URI is percent-encoded (`data:image/svg+xml,%3Csvg…`).
        percent_encoding::percent_decode_str(payload).collect()
    };
    Some(Image::from_bytes(format, bytes))
}

/// The top-level block that holds the heading `anchor` (the reader scrolls to it).
pub fn anchor_block(blocks: &[MarkdownBlock], anchor: &str) -> Option<usize> {
    fn contains(block: &MarkdownBlock, anchor: &str) -> bool {
        match block {
            MarkdownBlock::Heading { anchor: own, .. } => own == anchor,
            MarkdownBlock::Blockquote(blocks) => blocks.iter().any(|block| contains(block, anchor)),
            MarkdownBlock::List { items, .. } => {
                items.iter().any(|item| item.blocks.iter().any(|block| contains(block, anchor)))
            }
            _ => false,
        }
    }
    blocks.iter().position(|block| contains(block, anchor))
}

/// The plain text of a heading-free document for tests and accessibility.
pub fn document_text(blocks: &[MarkdownBlock]) -> String {
    let mut lines = Vec::new();
    for block in blocks {
        match block {
            MarkdownBlock::Paragraph(inlines) | MarkdownBlock::Heading { inlines, .. } => {
                lines.push(model::plain_text(inlines))
            }
            MarkdownBlock::List { items, .. } => {
                for item in items {
                    lines.push(document_text(&item.blocks));
                }
            }
            MarkdownBlock::Blockquote(blocks) => lines.push(document_text(blocks)),
            MarkdownBlock::Code { code, .. } => lines.push(code.trim_end_matches('\n').to_string()),
            MarkdownBlock::Table(table) => {
                for row in std::iter::once(&table.header).chain(&table.rows) {
                    lines.push(
                        row.iter()
                            .filter(|cell| !cell.is_covered())
                            .map(|cell| model::plain_text(&cell.inlines))
                            .collect::<Vec<_>>()
                            .join("\t"),
                    );
                }
            }
            MarkdownBlock::ThematicBreak => {}
            MarkdownBlock::Html(source) => lines.push(source.trim_end_matches('\n').to_string()),
        }
    }
    lines.join("\n")
}

/// Whether `path` names a Markdown file the reader opens (`.md`, `.markdown`).
pub fn is_markdown(path: &Path) -> bool {
    model::is_markdown(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chat_styles_match_the_swift_presets() {
        let (assistant, user) = (MarkdownStyle::ASSISTANT, MarkdownStyle::USER);
        assert_eq!(assistant.font_size, 14.0);
        assert_eq!(assistant.foreground_alpha, 0.9);
        assert_eq!(
            (assistant.line_breaks, user.line_breaks, user.uses_message_foreground),
            (false, true, true)
        );
        assert_eq!(MarkdownStyle::THOUGHT.foreground_alpha, 0.8);
        assert_eq!(MarkdownStyle::ASSISTANT.block_margin(), 10.0);
        assert_eq!(MarkdownStyle::READER.font_size * MarkdownStyle::READER.line_height, 26.0);
    }

    #[test]
    fn only_web_and_mail_links_go_directly_to_the_external_url_handler() {
        assert!(opens_externally("https://example.com"));
        assert!(opens_externally("HTTP://example.com"));
        assert!(opens_externally("mailto:a@b.c"));
        assert!(!opens_externally("file:///etc/passwd"));
        assert!(!opens_externally("javascript:alert(1)"));
        assert!(!opens_externally("docs/guide.md"));
        assert!(!opens_externally("vscode://open"));
    }

    #[test]
    fn data_images_decode_and_other_schemes_do_not() {
        // A 1×1 PNG.
        let png = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
        assert!(decode_data_image(png).is_some());
        assert!(decode_data_image("data:text/html;base64,PGI+").is_none());
        assert!(decode_data_image("data:image/png;base64").is_none());
        let svg = decode_data_image("data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'/%3E")
            .expect("a percent-encoded SVG");
        assert_eq!(svg.bytes(), b"<svg xmlns='http://www.w3.org/2000/svg'/>");
    }

    #[test]
    fn anchors_are_found_inside_quotes_and_lists() {
        let blocks = model::parse("intro\n\n> # Quoted\n\n- item\n\n  ## Nested\n", false);
        assert_eq!(anchor_block(&blocks, "quoted"), Some(1));
        assert_eq!(anchor_block(&blocks, "nested"), Some(2));
        assert_eq!(anchor_block(&blocks, "missing"), None);
    }

    #[gpui::test]
    fn parsed_text_is_cached_and_streaming_uses_a_bounded_cache(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let text = SharedString::from("# Title\n\nbody");
            let first = parsed(&text, false, false, cx);
            let again = parsed(&text, false, false, cx);
            assert!(Arc::ptr_eq(&first, &again));

            // Concurrent streaming texts stay cached without evicting each other.
            let streamed = SharedString::from("partial **bo");
            let one = parsed(&streamed, false, true, cx);
            let two = parsed(&streamed, false, true, cx);
            assert!(Arc::ptr_eq(&one, &two));
            let longer = SharedString::from("partial **bold**");
            let _ = parsed(&longer, false, true, cx);
            let still_cached = parsed(&streamed, false, true, cx);
            assert!(Arc::ptr_eq(&one, &still_cached));

            // Filling past the rolling limit clears the streaming cache so it stays bounded.
            for i in 0..STREAMING_CACHE_LIMIT {
                let extra = SharedString::from(format!("stream chunk {i}"));
                let _ = parsed(&extra, false, true, cx);
            }
            let after_eviction = parsed(&streamed, false, true, cx);
            assert!(!Arc::ptr_eq(&one, &after_eviction));
        });
    }

    struct Page;

    impl gpui::Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            Markdown::new(
                "page",
                "A [titled](https://example.com \"Example\") link.",
                MarkdownStyle::ASSISTANT,
            )
        }
    }

    struct Report;

    impl gpui::Render for Report {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            Markdown::new(
                "report",
                "[Detailed benchmarks and methodology](file:///tmp/Chat%20Streaming.md)",
                MarkdownStyle::ASSISTANT,
            )
        }
    }

    #[gpui::test]
    fn clicking_a_local_report_in_an_answer_sends_the_file_url_to_the_app(cx: &mut gpui::TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let clicks = Rc::new(RefCell::new(Vec::new()));
        let received = clicks.clone();
        cx.update(|cx| {
            cx.on_action(move |file: &OpenChatFile, _| received.borrow_mut().push(file.0.clone()));
        });
        let (_, cx) = cx.add_window_view(|_, _| Report);
        cx.run_until_parked();
        let at = gpui::point(px(20.0), px(10.0));
        cx.simulate_mouse_move(at, None, Default::default());
        cx.simulate_mouse_down(at, gpui::MouseButton::Left, Default::default());
        cx.simulate_mouse_up(at, gpui::MouseButton::Left, Default::default());
        cx.run_until_parked();
        assert_eq!(&*clicks.borrow(), &["file:///tmp/Chat%20Streaming.md"]);
    }

    struct Table;

    impl gpui::Render for Table {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let table = "| File | Change | Lines |\n|---|---|---|\n\
                         | src/redirect.rs | Keeps the query string when the shop redirects | +2 −1 |\n";
            div().w(px(420.0)).child(Markdown::new("table", table, MarkdownStyle::ASSISTANT))
        }
    }

    #[gpui::test]
    fn a_chat_table_gives_short_columns_their_natural_width_and_keeps_paths_whole(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(soprano_ui::init_for_tests);
        let (_, cx) = cx.add_window_view(|_, _| Table);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let mut cell = |row: usize, column: usize| {
            let selector: &'static str =
                Box::leak(format!("markdown-table-cell-{row}-{column}").into_boxed_str());
            cx.debug_bounds(selector).expect("a table cell")
        };
        let (path, change, lines) = (cell(1, 0), cell(1, 1), cell(1, 2));
        // The path stays whole: its 15 characters (8.4 px each here) and the gap to the next
        // column.
        assert!(path.size.width >= px(15.0 * 8.4 + 12.0), "{path:?}");
        // The prose column takes what the others leave; the counts keep to their width.
        assert!(lines.size.width < px(80.0), "{lines:?}");
        assert!(change.size.width > px(200.0), "{change:?}");
        // Each column lines up with its header.
        assert_eq!(cell(0, 2).left(), lines.left());
        assert_eq!(path.size.width + change.size.width + lines.size.width, px(420.0));
    }

    struct TaskList;

    impl gpui::Render for TaskList {
        fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            // As the chat sets it: the window zoom times its own.
            let zoom = cx.global::<SopranoTheme>().chat_zoom();
            Markdown::new("tasks", "- [x] done", MarkdownStyle::ASSISTANT).scale(zoom)
        }
    }

    #[gpui::test]
    fn a_task_list_check_stays_inside_its_square_at_150_percent_zoom(cx: &mut gpui::TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        cx.update(|cx| SopranoTheme::set_zoom(1.5, cx));
        let (_, cx) = cx.add_window_view(|_, _| TaskList);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let square = cx.debug_bounds("markdown-task-box").expect("the task's square");
        let check = cx.debug_bounds("markdown-task-check").expect("its check");
        // 14 px prose: a 12 px square, a 10 px check, both at 150 %.
        assert_eq!(square.size.width, px(18.0));
        assert_eq!(check.size.width, px(15.0));
        assert!(square.contains(&check.origin) && square.contains(&check.bottom_right()));
    }

    #[gpui::test]
    fn titled_links_draw_and_take_hover(cx: &mut gpui::TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let (_, cx) = cx.add_window_view(|_, _| Page);
        cx.run_until_parked();
        // Hovering the text runs the tooltip machinery without trouble.
        for x in [20.0, 40.0, 60.0] {
            cx.simulate_mouse_move(gpui::point(px(x), px(10.0)), None, Default::default());
            cx.executor().advance_clock(std::time::Duration::from_millis(600));
            cx.run_until_parked();
        }
    }

    #[test]
    fn slash_command_decoration_renders_inline_badges_and_skips_code_paths_and_unknown_words() {
        let commands: HashSet<String> = ["ogmode", "qa"].into_iter().map(String::from).collect();
        let color = gpui::hsla(0.8, 0.5, 0.6, 1.0);

        let parse_para = |src: &str| match model::parse(src, true).into_iter().next() {
            Some(MarkdownBlock::Paragraph(inlines)) => flatten_text(&inlines),
            other => panic!("expected paragraph, got {other:?}"),
        };

        // Mid-message slash command and Codex `$` command with trailing punctuation.
        let (decorated, icons, labels) =
            decorate_slash_commands(parse_para("Bitte im /ogmode und $qa."), &commands, color);
        assert_eq!(
            decorated.text,
            format!("Bitte im {INLINE_COMMAND_ICON_SPACER}ogmode und {INLINE_COMMAND_ICON_SPACER}qa.")
        );
        assert_eq!(icons.len(), 2);
        assert_eq!(icons[0].path.as_ref(), IconName::Box.path());
        assert_eq!(icons[0].color, color);
        assert_eq!(&decorated.text[icons[0].range.clone()], INLINE_COMMAND_ICON_SPACER);
        assert_eq!(&decorated.text[labels[0].clone()], "ogmode");
        assert_eq!(&decorated.text[labels[1].clone()], "qa");

        // Inline code, paths, and unknown commands stay untouched.
        let untouched = parse_para("Check `/ogmode`, /ogmode/file.rs, /health, and $HOME");
        let (after, icons, labels) = decorate_slash_commands(untouched.clone(), &commands, color);
        assert_eq!(after.text, untouched.text);
        assert!(icons.is_empty());
        assert!(labels.is_empty());

        // Links following a slash command keep accurate byte ranges after replacement.
        let (linked, icons, labels) =
            decorate_slash_commands(parse_para("/ogmode see [docs](https://example.com)"), &commands, color);
        assert_eq!(icons.len(), 1);
        assert_eq!(&linked.text[labels[0].clone()], "ogmode");
        assert_eq!(linked.links.len(), 1);
        assert_eq!(&linked.text[linked.links[0].range.clone()], "docs");
    }

    struct UserCommandBubble;

    impl gpui::Render for UserCommandBubble {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let commands: Arc<HashSet<String>> = Arc::new(["ogmode".to_owned()].into_iter().collect());
            div().w(px(420.0)).child(
                Markdown::new("user-cmd", "Bitte im /ogmode", MarkdownStyle::USER)
                    .shrink_to_fit(true)
                    .slash_commands(commands),
            )
        }
    }

    #[gpui::test]
    fn a_user_bubble_with_an_inline_slash_command_lays_out_and_paints_cleanly(cx: &mut gpui::TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let (_, cx) = cx.add_window_view(|_, _| UserCommandBubble);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
}
