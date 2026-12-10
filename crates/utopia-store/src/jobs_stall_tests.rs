//! RC-051: the decisions the worker takes so that a pause in claiming is seen, ends when the pool has a connection, and a
//! concurrency above the pool is clamped; and the time limits by kind.

use super::{
    aborts_at_time_limit, claim_cap, should_probe, still_paused_report_due, time_limit_for,
    NO_CHAT_LANE, PROBE_AFTER, PROBE_EVERY, STILL_PAUSED_EVERY,
};
use std::time::{Duration, Instant};

#[test]
fn a_pause_is_reported_again_once_a_minute_has_passed() {
    let paused_at = Instant::now();
    assert!(!still_paused_report_due(paused_at, paused_at));
    assert!(!still_paused_report_due(
        paused_at,
        paused_at + Duration::from_secs(59)
    ));
    assert!(still_paused_report_due(
        paused_at,
        paused_at + STILL_PAUSED_EVERY
    ));
    assert!(still_paused_report_due(
        paused_at,
        paused_at + Duration::from_secs(61)
    ));
}

#[test]
fn concurrency_64_on_a_pool_of_44_is_clamped_to_40() {
    // 44 connections, 2 kept free for the API, 2 for the no-chat lane on top of the regular slots
    assert_eq!(NO_CHAT_LANE, 2);
    assert_eq!(claim_cap(64, 44), 40);
}

#[test]
fn a_concurrency_the_pool_can_serve_is_kept() {
    assert_eq!(claim_cap(8, 44), 8);
    assert_eq!(claim_cap(40, 44), 40);
}

#[test]
fn a_pool_too_small_for_the_reserve_still_runs_one_job() {
    assert_eq!(claim_cap(64, 2), 1);
    assert_eq!(claim_cap(0, 44), 1);
}

#[test]
fn a_pause_with_nothing_of_ours_running_is_checked_against_the_pool_at_once() {
    assert!(should_probe(0, Duration::ZERO, PROBE_AFTER, None));
}

#[test]
fn a_pause_while_jobs_run_is_checked_against_the_pool_after_30_seconds() {
    let after = PROBE_AFTER;
    assert!(!should_probe(5, Duration::from_secs(29), after, None));
    assert!(should_probe(5, PROBE_AFTER, after, None));
}

#[test]
fn the_pool_is_checked_at_most_once_every_5_seconds() {
    let four = Some(Duration::from_secs(4));
    assert!(!should_probe(0, PROBE_AFTER, PROBE_AFTER, four));
    assert!(should_probe(0, PROBE_AFTER, PROBE_AFTER, Some(PROBE_EVERY)));
}

#[test]
fn each_graph_page_and_ontology_round_has_a_thirty_minute_limit() {
    let hours = |kind: &str| time_limit_for(kind).as_secs() / 3600;
    for kind in ["materialize_typed", "propose_ontology"] {
        assert_eq!(time_limit_for(kind), Duration::from_secs(30 * 60));
    }
    assert_eq!(hours("align_phrases"), 24);
    assert_eq!(hours("materialize_inferences"), 12);
    assert_eq!(hours("reattest_facts"), 12);
    assert_eq!(hours("sync_source"), 12);
    assert_eq!(hours("build_vector_index"), 12);
    assert_eq!(hours("compact_reattest_facts"), 12);
    assert_eq!(hours("cleanup_missing"), 12);
    assert_eq!(hours("prune_superseded"), 12);
    assert_eq!(hours("extract_document"), 6);
    assert_eq!(hours("govern"), 6);
    assert_eq!(hours("a_kind_no_one_has_named"), 6);
}

#[test]
fn only_kinds_checked_to_leave_nothing_behind_are_aborted() {
    for kind in [
        "materialize_typed",
        "propose_ontology",
        "materialize_inferences",
        "reattest_facts",
    ] {
        assert!(aborts_at_time_limit(kind), "{kind} may be aborted");
    }
    for kind in [
        "align_phrases",
        "govern",
        "sync_source",
        "extract_document",
        "process_document",
        "compact_reattest_facts",
        "cleanup_missing",
        "prune_superseded",
        "decay_sweep",
        "a_kind_no_one_has_named",
    ] {
        assert!(!aborts_at_time_limit(kind), "{kind} must not be aborted");
    }
}
