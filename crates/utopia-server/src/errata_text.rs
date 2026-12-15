//! What an errata request shows the model: for each fact, the part of the document it was read from (RC-073).

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use uuid::Uuid;

/// One place a fact was read from in this document: the chunk, its position, its text, and the fact's quote in it
pub struct Evidence {
    pub fact_id: Uuid,
    pub chunk_id: Uuid,
    pub seq: i32,
    pub text: String,
    pub quote: Option<String>,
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
        .map(|item| Window {
            chunk_id: item.chunk_id,
            seq: item.seq,
            text: &item.text,
            range: window_around_quote(item, part_chars),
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

fn window_around_quote(evidence: &Evidence, part_chars: usize) -> Range<usize> {
    let Evidence { text, quote, .. } = evidence;
    let quote = quote.as_deref().unwrap_or_default();
    let quote_start = quote_byte(evidence).map_or(0, |byte| text[..byte].chars().count());
    let margin = part_chars.saturating_sub(quote.chars().count()) / 2;
    let start = quote_start.saturating_sub(margin);
    start..(start + part_chars).min(text.chars().count())
}

#[cfg(test)]
#[path = "errata_text_tests.rs"]
mod tests;
