use super::*;

#[test]
fn a_fact_is_shown_the_window_around_its_quote_in_a_long_chunk() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "The weather was mild all week. The office opened early. Acme is based in London. Staff arrive at nine. Lunch is served at noon.".to_string(),
        quote: Some("Acme is based in London.".to_string()),
        names: vec![],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 40),
        RequestText {
            text: " early. Acme is based in London. Staff a".to_string(),
            offered: vec![],
            new_text: String::new()
        }
    );
}

fn short_chunk(chunk_id: u128, seq: i32, text: &str) -> Evidence {
    Evidence {
        fact_id: Uuid::from_u128(chunk_id),
        chunk_id: Uuid::from_u128(chunk_id),
        seq,
        text: text.to_string(),
        quote: None,
        names: vec![],
    }
}

#[test]
fn two_chunks_are_shown_in_document_order_separated_by_an_ellipsis_line() {
    let evidence = [
        short_chunk(2, 2, "Acme ships worldwide."),
        short_chunk(1, 1, "Acme is based in London."),
    ];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 100),
        RequestText {
            text: "Acme is based in London.\n…\nAcme ships worldwide.".to_string(),
            offered: vec![],
            new_text: String::new()
        }
    );
}

#[test]
fn windows_of_one_chunk_that_touch_are_shown_once() {
    let text = "The weather was mild all week. The office opened early. Acme is based in London. Jane Roe runs Acme. Staff arrive at nine. Lunch is served at noon.";
    let chunk_id = Uuid::from_u128(1);
    let evidence = [
        Evidence {
            fact_id: Uuid::nil(),
            chunk_id,
            seq: 1,
            text: text.to_string(),
            quote: Some("Acme is based in London.".to_string()),
            names: vec![],
        },
        Evidence {
            fact_id: Uuid::from_u128(2),
            chunk_id,
            seq: 1,
            text: text.to_string(),
            quote: Some("Jane Roe runs Acme.".to_string()),
            names: vec![],
        },
    ];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 40),
        RequestText {
            text: " early. Acme is based in London. Jane Roe runs Acme. Staff arri".to_string(),
            offered: vec![],
            new_text: String::new()
        }
    );
}

#[test]
fn the_room_left_is_filled_with_chunks_not_yet_offered_in_document_order() {
    let evidence = [short_chunk(5, 5, "Acme ships worldwide.")];
    let unoffered = [
        Unoffered {
            chunk_id: Uuid::from_u128(1),
            seq: 1,
            text: "Acme is based in London.".to_string(),
        },
        Unoffered {
            chunk_id: Uuid::from_u128(2),
            seq: 2,
            text: "Jane Roe runs Acme.".to_string(),
        },
    ];

    assert_eq!(
        request_text(&evidence, &unoffered, 10_000, 100),
        RequestText {
            text: "Acme is based in London.\n…\nJane Roe runs Acme.\n…\nAcme ships worldwide."
                .to_string(),
            offered: vec![Uuid::from_u128(1), Uuid::from_u128(2)],
            new_text: "Acme is based in London.\n…\nJane Roe runs Acme.".to_string()
        }
    );
}

fn unoffered_chunk(chunk_id: u128, seq: i32, text: &str) -> Unoffered {
    Unoffered {
        chunk_id: Uuid::from_u128(chunk_id),
        seq,
        text: text.to_string(),
    }
}

#[test]
fn fillers_are_cut_where_the_text_reaches_the_room() {
    let evidence = [short_chunk(3, 3, "Acme ships overseas.")];
    let unoffered = [
        unoffered_chunk(1, 1, "Acme has its HQ in London, UK."),
        unoffered_chunk(2, 2, "Jane Roe runs Acme from Leeds."),
        unoffered_chunk(4, 4, "Ends here."),
    ];

    // Room counts the characters of the parts only, not the "\n…\n" separators: 20 evidence + 30 + 10
    assert_eq!(
        request_text(&evidence, &unoffered, 60, 100),
        RequestText {
            text: "Acme has its HQ in London, UK.\n…\nJane Roe r\n…\nAcme ships overseas."
                .to_string(),
            offered: vec![Uuid::from_u128(1), Uuid::from_u128(2)],
            new_text: "Acme has its HQ in London, UK.\n…\nJane Roe r".to_string()
        }
    );
}

