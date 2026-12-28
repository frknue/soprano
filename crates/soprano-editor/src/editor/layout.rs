//! The editor's text geometry, independent of GPUI: lines with tabs expanded to four
//! columns, the rows a viewport shows, and caret motion over the shared buffer.
//!
//! The editor does not wrap (Swift's text container was unbounded horizontally): one buffer
//! line is one row on a fixed 20 px line.

use std::ops::Range;

use soprano_text::EditorDocument;
use unicode_segmentation::UnicodeSegmentation;

/// Columns a tab advances to the next multiple of.
pub const TAB_WIDTH: usize = 4;
/// Space between the gutter and the text, and above the first line (`textContainerInset`).
pub const TEXT_INSET_X: f32 = 12.0;
pub const TEXT_INSET_Y: f32 = 8.0;
/// Herdr's file preview: the terminal font at 12.
pub const FONT_SIZE: f32 = 12.0;
/// The gutter's numbers.
pub const GUTTER_FONT_SIZE: f32 = 11.0;

/// Longest prefix of a single line shaped for display so minified files (e.g. a 200 KB
/// single line) do not freeze frame layout.
pub const MAX_DISPLAY_CHARS: usize = 4096;

/// One buffer line as drawn: its text without the line break, tabs expanded.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayLine {
    pub text: String,
    /// `(buffer offset, display offset)` of every character start, then the line's end.
    stops: Vec<(usize, usize)>,
}

impl DisplayLine {
    /// `raw` is the line's text without its break; offsets are relative to the line start.
    pub fn new(raw: &str) -> Self {
        Self::build(raw, usize::MAX)
    }

    /// Like [`Self::new`], capping the shaped prefix at [`MAX_DISPLAY_CHARS`] characters so
    /// ultra-long minified lines stay responsive.
    pub fn new_capped(raw: &str) -> Self {
        Self::build(raw, MAX_DISPLAY_CHARS)
    }

    fn build(raw: &str, max_chars: usize) -> Self {
        let slice = if raw.len() <= max_chars {
            raw
        } else {
            match raw.char_indices().nth(max_chars) {
                Some((end, _)) => &raw[..end],
                None => raw,
            }
        };
        let mut text = String::with_capacity(slice.len());
        let mut stops = Vec::with_capacity(slice.len() + 1);
        let mut column = 0;
        for (offset, character) in slice.char_indices() {
            stops.push((offset, text.len()));
            if character == '\t' {
                let spaces = TAB_WIDTH - column % TAB_WIDTH;
                text.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
            } else {
                text.push(character);
                column += 1;
            }
        }
        stops.push((slice.len(), text.len()));
        Self { text, stops }
    }

    /// The display offset of buffer offset `offset` (clamped to the line).
    pub fn display_offset(&self, offset: usize) -> usize {
        match self.stops.binary_search_by_key(&offset, |(buffer, _)| *buffer) {
            Ok(index) => self.stops[index].1,
            Err(index) => self.stops[index.saturating_sub(1).min(self.stops.len() - 1)].1,
        }
    }

    /// The buffer offset whose character starts nearest `display` (inside a tab: its start
    /// or end, whichever is closer).
    pub fn buffer_offset(&self, display: usize) -> usize {
        match self.stops.binary_search_by_key(&display, |(_, shown)| *shown) {
            Ok(index) => self.stops[index].0,
            Err(index) if index >= self.stops.len() => self.stops[self.stops.len() - 1].0,
            Err(index) => {
                let (before, after) = (self.stops[index.saturating_sub(1)], self.stops[index]);
                if display - before.1 <= after.1 - display { before.0 } else { after.0 }
            }
        }
    }

    /// Display columns of the line.
    pub fn columns(&self) -> usize {
        self.text.chars().count()
    }

    /// The column of display offset `display`.
    pub fn column_of(&self, display: usize) -> usize {
        self.text[..display.min(self.text.len())].chars().count()
    }

    /// The display offset of column `column` (clamped to the line).
    pub fn offset_of_column(&self, column: usize) -> usize {
        self.text.char_indices().nth(column).map_or(self.text.len(), |(offset, _)| offset)
    }
}

/// Buffer line `row` of `document`: its byte range without the line break, and its text.
pub fn line(document: &EditorDocument, row: usize) -> (Range<usize>, String) {
    let rope = document.rope();
    if row >= rope.len_lines() {
        let end = rope.len_bytes();
        return (end..end, String::new());
    }
    let start = rope.line_to_byte(row);
    let mut text = rope.line(row).to_string();
    while text.ends_with('\n') || text.ends_with('\r') {
        text.pop();
    }
    (start..start + text.len(), text)
}

