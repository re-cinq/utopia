//! Teams / WebVTT subtitles → speaking turns.
//!
//! Same rules as a recording transcript (see [`crate::transcript`]): speakers are written into the body text, times stay only in the anchor,
//! and the origin is transcribed with no model. Speakers keep the real names from the subtitles; a cue without a `<v>` tag gets no prefix.

use crate::reading::{Reading, Turns};
use crate::Unreadable;

pub fn reading(bytes: &[u8]) -> anyhow::Result<Reading> {
    let decoded = crate::decode_text(bytes).replace("\r\n", "\n");
    let mut turns = Turns::new(None, str::to_string);
    let timed_blocks = decoded.split("\n\n").filter_map(|block| {
        let mut lines = block.lines().skip_while(|line| !line.contains("-->"));
        let timing = lines.next()?;
        Some((timing, lines.collect::<Vec<_>>().join(" ")))
    });
    for (index, (timing, payload)) in timed_blocks.enumerate() {
        let (start_ms, end_ms) = cue_times(index + 1, timing)?;
        let (speaker, said) = voice(&payload);
        if said.is_empty() {
            continue;
        }
        turns.push(speaker, &said, start_ms, end_ms);
    }
    turns
        .finish()
        .ok_or_else(|| Unreadable("No speech was found in this transcript".into()).into())
}

fn voice(payload: &str) -> (Option<String>, String) {
    let tagged = payload
        .strip_prefix("<v")
        .and_then(|rest| rest.split_once('>'));
    let Some((tag, spoken)) = tagged else {
        return (None, plain_text(payload));
    };
    let name = tag.split_once(' ').map_or("", |(_, name)| name);
    let name = plain_text(name);
    ((!name.is_empty()).then_some(name), plain_text(spoken))
}

fn plain_text(markup: &str) -> String {
    crate::mineru::without_nul(&decode_entities(&strip_tags(markup)))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_tags(markup: &str) -> String {
    let mut inside_tag = false;
    markup
        .chars()
        .filter(|&ch| match ch {
            '<' => {
                inside_tag = true;
                false
            }
            '>' if inside_tag => {
                inside_tag = false;
                false
            }
            _ => !inside_tag,
        })
        .collect()
}

fn decode_entities(text: &str) -> String {
    let mut decoded = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        decoded.push_str(&rest[..at]);
        let candidate = &rest[at..];
        let entity = candidate
            .find(';')
            .and_then(|end| Some((entity_text(&candidate[1..end])?, end)));
        match entity {
            Some((replacement, end)) => {
                decoded.push_str(&replacement);
                rest = &candidate[end + 1..];
            }
            None => {
                decoded.push('&');
                rest = &candidate[1..];
            }
        }
    }
    decoded.push_str(rest);
    decoded
}

fn entity_text(name: &str) -> Option<String> {
    let named = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "lrm" | "rlm" => "",
        _ => return numeric_entity(name),
    };
    Some(named.to_string())
}

fn numeric_entity(name: &str) -> Option<String> {
    let digits = name.strip_prefix('#')?;
    let code = match digits.strip_prefix(['x', 'X']) {
        Some(hex) => u32::from_str_radix(hex, 16),
        None => digits.parse(),
    };
    char::from_u32(code.ok()?).map(String::from)
}

fn cue_times(number: usize, timing: &str) -> anyhow::Result<(u64, u64)> {
    let invalid = || Unreadable(format!("Invalid cue timing: {timing}"));
    let (start, rest) = timing.split_once("-->").ok_or_else(invalid)?;
    let end = rest.split_whitespace().next().ok_or_else(invalid)?;
    let start_ms = clock_ms(start.trim()).ok_or_else(invalid)?;
    let end_ms = clock_ms(end).ok_or_else(invalid)?;
    if end_ms < start_ms {
        return Err(Unreadable(format!("Cue {number} ends before it starts: {timing}")).into());
    }
    Ok((start_ms, end_ms))
}