#[test]
fn a_request_lists_the_chunks_it_shows_for_the_first_time() {
    let evidence = [
        short_chunk(1, 1, "First one."),
        short_chunk(2, 2, "Second one"),
    ];
    let unoffered = [
        unoffered_chunk(1, 1, "First one."),
        unoffered_chunk(3, 3, "Third one."),
        unoffered_chunk(4, 4, "Fourth one"),
    ];

    assert_eq!(
        request_text(&evidence, &unoffered, 30, 100),
        RequestText {
            text: "First one.\n…\nSecond one\n…\nThird one.".to_string(),
            offered: vec![Uuid::from_u128(1), Uuid::from_u128(3)],
            new_text: "First one.\n…\nThird one.".to_string()
        }
    );
}

#[test]
fn a_fact_read_from_several_chunks_is_shown_one_part() {
    let fact_id = Uuid::from_u128(9);
    let read_from = |chunk_id: u128, text: &str, quote: Option<&str>| Evidence {
        fact_id,
        chunk_id: Uuid::from_u128(chunk_id),
        seq: chunk_id as i32,
        text: text.to_string(),
        quote: quote.map(str::to_string),
        names: vec![],
    };
    let evidence = [
        read_from(1, "Acme is mentioned here.", None),
        read_from(2, "Acme is based in London.", Some("based in London")),
        read_from(3, "Acme sits in London too.", Some("London")),
    ];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 100),
        RequestText {
            text: "Acme is based in London.".to_string(),
            offered: vec![],
            new_text: String::new()
        }
    );
}

const STATEMENT: &str = "Intro line. FR-7: The gate reads the front matter first and refuses a file without one (validated by refuses a file with no front matter). Next statement follows here.";
const LINK: &str = "validated by refuses a file with no front matter";

fn statement_read_as(names: &[&str]) -> [Evidence; 1] {
    [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: STATEMENT.to_string(),
        quote: Some(LINK.to_string()),
        names: names.iter().map(|name| name.to_string()).collect(),
    }]
}

fn shown(names: &[&str], part_chars: usize) -> String {
    request_text(&statement_read_as(names), &[], 10_000, part_chars).text
}

#[test]
fn a_name_the_window_around_the_quote_misses_is_brought_into_the_window() {
    assert_eq!(
        shown(&[], 130),
        "er first and refuses a file without one (validated by refuses a file with no front matter). Next statement follows here."
    );
    assert_eq!(
        shown(&["FR-7"], 130),
        "e. FR-7: The gate reads the front matter first and refuses a file without one (validated by refuses a file with no front matter). "
    );
}

#[test]
fn a_name_too_far_from_the_quote_is_shown_in_a_part_of_its_own() {
    let text = shown(&["FR-7"], 60);

    assert_eq!(
        text,
        "FR-7: The gate \n…\nvalidated by refuses a file with no front mat"
    );
    assert_eq!(text.replace("\n…\n", "").chars().count(), 60);
}

#[test]
fn a_name_before_a_quote_longer_than_the_window_is_shown_and_the_quote_keeps_the_rest() {
    let quote = "The gate reads the front matter first and refuses a file without one";
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: STATEMENT.to_string(),
        quote: Some(quote.to_string()),
        names: vec!["Intro".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 40).text,
        "Intro line\n…\nThe gate reads the front matte"
    );
}

#[test]
fn a_name_is_found_whatever_its_case() {
    assert!(shown(&["fr-7"], 130).starts_with("e. FR-7: The gate"));
}

#[test]
fn a_name_the_chunk_lacks_leaves_the_window_around_the_quote() {
    assert_eq!(shown(&["FR-9"], 130), shown(&[], 130));
}