/// The rows a viewport `height` tall shows when scrolled down by `scroll_y`, with one row of
/// overdraw either side: never past the document's rows, so nothing is drawn outside them.
pub fn visible_rows(scroll_y: f32, height: f32, line_height: f32, line_count: usize) -> Range<usize> {
    if line_count == 0 || line_height <= 0.0 || height <= 0.0 {
        return 0..0;
    }
    let first = ((scroll_y - TEXT_INSET_Y) / line_height).floor().max(0.0) as usize;
    let last = ((scroll_y - TEXT_INSET_Y + height) / line_height).ceil().max(0.0) as usize + 1;
    first.min(line_count)..last.min(line_count)
}

/// The height of the whole text, insets included.
pub fn content_height(line_count: usize, line_height: f32) -> f32 {
    line_count.max(1) as f32 * line_height + TEXT_INSET_Y * 2.0
}

// MARK: - Scroll bar and drag scrolling

/// The vertical scroll bar's geometry (Herdr's: a 6 px thumb in a 16 px lane, 48 px long at
/// least), in pixels along the track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollbarGeometry {
    /// The track's top and length (the viewport's).
    pub track_top: f32,
    pub track_length: f32,
    /// How far the content scrolls (content height − viewport height).
    pub max_scroll: f32,
}

/// The scroll bar's minimum thumb length.
pub const MINIMUM_THUMB: f32 = 48.0;

impl ScrollbarGeometry {
    /// Shows only when the content is taller than the viewport.
    pub fn new(track_top: f32, track_length: f32, max_scroll: f32) -> Option<Self> {
        (max_scroll > 0.0 && track_length > 0.0).then_some(Self { track_top, track_length, max_scroll })
    }

    pub fn thumb_length(&self) -> f32 {
        let content = self.track_length + self.max_scroll;
        (self.track_length * self.track_length / content).max(MINIMUM_THUMB).min(self.track_length)
    }

    /// The thumb's top at `scroll`.
    pub fn thumb_top(&self, scroll: f32) -> f32 {
        let travel = self.track_length - self.thumb_length();
        self.track_top + travel * (scroll / self.max_scroll).clamp(0.0, 1.0)
    }

    /// The scroll that puts the thumb's top at `thumb_top` (dragging the thumb).
    pub fn scroll_for_thumb_top(&self, thumb_top: f32) -> f32 {
        let travel = self.track_length - self.thumb_length();
        if travel <= 0.0 {
            return 0.0;
        }
        ((thumb_top - self.track_top) / travel * self.max_scroll).clamp(0.0, self.max_scroll)
    }

    /// A click in the track outside the thumb: one page toward the click, as NSScroller's
    /// default "jump to the next page" does.
    pub fn page_toward(&self, scroll: f32, y: f32) -> f32 {
        let top = self.thumb_top(scroll);
        let page = self.track_length;
        if y < top {
            (scroll - page).max(0.0)
        } else if y > top + self.thumb_length() {
            (scroll + page).min(self.max_scroll)
        } else {
            scroll
        }
    }

    pub fn thumb_contains(&self, scroll: f32, y: f32) -> bool {
        let top = self.thumb_top(scroll);
        y >= top && y <= top + self.thumb_length()
    }
}

/// While a drag selection is outside the visible area: how far to scroll this tick, the
/// pointer's distance past the edge (negative above or left, positive below or right).
pub fn edge_scroll(position: f32, start: f32, end: f32) -> f32 {
    if position < start {
        position - start
    } else if position > end {
        position - end
    } else {
        0.0
    }
}

// MARK: - Motion

/// The character boundary before `offset`.
pub fn previous_boundary(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].grapheme_indices(true).next_back().map_or(0, |(index, _)| index)
}

/// The character boundary after `offset`.
pub fn next_boundary(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    text[offset..].graphemes(true).next().map_or(text.len(), |grapheme| offset + grapheme.len())
}

/// ⌥←: the start of the word at or before `offset`.
pub fn word_start(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    let mut result = 0;
    for (index, word) in text[..offset].split_word_bound_indices() {
        if word.chars().any(char::is_alphanumeric) {
            result = index;
        }
    }
    result
}

