//! What an errata request shows the model: for each fact, the part of the document it was read from (RC-073), placed so that it holds
//! the names the fact carries where the chunk has them (RC-075).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use utopia_store::names::is_latin_word;
use uuid::Uuid;

/// One place a fact was read from in this document: the chunk, its position, its text, the fact's quote in it, and the names the
/// request lists the fact under (its subject and, when the object is a thing, its object)
pub struct Evidence {
    pub fact_id: Uuid,
    pub chunk_id: Uuid,
    pub seq: i32,
    pub text: String,
    pub quote: Option<String>,
    pub names: Vec<String>,
}

/// What a request shows the model
#[derive(Debug, PartialEq, Eq)]
pub struct RequestText {
    pub text: String,
    /// The chunks of `unoffered` this request shows any text of, in document order
    pub offered: Vec<Uuid>,
    /// The part of `text` that comes from `offered` chunks: what additions may quote besides the facts' own parts
    pub new_text: String,
}

/// A live chunk of the document that no earlier request offered for additions, in document order
pub struct Unoffered {
    pub chunk_id: Uuid,
    pub seq: i32,
    pub text: String,
}

pub fn request_text(
    evidence: &[Evidence],
    unoffered: &[Unoffered],
    room: usize,
    part_chars: usize,
) -> RequestText {
    let unoffered_ids: HashSet<Uuid> = unoffered.iter().map(|chunk| chunk.chunk_id).collect();
    let is_new = |chunk_id: &Uuid| unoffered_ids.contains(chunk_id);
    let parts = shown_parts(evidence, unoffered, room, part_chars);
    let mut offered: Vec<Uuid> = parts
        .iter()
        .map(|(chunk_id, _)| *chunk_id)
        .filter(is_new)
        .collect();
    offered.dedup();
    RequestText {
        text: join_parts(parts.iter()),
        new_text: join_parts(parts.iter().filter(|(chunk_id, _)| is_new(chunk_id))),
        offered,
    }
}

fn join_parts<'a>(parts: impl Iterator<Item = &'a (Uuid, String)>) -> String {
    parts
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n…\n")
}

fn shown_parts(
    evidence: &[Evidence],
    unoffered: &[Unoffered],
    room: usize,
    part_chars: usize,
) -> Vec<(Uuid, String)> {
    let shown = one_part_per_fact(evidence);
    let mut windows: Vec<Window> = shown
        .iter()
        .flat_map(|item| {
            ranges_for_fact(item, part_chars)
                .into_iter()
                .map(|range| Window {
                    chunk_id: item.chunk_id,
                    seq: item.seq,
                    text: &item.text,
                    range,
                })
        })
        .collect();
    windows.sort_by_key(document_order);
    let mut windows = merge_touching(windows);
    let room_left = room.saturating_sub(windows.iter().map(|window| window.range.len()).sum());
    let with_evidence: HashSet<Uuid> = evidence.iter().map(|item| item.chunk_id).collect();
    let fillers = unoffered
        .iter()
        .filter(|chunk| !with_evidence.contains(&chunk.chunk_id))
        .map(whole_chunk);
    windows.extend(fit_to_room(fillers, room_left));
    windows.sort_by_key(document_order);
    windows
        .iter()
        .map(|window| {
            let Range { start, end } = window.range;
            (
                window.chunk_id,
                window.text.chars().skip(start).take(end - start).collect(),
            )
        })
        .collect()
}

/// A character range of one chunk's text
struct Window<'a> {
    chunk_id: Uuid,
    seq: i32,
    text: &'a str,
    range: Range<usize>,
}

fn document_order(window: &Window) -> (i32, Uuid, usize) {
    (window.seq, window.chunk_id, window.range.start)
}

fn whole_chunk(chunk: &Unoffered) -> Window<'_> {
    Window {
        chunk_id: chunk.chunk_id,
        seq: chunk.seq,
        text: &chunk.text,
        range: 0..chunk.text.chars().count(),
    }
}

fn fit_to_room<'a>(fillers: impl Iterator<Item = Window<'a>>, room: usize) -> Vec<Window<'a>> {
    let mut room_left = room;
    fillers
        .map_while(|mut filler| {
            (room_left > 0).then(|| {
                filler.range.end = filler.range.end.min(room_left);
                room_left -= filler.range.len();
                filler
            })
        })
        .collect()
}

fn merge_touching(windows: Vec<Window>) -> Vec<Window> {
    let mut merged: Vec<Window> = Vec::new();
    for window in windows {
        match merged.last_mut() {
            Some(last)
                if last.chunk_id == window.chunk_id && window.range.start <= last.range.end =>
            {
                last.range.end = last.range.end.max(window.range.end);
            }
            _ => merged.push(window),
        }
    }
    merged
}

fn quote_byte(evidence: &Evidence) -> Option<usize> {
    let quote = evidence.quote.as_deref()?;
    evidence.text.find(quote)
}

/// The first part that holds the fact's quote, else its first part, by document position
fn one_part_per_fact(evidence: &[Evidence]) -> Vec<&Evidence> {
    let mut by_seq: Vec<&Evidence> = evidence.iter().collect();
    by_seq.sort_by_key(|item| item.seq);
    let mut chosen: HashMap<Uuid, &Evidence> = HashMap::new();
    for item in by_seq {
        let kept = chosen.entry(item.fact_id).or_insert(item);
        if quote_byte(kept).is_none() && quote_byte(item).is_some() {
            *kept = item;
        }
    }
    chosen.into_values().collect()
}