#[test]
fn a_name_the_window_around_the_quote_holds_leaves_it_where_it_is() {
    assert_eq!(shown(&["front matter"], 130), shown(&[], 130));
}

#[test]
fn of_several_places_a_name_occurs_the_one_nearest_the_quote_is_shown() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "Acme opened in 1990. The weather was mild all week and the office opened early. Acme moved; it is based in London. Staff arrive at nine.".to_string(),
        quote: Some("it is based in London.".to_string()),
        names: vec!["Acme".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 40).text,
        "y. Acme moved; it is based in London. St"
    );
}

#[test]
fn a_name_right_before_a_long_quote_costs_the_quote_only_the_names_own_characters() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: STATEMENT.to_string(),
        quote: Some(
            "The gate reads the front matter first and refuses a file without one".to_string(),
        ),
        names: vec!["FR-7".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 40).text,
        "FR-7: The gate reads the front matter fi"
    );
}

#[test]
fn a_part_for_one_name_does_not_cost_the_other_name_its_place() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "FR-7: The gate reads the front matter first. It refuses a file without one, as the audit asked. Checked by the gate test.".to_string(),
        quote: Some("It refuses a file without one".to_string()),
        names: vec!["FR-7".to_string(), "audit".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 60).text,
        "FR-7: The gate \n…\nIt refuses a file without one,\n…\naudit asked. Ch"
    );
}

#[test]
fn a_longer_identifier_is_not_taken_for_the_name() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "FR-7: The gate reads the front matter. Unlike FR-70 it refuses a file without one. Next statement follows here.".to_string(),
        quote: Some("it refuses a file without one".to_string()),
        names: vec!["FR-7".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 50).text,
        "FR-7: The ga\n…\n-70 it refuses a file without one. Nex"
    );
}

#[test]
fn a_name_inside_a_longer_word_or_identifier_is_no_occurrence() {
    assert_eq!(
        occurrences("REVIEW_FINDINGS lists a finding.", "finding"),
        vec![24..31]
    );
    assert_eq!(
        occurrences("use_state_machine calls use_state.", "use_state"),
        vec![24..33]
    );
    assert_eq!(
        occurrences("**FR-7**: see `FR-7`, not FR-70.", "FR-7"),
        vec![2..6, 15..19]
    );
    assert_eq!(
        occurrences("FR-7-1 and FR-7.2 refine FR-7.", "FR-7"),
        vec![25..29]
    );
    assert_eq!(
        occurrences("See ADR-053-sign-in.md.", "ADR-053"),
        vec![4..11]
    );
}

#[test]
fn a_name_in_han_text_needs_no_separator() {
    assert_eq!(
        occurrences("我们在上海研究院开展工作。", "上海研究院"),
        vec![3..8]
    );
}

#[test]
fn a_name_is_placed_by_characters_not_bytes() {
    assert_eq!(
        occurrences(
            "Größe: München — FR-7 gilt. 日本語のテキスト。 Danach wird FR-7 genannt.",
            "FR-7"
        ),
        vec![17..21, 50..54]
    );
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "Über die Größe: FR-7 regelt die Prüfung in München. Später steht hier viel weiterer Text über das Wetter. Die Prüfung läuft täglich um neun.".to_string(),
        quote: Some("Die Prüfung läuft täglich um neun.".to_string()),
        names: vec!["FR-7".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 50).text,
        "FR-7 regelt \n…\n. Die Prüfung läuft täglich um neun."
    );
}

#[test]
fn a_fact_whose_quote_the_chunk_does_not_hold_is_shown_the_chunks_start_and_its_name() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "The weather was mild all week. The office opened early. Staff arrive at nine. FR-7 names the gate. Lunch is served at noon.".to_string(),
        quote: Some("a quote the chunk does not hold".to_string()),
        names: vec!["FR-7".to_string()],
    }];

    assert_eq!(
        request_text(&evidence, &[], 10_000, 40).text,
        "The weather was mild all week.\n…\nFR-7 names"
    );
}