/// ⌥→: the end of the word at or after `offset`.
pub fn word_end(text: &str, offset: usize) -> usize {
    let offset = offset.min(text.len());
    for (index, word) in text[offset..].split_word_bound_indices() {
        if word.chars().any(char::is_alphanumeric) {
            return offset + index + word.len();
        }
    }
    text.len()
}

/// A double click: the word (or run of other characters) around `offset`.
pub fn word_range(text: &str, offset: usize) -> Range<usize> {
    let offset = offset.min(text.len());
    for (index, word) in text.split_word_bound_indices() {
        let range = index..index + word.len();
        if range.contains(&offset) || (offset == text.len() && range.end == offset) {
            return range;
        }
    }
    offset..offset
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_expand_to_the_next_multiple_of_four_columns() {
        let line = DisplayLine::new("a\tb\t\tc");
        assert_eq!(line.text, "a   b       c");
        assert_eq!(line.display_offset(1), 1);
        assert_eq!(line.display_offset(2), 4);
        assert_eq!(line.display_offset(4), 8);
        assert_eq!(line.display_offset(6), 13);
        assert_eq!(line.buffer_offset(2), 1);
        assert_eq!(line.buffer_offset(3), 2);
        assert_eq!(line.buffer_offset(99), 6);
        assert_eq!(line.columns(), 13);
    }

    #[test]
    fn display_offsets_follow_multibyte_characters() {
        let line = DisplayLine::new("é\tx");
        assert_eq!(line.text, "é   x");
        assert_eq!(line.display_offset(2), 2);
        assert_eq!(line.display_offset(3), 5);
        assert_eq!(line.column_of(5), 4);
        assert_eq!(line.offset_of_column(4), 5);
    }

    /// `GutterRulerTests`: the gutter draws numbers only for rows that exist and that the
    /// viewport shows, so nothing paints above or below it.
    #[test]
    fn the_gutter_only_lays_out_rows_inside_the_viewport() {
        // 40 lines of 20 px, a 200 px viewport scrolled 100 px down.
        let rows = visible_rows(100.0, 200.0, 20.0, 40);
        assert_eq!(rows, 4..16);
        assert!(rows.end <= 40);
        // Past the end, nothing.
        assert!(visible_rows(2000.0, 200.0, 20.0, 40).is_empty());
        // A short file stops at its last line.
        assert_eq!(visible_rows(0.0, 500.0, 20.0, 3), 0..3);
        assert_eq!(content_height(40, 20.0), 816.0);
    }

    #[test]
    fn the_scroll_bar_thumb_tracks_and_drives_the_scroll() {
        // A 200 px viewport over 1000 px of content.
        let bar = ScrollbarGeometry::new(0.0, 200.0, 800.0).expect("content overflows");
        assert_eq!(bar.thumb_length(), 48.0);
        assert_eq!(bar.thumb_top(0.0), 0.0);
        assert_eq!(bar.thumb_top(800.0), 152.0);
        assert_eq!(bar.thumb_top(400.0), 76.0);
        // Dragging the thumb to the middle of its travel scrolls halfway.
        assert_eq!(bar.scroll_for_thumb_top(76.0), 400.0);
        assert_eq!(bar.scroll_for_thumb_top(-20.0), 0.0);
        assert_eq!(bar.scroll_for_thumb_top(500.0), 800.0);
        // Clicking the track pages toward the click.
        assert_eq!(bar.page_toward(0.0, 150.0), 200.0);
        assert_eq!(bar.page_toward(400.0, 10.0), 200.0);
        assert_eq!(bar.page_toward(400.0, 90.0), 400.0);
        assert!(bar.thumb_contains(400.0, 90.0));
        assert!(ScrollbarGeometry::new(0.0, 200.0, 0.0).is_none());
    }

    #[test]
    fn a_drag_past_the_edge_scrolls_by_the_distance_past_it() {
        assert_eq!(edge_scroll(-30.0, 0.0, 400.0), -30.0);
        assert_eq!(edge_scroll(450.0, 0.0, 400.0), 50.0);
        assert_eq!(edge_scroll(200.0, 0.0, 400.0), 0.0);
    }

    #[test]
    fn word_motion_skips_punctuation_and_spaces() {
        let text = "let value = foo(bar)";
        assert_eq!(word_end(text, 0), 3);
        assert_eq!(word_end(text, 3), 9);
        assert_eq!(word_start(text, 9), 4);
        assert_eq!(word_start(text, 4), 0);
        assert_eq!(word_range(text, 6), 4..9);
        assert_eq!(previous_boundary("aé", 3), 1);
        assert_eq!(next_boundary("aé", 1), 3);
    }
}
