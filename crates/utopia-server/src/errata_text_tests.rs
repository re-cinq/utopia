use super::*;

#[test]
fn a_fact_is_shown_the_window_around_its_quote_in_a_long_chunk() {
    let evidence = [Evidence {
        fact_id: Uuid::nil(),
        chunk_id: Uuid::nil(),
        seq: 0,
        text: "The weather was mild all week. The office opened early. Acme is based in London. Staff arrive at nine. Lunch is served at noon.".to_string(),
        quote: Some("Acme is based in London.".to_string()),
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
        },
        Evidence {
            fact_id: Uuid::from_u128(2),
            chunk_id,
            seq: 1,
            text: text.to_string(),
            quote: Some("Jane Roe runs Acme.".to_string()),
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