/// The fact's quote in its chunk as a character range; the chunk's start when the quote is not found
fn quote_range(evidence: &Evidence) -> Range<usize> {
    let quote = evidence.quote.as_deref().unwrap_or_default();
    match quote_byte(evidence) {
        Some(byte) => {
            let start = evidence.text[..byte].chars().count();
            start..start + quote.chars().count()
        }
        None => 0..0,
    }
}

/// A window of at most `part_chars` characters with `range` in its middle, kept inside a text of `chars` characters
fn window_around(range: &Range<usize>, part_chars: usize, chars: usize) -> Range<usize> {
    let margin = part_chars.saturating_sub(range.len()) / 2;
    let start = range.start.saturating_sub(margin);
    start..(start + part_chars).min(chars)
}

/// Where `name` occurs in `text` as a name of its own, ASCII case ignored, as character ranges. An occurrence inside a longer
/// Latin word or identifier (`FR-7` in `FR-70` or `FR-7.1`, `finding` in `REVIEW_FINDINGS`) is not one; Han text has no such edges
fn occurrences(text: &str, name: &str) -> Vec<Range<usize>> {
    let (hay, needle) = (text.as_bytes(), name.as_bytes());
    let (Some(first), Some(last)) = (name.chars().next(), name.chars().next_back()) else {
        return Vec::new();
    };
    let name_chars = name.chars().count();
    let joins =
        |edge: char, beside: Option<char>| is_latin_word(edge) && beside.is_some_and(is_latin_word);
    // A number goes on after a hyphen or a dot: `FR-7-1`, `FR-7.1`
    let goes_on = |after: &str| {
        let mut next = after.chars();
        joins(last, next.next())
            || (last.is_ascii_digit()
                && after.starts_with(['-', '.'])
                && next.next().is_some_and(|c| c.is_ascii_digit()))
    };
    let mut found = Vec::new();
    let mut before = None;
    for (at_char, (at, here)) in text.char_indices().enumerate() {
        let matches = hay.len() - at >= needle.len()
            && hay[at..at + needle.len()].eq_ignore_ascii_case(needle);
        if matches && !joins(first, before) && !goes_on(&text[at + needle.len()..]) {
            found.push(at_char..at_char + name_chars);
        }
        before = Some(here);
    }
    found
}

fn distance(from: &Range<usize>, to: &Range<usize>) -> usize {
    if to.end <= from.start {
        from.start - to.end
    } else {
        to.start.saturating_sub(from.end)
    }
}

/// For each of the fact's names the chunk has: its occurrence nearest to the quote
fn names_near(evidence: &Evidence, quote: &Range<usize>) -> Vec<Range<usize>> {
    let mut near: Vec<Range<usize>> = Vec::new();
    for name in &evidence.names {
        let nearest = occurrences(&evidence.text, name.trim())
            .into_iter()
            .min_by_key(|at| distance(quote, at));
        if let Some(nearest) = nearest.filter(|at| !near.contains(at)) {
            near.push(nearest);
        }
    }
    near
}

fn holds(window: &Range<usize>, at: &Range<usize>) -> bool {
    window.start <= at.start && at.end <= window.end
}

/// Parts of their own are given to two names at most, so the quote keeps half of the room
const NAME_PARTS: usize = 2;

/// The character ranges of its chunk one fact is shown, at most `part_chars` characters in all: the window around its quote. When
/// that window misses a name of the fact the chunk has, one window holds the quote and each name's occurrence nearest to it; when
/// they do not fit in one window, a name the quote's window does not hold gets a part of its own, a quarter of `part_chars` from
/// where it starts, and the quote keeps the rest (RC-075)
fn ranges_for_fact(evidence: &Evidence, part_chars: usize) -> Vec<Range<usize>> {
    let chars = evidence.text.chars().count();
    let quote = quote_range(evidence);
    let around_quote = window_around(&quote, part_chars, chars);
    let names = names_near(evidence, &quote);
    if names.iter().all(|at| holds(&around_quote, at)) {
        return vec![around_quote];
    }
    let needed = names.iter().fold(quote.clone(), |all, at| {
        all.start.min(at.start)..all.end.max(at.end)
    });
    if needed.len() <= part_chars {
        return vec![window_around(&needed, part_chars, chars)];
    }
    let name_chars = part_chars / 4;
    let names: Vec<Range<usize>> = names
        .into_iter()
        .filter(|at| at.len() <= name_chars)
        .collect();
    // The quote's window gives up a part for each name it does not hold; a smaller window may hold fewer names, so it is
    // tried again until the names outside it have their parts
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for parts in 0..=NAME_PARTS {
        let around = window_around(&quote, part_chars - parts * name_chars, chars);
        let outside: Vec<&Range<usize>> = names
            .iter()
            .filter(|at| !holds(&around, at))
            .take(NAME_PARTS)
            .collect();
        if outside.len() <= parts || parts == NAME_PARTS {
            ranges = outside
                .into_iter()
                .map(|at| at.start..(at.start + name_chars).min(chars))
                .collect();
            ranges.push(around);
            break;
        }
    }
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    // A name's part that overlaps the quote's window leaves room: the quote is shown that much further
    let spare = part_chars.saturating_sub(merged.iter().map(Range::len).sum());
    if let Some(at) = merged.iter().position(|range| range.contains(&quote.start)) {
        let limit = merged.get(at + 1).map_or(chars, |next| next.start);
        merged[at].end = (merged[at].end + spare).min(limit);
    }
    merged
}

#[cfg(test)]
#[path = "errata_text_tests.rs"]
mod tests;
