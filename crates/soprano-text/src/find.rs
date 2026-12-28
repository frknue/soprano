//! Find in the editor (⌘F / ⌘G / ⇧⌘G): case-insensitive "contains" matching, as the
//! editor's find bar is configured (NSTextFinder's default "Ignore Case", "Contains").
//! Ranges are UTF-8 byte ranges of the searched text; next and previous wrap around.

use std::ops::Range;

/// Every non-overlapping match of `query` in `text`, in order. An empty query matches nothing.
pub fn find_all(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    if query.is_ascii() {
        let needle = query.as_bytes();
        let mut from = 0;
        while let Some(found) = match_ascii_at_or_after(text.as_bytes(), needle, from) {
            from = found.end;
            matches.push(found);
        }
        return matches;
    }
    let folded: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let mut from = 0;
    while let Some(found) = match_folded_at_or_after(text, &folded, from) {
        from = found.end;
        matches.push(found);
    }
    matches
}

/// The first match starting at or after `from`, wrapping to the start of the text.
pub fn find_next(text: &str, query: &str, from: usize) -> Option<Range<usize>> {
    if query.is_empty() {
        return None;
    }
    let from = from.min(text.len());
    if query.is_ascii() {
        let needle = query.as_bytes();
        return match_ascii_at_or_after(text.as_bytes(), needle, from)
            .or_else(|| match_ascii_at_or_after(text.as_bytes(), needle, 0));
    }
    let folded: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    match_folded_at_or_after(text, &folded, from).or_else(|| match_folded_at_or_after(text, &folded, 0))
}

/// The last match ending at or before `before`, wrapping to the end of the text.
pub fn find_previous(text: &str, query: &str, before: usize) -> Option<Range<usize>> {
    if query.is_empty() {
        return None;
    }
    let before = before.min(text.len());
    if query.is_ascii() {
        let needle = query.as_bytes();
        return match_ascii_ending_at_or_before(text.as_bytes(), needle, before)
            .or_else(|| match_ascii_ending_at_or_before(text.as_bytes(), needle, text.len()));
    }
    let folded: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    match_folded_ending_at_or_before(text, &folded, before)
        .or_else(|| match_folded_ending_at_or_before(text, &folded, text.len()))
}

fn match_ascii_at_or_after(haystack: &[u8], needle: &[u8], from: usize) -> Option<Range<usize>> {
    if haystack.len() < needle.len() || from > haystack.len() - needle.len() {
        return None;
    }
    let first = needle[0];
    let limit = haystack.len() - needle.len();
    for start in from..=limit {
        if haystack[start].eq_ignore_ascii_case(&first)
            && haystack[start..start + needle.len()].eq_ignore_ascii_case(needle)
        {
            return Some(start..start + needle.len());
        }
    }
    None
}

fn match_ascii_ending_at_or_before(haystack: &[u8], needle: &[u8], before: usize) -> Option<Range<usize>> {
    if before < needle.len() || haystack.len() < needle.len() {
        return None;
    }
    let first = needle[0];
    let max_start = before.min(haystack.len()) - needle.len();
    for start in (0..=max_start).rev() {
        if haystack[start].eq_ignore_ascii_case(&first)
            && haystack[start..start + needle.len()].eq_ignore_ascii_case(needle)
        {
            return Some(start..start + needle.len());
        }
    }
    None
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn match_folded_at(slice: &str, folded: &[char]) -> Option<usize> {
    let mut wanted = folded.iter();
    let mut end = 0;
    for character in slice.chars() {
        for lower in character.to_lowercase() {
            if wanted.next() != Some(&lower) {
                return None;
            }
        }
        end += character.len_utf8();
        if wanted.len() == 0 {
            return Some(end);
        }
    }
    None
}

fn match_folded_at_or_after(text: &str, folded: &[char], from: usize) -> Option<Range<usize>> {
    let base = ceil_char_boundary(text, from);
    let tail = &text[base..];
    tail.char_indices().find_map(|(rel, _)| {
        let len = match_folded_at(&tail[rel..], folded)?;
        Some(base + rel..base + rel + len)
    })
}

fn match_folded_ending_at_or_before(text: &str, folded: &[char], before: usize) -> Option<Range<usize>> {
    let limit = floor_char_boundary(text, before);
    let prefix = &text[..limit];
    prefix.char_indices().rev().find_map(|(start, _)| {
        let len = match_folded_at(&prefix[start..], folded)?;
        Some(start..start + len)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_ignores_case_and_returns_byte_ranges() {
        let text = "Let a = 1\nlet B = 2\nLET";
        assert_eq!(find_all(text, "let"), [0..3, 10..13, 20..23]);
        assert_eq!(find_all("Grüße GRÜSSE grüße", "GRÜẞE"), [0..7, 16..23]);
        assert_eq!(find_all("Grüße GRÜßE", "grüße"), [0..7, 8..15]);
        assert!(find_all(text, "").is_empty());
    }

    #[test]
    fn next_and_previous_wrap_around_the_text() {
        let text = "one two one two";
        assert_eq!(find_next(text, "two", 0), Some(4..7));
        assert_eq!(find_next(text, "two", 5), Some(12..15));
        assert_eq!(find_next(text, "two", 13), Some(4..7));
        assert_eq!(find_previous(text, "one", 8), Some(0..3));
        assert_eq!(find_previous(text, "one", 2), Some(8..11));
        assert_eq!(find_next(text, "three", 0), None);
    }

    #[test]
    fn non_ascii_backward_and_multi_match_search_respect_byte_boundaries() {
        let text = "Grüße GRÜSSE grüße";
        assert_eq!(find_previous(text, "GRÜẞE", 10), Some(0..7));
        assert_eq!(find_previous(text, "GRÜẞE", 0), Some(16..23));
        assert_eq!(find_previous(text, "GRÜẞE", 23), Some(16..23));
        // Mid-character `from` / `before` offsets clamp cleanly without panicking.
        assert_eq!(find_next(text, "grüße", 3), Some(16..23));
        assert_eq!(find_previous(text, "grüße", 19), Some(0..7));
    }
}