fn clock_ms(clock: &str) -> Option<u64> {
    let (whole, millis) = clock.split_once('.')?;
    let seconds = whole.split(':').try_fold(0u64, |total, part| {
        total
            .checked_mul(60)?
            .checked_add(part.parse::<u64>().ok()?)
    })?;
    seconds
        .checked_mul(1000)?
        .checked_add(millis.parse::<u64>().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_vtt_reads_as_speaker_turns_without_cue_ids_or_times() {
        let vtt = "WEBVTT\n\n\
7a75a5bd-1ea8-451e-889a-eba94ecef166/6-0\n00:00:06.548 --> 00:00:07.308\n<v Jan Stoffregen>Morning.</v>\n\n\
7a75a5bd-1ea8-451e-889a-eba94ecef166/7-0\n00:00:08.108 --> 00:00:09.308\n<v Jan Stoffregen>Hello.</v>\n\n\
7a75a5bd-1ea8-451e-889a-eba94ecef166/8-0\n00:00:11.468 --> 00:00:12.108\n<v Manuel Fuss>Good morning.</v>\n";
        let r = reading(vtt.as_bytes()).unwrap();
        assert_eq!(
            r.text,
            "Jan Stoffregen: Morning. Hello.\n\nManuel Fuss: Good morning."
        );
        assert_eq!(r.segments.len(), 1);
        assert_eq!(r.segments[0].range, 0..r.text.len());
    }

    #[test]
    fn cues_without_voice_tags_read_without_prefix() {
        let vtt = "WEBVTT\n\n\
00:00:01.000 --> 00:00:02.500\nWe ship in Q3.\n\n\
00:00:03.000 --> 00:00:04.200\nThen we review.\n";
        let r = reading(vtt.as_bytes()).unwrap();
        assert_eq!(r.text, "We ship in Q3. Then we review.");
        let pieces = r.chunk(300);
        assert_eq!(pieces.len(), 1);
        assert_eq!(
            pieces[0].provenance.anchor,
            Some(json!({ "start_ms": 1000, "end_ms": 4200, "speaker": [] }))
        );
    }

    #[test]
    fn entities_and_inline_tags_are_decoded() {
        let vtt = "WEBVTT\n\n\
00:00:01.000 --> 00:00:02.000\n<v Markus Ri&#223;mann><i>Fish</i> &amp; <c.loud>chips</c> &lt;now&gt;</v>\n\n\
00:00:03.000 --> 00:00:04.000\n<v Markus Ri&#223;mann>Stra&#xDF;e&nbsp;frei</v>\n";
        let r = reading(vtt.as_bytes()).unwrap();
        assert_eq!(r.text, "Markus Rißmann: Fish & chips <now> Straße frei");
    }

    #[test]
    fn a_vtt_with_no_spoken_text_is_unreadable() {
        let vtt = "WEBVTT\n\nNOTE exported by Teams\n\n00:00:01.000 --> 00:00:02.000\n<v Jan Stoffregen></v>\n";
        let err = reading(vtt.as_bytes()).unwrap_err();
        assert_eq!(err.to_string(), "No speech was found in this transcript");
    }

    #[test]
    fn a_cue_with_an_unreadable_time_refuses_the_file() {
        let vtt = "WEBVTT\n\n00:00:xx.000 --> 00:00:02.000\n<v Jan Stoffregen>Morning.</v>\n";
        let err = reading(vtt.as_bytes()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Invalid cue timing: 00:00:xx.000 --> 00:00:02.000"
        );
        assert!(err.is::<Unreadable>());
    }

    #[test]
    fn a_cue_that_ends_before_it_starts_refuses_the_file() {
        let vtt = "WEBVTT\n\n\
00:00:01.000 --> 00:00:02.000\n<v Jan Stoffregen>Morning.</v>\n\n\
00:00:05.000 --> 00:00:04.000\n<v Jan Stoffregen>Hello.</v>\n";
        let err = reading(vtt.as_bytes()).unwrap_err();
        assert_eq!(
            err.to_string(),
            "Cue 2 ends before it starts: 00:00:05.000 --> 00:00:04.000"
        );
        assert!(err.is::<Unreadable>());
    }

    #[test]
    fn a_cue_time_too_large_for_milliseconds_refuses_the_file() {
        let timing = "99999999999999999:00:00.000 --> 99999999999999999:00:01.000";
        let vtt = format!("WEBVTT\n\n{timing}\n<v Jan Stoffregen>Morning.</v>\n");
        let err = reading(vtt.as_bytes()).unwrap_err();
        assert_eq!(err.to_string(), format!("Invalid cue timing: {timing}"));
        assert!(err.is::<Unreadable>());
    }

    #[test]
    fn nul_characters_are_dropped_from_cue_text() {
        let vtt =
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v Jan Stoffregen>Mor&#0;ning\u{0}.</v>\n";
        let r = reading(vtt.as_bytes()).unwrap();
        assert_eq!(r.text, "Jan Stoffregen: Morning.");
    }

    #[test]
    fn an_empty_voice_tag_reads_without_prefix() {
        let vtt = "WEBVTT\n\n\
00:00:01.000 --> 00:00:02.500\n<v>Hello.</v>\n\n\
00:00:03.000 --> 00:00:04.200\n<v >Again.</v>\n";
        let r = reading(vtt.as_bytes()).unwrap();
        assert_eq!(r.text, "Hello. Again.");
        assert_eq!(
            r.chunk(300)[0].provenance.anchor,
            Some(json!({ "start_ms": 1000, "end_ms": 4200, "speaker": [] }))
        );
    }

    #[test]
    fn unknown_and_unclosed_entities_stay_as_written() {
        let vtt =
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n<v Jan Stoffregen>R&D &foo; a & b</v>\n";
        let r = reading(vtt.as_bytes()).unwrap();
        assert_eq!(r.text, "Jan Stoffregen: R&D &foo; a & b");
    }
}
