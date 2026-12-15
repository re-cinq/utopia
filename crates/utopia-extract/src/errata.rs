//! Prompt and reply parsing for the errata agent (0044 decision 7): a document, the ontology's attributes, and the facts read from it;
//! facts flagged by structure carry a reason; the model says keep / retract / revise for each one, and add is allowed only once all are answered.
//! Retract, revise and add all need the document's exact words quoted; whether the quote is in the document is checked by the caller, here only the shape is checked.

use utopia_llm::ChatMessage;

/// A fact sent for review
#[derive(Debug, Clone)]
pub struct ErrataFact<'a> {
    pub id: i64,
    pub subject: &'a str,
    pub subject_class: Option<&'a str>,
    pub property: &'a str,
    pub object: &'a str,
    pub object_class: Option<&'a str>,
    /// Reasons flagged by structure: domain / range / name_absent / no_date; empty = sampled
    pub flag: Option<&'a str>,
    pub quote: Option<&'a str>,
}

/// An ontology attribute, given to the model as a vocabulary
#[derive(Debug, Clone)]
pub struct ErrataProperty<'a> {
    pub key: &'a str,
    pub label: &'a str,
    pub description: &'a str,
    /// relation (the object is a thing) | attribute (the object is a value)
    pub kind: &'a str,
    pub domains: Vec<&'a str>,
    pub ranges: Vec<&'a str>,
    pub datatype: Option<&'a str>,
}

// Written once as macros so `ERRATA_SYSTEM` (concat!) and the no-additions variant (`replace`) cannot drift apart
macro_rules! add_permission {
    () => {
        "Only after you have answered every fact may you add facts the document states plainly, the ontology can hold, and the list lacks. \
Do not add a fact whose subject or object is not named in the document.\n"
    };
}
macro_rules! add_row {
    () => {
        ",[null,\"add\",{\"subject\":name,\"property\":key,\"object\":name_or_value},reason,quote]"
    };
}

pub const ERRATA_SYSTEM: &str = concat!(
    "You review facts that were read from ONE document into a knowledge graph. \
You get the document, the ontology's properties, and a numbered list of facts. Some facts carry a FLAG from a structural check: \
domain = the subject is not a kind of thing the property allows; range = the object is not; \
name_absent = a name in the fact does not occur in the document; no_date = a date property holds something that is not a date.\n\
For EVERY fact answer one of:\n\
- keep: the document states it and the property fits.\n\
- retract: the document does not state it, or no property in the ontology fits what it states.\n\
- revise: the document states something close; give the property key and/or the object the document supports (a name that occurs in the document, or a value).\n",
    add_permission!(),
    "\
Every retract, revise and add must quote the document's own words: one contiguous span, verbatim. Never quote words that are not in the document. \
Prefer keeping a fact over retracting it when the document supports it; removing a correct fact costs more than leaving a doubtful one.\n\
Write each reason in {LANGUAGE}; do not translate quotes, entity names, ontology keys or JSON action names.\n\
Answer with JSON only, no prose:\n\
{\"a\":[[id,\"keep\"],[id,\"retract\",reason,quote],[id,\"revise\",{\"property\":key|null,\"object\":text|null},reason,quote]",
    add_row!(),
    "]}"
);

fn property_line(p: &ErrataProperty<'_>) -> String {
    let mut line = format!("- {} ({}): {}", p.key, p.label, p.description.trim());
    match p.kind {
        "attribute" => {
            line.push_str(&format!(
                " [value{}]",
                p.datatype.map(|d| format!(": {d}")).unwrap_or_default()
            ));
        }
        _ => line.push_str(" [thing]"),
    }
    if !p.domains.is_empty() {
        line.push_str(&format!(" subject: {}", p.domains.join("|")));
    }
    if !p.ranges.is_empty() {
        line.push_str(&format!(" object: {}", p.ranges.join("|")));
    }
    line
}

fn fact_line(f: &ErrataFact<'_>) -> String {
    let class = |c: Option<&str>| c.map(|c| format!(" ({c})")).unwrap_or_default();
    let mut line = format!(
        "{}: {}{} —{}→ {}{}",
        f.id,
        f.subject,
        class(f.subject_class),
        f.property,
        f.object,
        class(f.object_class)
    );
    if let Some(flag) = f.flag {
        line.push_str(&format!(" FLAG {flag}"));
    }
    if let Some(q) = f.quote.map(str::trim).filter(|q| !q.is_empty()) {
        line.push_str(&format!(" · read from: \"{q}\""));
    }
    line
}

pub fn build_errata_messages(
    document: &str,
    properties: &[ErrataProperty<'_>],
    facts: &[ErrataFact<'_>],
    ontology_lang: &str,
    may_add: bool,
) -> Vec<ChatMessage> {
    let language = if ontology_lang == "zh" {
        "Chinese"
    } else {
        "English"
    };
    let system = if may_add {
        ERRATA_SYSTEM.to_string()
    } else {
        ERRATA_SYSTEM
            .replace(add_permission!(), "Do not add facts.\n")
            .replace(add_row!(), "")
    };
    let props = properties
        .iter()
        .map(property_line)
        .collect::<Vec<_>>()
        .join("\n");
    let mut list = facts.iter().map(fact_line).collect::<Vec<_>>().join("\n");
    if list.is_empty() {
        // Documents with no typed facts are also sent for review: the list is empty, so the agent can only add
        list.push_str("(none yet: add what the document states plainly)");
    }
    vec![
        ChatMessage {
            role: "system".into(),
            content: system.replace("{LANGUAGE}", language),
        },
        ChatMessage {
            role: "user".into(),
            content: format!("DOCUMENT:\n{document}\n\nPROPERTIES:\n{props}\n\nFACTS:\n{list}"),
        },
    ]
}

/// The model's verdict on one fact
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Keep,
    Retract,
    Revise {
        property: Option<String>,
        object: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactVerdict {
    pub id: i64,
    pub verdict: Verdict,
    pub reason: String,
    pub quote: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Addition {
    pub subject: String,
    pub property: String,
    pub object: String,
    pub reason: String,
    pub quote: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ErrataResponse {
    pub verdicts: Vec<FactVerdict>,
    pub additions: Vec<Addition>,
    /// Malformed rows: unknown id, duplicate id, retract/revise/add without a quote, revise that changes nothing
    pub malformed: usize,
    /// Add made before all given facts are answered: all adds are void ("answer all given facts, then add" is the contract)
    pub additions_refused: usize,
}

fn text_of(v: Option<&serde_json::Value>) -> Option<String> {
    v.and_then(|x| match x {
        serde_json::Value::String(s) => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
    .filter(|s| !s.is_empty())
}

/// Rows of a reply that is not valid JSON as a whole (damaged in the middle or cut off): every array after the `"a"` key's `[` that reads on its own
fn salvage_rows(raw: &str) -> Vec<serde_json::Value> {
    let mut rows = Vec::new();
    let Some(mut rest) = raw
        .find('{')
        .map(|start| &raw[start..])
        .and_then(|text| text.split_once("\"a\""))
        .and_then(|(_, after_key)| after_key.split_once('['))
        .map(|(_, after_open)| after_open)
    else {
        return rows;
    };
    while let Some(open) = rest.find('[') {
        rest = &rest[open..];
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<serde_json::Value>();
        let skip = match stream.next() {
            Some(Ok(row @ serde_json::Value::Array(_))) => {
                rows.push(row);
                stream.byte_offset()
            }
            _ => '['.len_utf8(),
        };
        rest = &rest[skip..];
    }
    rows
}

/// Parse the errata reply. Each given fact gets one vote; extra or wrong ones are not counted; adds count only when all are answered.
/// A reply damaged in the middle or cut off still gives its complete rows; with no readable row it is an error
pub fn parse_errata_response(
    raw: &str,
    facts: &[ErrataFact<'_>],
) -> Result<ErrataResponse, String> {
    let rows = match serde_json::from_str::<serde_json::Value>(extract_json(raw)) {
        Ok(mut reply) => match reply.get_mut("a").map(serde_json::Value::take) {
            Some(serde_json::Value::Array(rows)) => rows,
            _ => return Err("no \"a\" array".to_string()),
        },
        Err(e) => Some(salvage_rows(raw))
            .filter(|rows| !rows.is_empty())
            .ok_or_else(|| e.to_string())?,
    };
    let mut out = ErrataResponse::default();
    let mut seen = std::collections::HashSet::new();
    let mut additions = Vec::new();
    for row in &rows {
        let Some(arr) = row.as_array() else {
            out.malformed += 1;
            continue;
        };
        let action = arr.get(1).and_then(|x| x.as_str()).unwrap_or("");
        if action == "add" {
            let parsed = (|| {
                let spec = arr.get(2)?.as_object()?;
                Some(Addition {
                    subject: text_of(spec.get("subject"))?,
                    property: text_of(spec.get("property"))?,
                    object: text_of(spec.get("object"))?,
                    reason: text_of(arr.get(3)).unwrap_or_default(),
                    quote: text_of(arr.get(4))?,
                })
            })();
            match parsed {
                Some(a) => additions.push(a),
                None => out.malformed += 1,
            }
            continue;
        }
        let parsed = (|| {
            let id = arr.first()?.as_i64()?;
            facts.iter().find(|f| f.id == id)?;
            if !seen.insert(id) {
                return None;
            }
            match action {
                "keep" => Some(FactVerdict {
                    id,
                    verdict: Verdict::Keep,
                    reason: text_of(arr.get(2)).unwrap_or_default(),
                    quote: None,
                }),
                "retract" => Some(FactVerdict {
                    id,
                    verdict: Verdict::Retract,
                    reason: text_of(arr.get(2)).unwrap_or_default(),
                    quote: Some(text_of(arr.get(3))?),
                }),
                "revise" => {
                    let spec = arr.get(2)?.as_object()?;
                    let property = text_of(spec.get("property"));
                    let object = text_of(spec.get("object"));
                    if property.is_none() && object.is_none() {
                        return None;
                    }
                    Some(FactVerdict {
                        id,
                        verdict: Verdict::Revise { property, object },
                        reason: text_of(arr.get(3)).unwrap_or_default(),
                        quote: Some(text_of(arr.get(4))?),
                    })
                }
                _ => None,
            }
        })();
        match parsed {
            Some(v) => out.verdicts.push(v),
            None => out.malformed += 1,
        }
    }
    if facts.iter().all(|f| seen.contains(&f.id)) {
        out.additions = additions;
    } else {
        out.additions_refused = additions.len();
    }
    Ok(out)
}

/// Second vote (retract and revise need two votes): the facts the agent retracts or revises are asked again, only "does the document say so or not".
/// The first vote carries the full list and the structural reasons, so it easily retracts something the source actually says by following the reasons; the second vote looks only at the fact and the source
pub const CONFIRM_SYSTEM: &str = "You check facts against ONE document. For each numbered fact answer whether the document states it, \
in its own words or in other words with the same meaning. Answer stated when the document supports the fact even if a name is \
abbreviated or the wording differs; answer not_stated only when the document does not say it or says otherwise. \
Judge only from the document. Answer with JSON only: {\"c\":[[id,\"stated\"|\"not_stated\"]]}";

pub fn build_confirm_messages(document: &str, facts: &[ErrataFact<'_>]) -> Vec<ChatMessage> {
    let list = facts
        .iter()
        .map(|f| format!("{}: {} —{}→ {}", f.id, f.subject, f.property, f.object))
        .collect::<Vec<_>>()
        .join("\n");
    vec![
        ChatMessage {
            role: "system".into(),
            content: CONFIRM_SYSTEM.to_string(),
        },
        ChatMessage {
            role: "user".into(),
            content: format!("DOCUMENT:\n{document}\n\nFACTS:\n{list}"),
        },
    ]
}

/// Reply to the second vote: which ids are judged not_stated. Unanswered or differently answered ids are not votes: retract needs both votes, so a missing vote, or an unreadable reply, keeps the fact
pub fn parse_confirm_response(
    raw: &str,
    ids: &[i64],
) -> Result<std::collections::HashSet<i64>, String> {
    let v: serde_json::Value =
        serde_json::from_str(extract_json(raw)).map_err(|e| e.to_string())?;
    let rows = v
        .get("c")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "no \"c\" array".to_string())?;
    let mut not_stated = std::collections::HashSet::new();
    for row in rows {
        let Some(arr) = row.as_array() else { continue };
        let (Some(id), Some(verdict)) = (
            arr.first().and_then(|x| x.as_i64()),
            arr.get(1).and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        if ids.contains(&id) && verdict == "not_stated" {
            not_stated.insert(id);
        }
    }
    Ok(not_stated)
}

fn extract_json(raw: &str) -> &str {
    match (raw.find('{'), raw.rfind('}')) {
        (Some(a), Some(b)) if b > a => &raw[a..=b],
        _ => raw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts() -> Vec<ErrataFact<'static>> {
        vec![
            ErrataFact {
                id: 0,
                subject: "Acme",
                subject_class: Some("organization"),
                property: "based_in",
                object: "Paris",
                object_class: Some("place"),
                flag: Some("name_absent"),
                quote: Some("Acme is based in London"),
            },
            ErrataFact {
                id: 1,
                subject: "Acme",
                subject_class: Some("organization"),
                property: "based_in",
                object: "London",
                object_class: Some("place"),
                flag: None,
                quote: None,
            },
        ]
    }

    #[test]
    fn the_prompt_carries_the_document_the_flags_and_the_properties() {
        let props = vec![ErrataProperty {
            key: "based_in",
            label: "based in",
            description: "where an organization is based",
            kind: "relation",
            domains: vec!["organization"],
            ranges: vec!["place"],
            datatype: None,
        }];
        let prompt =
            |lang| build_errata_messages("Acme is based in London.", &props, &facts(), lang, true);
        let m = prompt("zh");
        let en = prompt("en");
        assert_eq!(m.len(), 2);
        assert!(m[0].content.contains("JSON only"));
        assert!(m[0].content.contains("reason in Chinese"));
        assert!(en[0].content.contains("reason in English"));
        assert_eq!(m[1].content, en[1].content);
        let u = &m[1].content;
        assert!(u.contains("DOCUMENT:\nAcme is based in London."));
        assert!(u.contains("- based_in (based in): where an organization is based [thing] subject: organization object: place"));
        assert!(u.contains("0: Acme (organization) —based_in→ Paris (place) FLAG name_absent · read from: \"Acme is based in London\""));
        assert!(
            u.contains("1: Acme (organization) —based_in→ London (place)\n")
                || u.ends_with("1: Acme (organization) —based_in→ London (place)")
        );
    }

    #[test]
    fn a_request_that_shows_no_new_text_asks_for_no_additions() {
        let system = &build_errata_messages("Acme is based in London.", &[], &facts(), "en", false)
            [0]
        .content;
        assert!(system.contains("Do not add facts."));
        assert!(!system.contains("may you add facts"));
        assert!(!system.contains("\"add\""));
    }

    #[test]
    fn every_fact_gets_one_verdict_and_bad_rows_are_counted_not_believed() {
        let raw = r#"Sure: {"a":[[0,"retract","not in the document","Acme is based in London"],[1,"keep"],[0,"keep"],[7,"keep"],[1,"revise",{"property":null,"object":null},"x","q"],["nope"]]}"#;
        let r = parse_errata_response(raw, &facts()).unwrap();
        assert_eq!(r.verdicts.len(), 2);
        assert_eq!(r.verdicts[0].verdict, Verdict::Retract);
        assert_eq!(
            r.verdicts[0].quote.as_deref(),
            Some("Acme is based in London")
        );
        assert_eq!(r.verdicts[1].verdict, Verdict::Keep);
        // Duplicate 0, unknown 7, revise that changes nothing, non-array: four bad rows
        assert_eq!(r.malformed, 4);
    }

    #[test]
    fn a_retraction_without_a_quote_is_malformed() {
        let raw = r#"{"a":[[0,"retract","no quote"],[1,"keep"]]}"#;
        let r = parse_errata_response(raw, &facts()).unwrap();
        assert_eq!(r.verdicts.len(), 1);
        assert_eq!(r.malformed, 1);
    }

    #[test]
    fn additions_count_only_after_every_given_fact_is_answered() {
        let add = r#"[null,"add",{"subject":"Acme","property":"ceo","object":"Jane Roe"},"stated","Jane Roe runs Acme"]"#;
        let partial = format!(r#"{{"a":[[0,"keep"],{add}]}}"#);
        let r = parse_errata_response(&partial, &facts()).unwrap();
        assert!(r.additions.is_empty());
        assert_eq!(r.additions_refused, 1);
        let full = format!(
            r#"{{"a":[[0,"keep"],[1,"keep"],{add},[null,"add",{{"subject":"Acme"}},"half","q"]]}}"#
        );
        let r = parse_errata_response(&full, &facts()).unwrap();
        assert_eq!(r.additions.len(), 1);
        assert_eq!(r.additions[0].object, "Jane Roe");
        assert_eq!(r.additions[0].quote, "Jane Roe runs Acme");
        assert_eq!(r.malformed, 1);
    }

    #[test]
    fn the_second_vote_only_counts_an_explicit_not_stated() {
        let m = build_confirm_messages("Acme is based in London.", &facts()[..1]);
        assert!(m[1].content.contains("0: Acme —based_in→ Paris"));
        let ids = [0, 1];
        let r = parse_confirm_response(
            r#"{"c":[[0,"not_stated"],[1,"stated"],[7,"not_stated"],[2]]}"#,
            &ids,
        )
        .unwrap();
        assert!(r.contains(&0) && !r.contains(&1) && !r.contains(&7));
        // Unanswered does not count as a vote
        assert!(parse_confirm_response(r#"{"c":[]}"#, &ids)
            .unwrap()
            .is_empty());
        assert!(parse_confirm_response("nope", &ids).is_err());
    }

    #[test]
    fn no_array_is_an_error_not_an_empty_answer() {
        assert!(parse_errata_response("{}", &facts()).is_err());
        assert!(parse_errata_response("not json", &facts()).is_err());
    }

    #[test]
    fn complete_rows_count_when_the_reply_is_damaged_in_the_middle_or_cut_off() {
        let damaged_middle = r#"{"a":[[0,"keep"],[7,"retract","no closing quote,"q"],[1,"keep"]]}"#;
        let cut_off = r#"{"a":[[0,"keep"],[1,"keep"],[null,"add",{"subject":"Acme","prop"#;
        let answered = |raw| {
            let r = parse_errata_response(raw, &facts()).unwrap();
            r.verdicts.iter().map(|v| v.id).collect::<Vec<_>>()
        };
        assert_eq!(
            (answered(damaged_middle), answered(cut_off)),
            (vec![0, 1], vec![0, 1])
        );
    }
}
