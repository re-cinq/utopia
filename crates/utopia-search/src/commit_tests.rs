//! Writes that arrive while a commit runs are carried by the next commit together (RC-053), and a caller still returns
//! only when its own write is committed and readable.

use super::SearchIndex;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn open() -> (tempfile::TempDir, Arc<SearchIndex>) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let index = Arc::new(SearchIndex::open(dir.path()).expect("an index"));
    (dir, index)
}

fn chunk(id: &str, text: &str) -> Vec<(String, String)> {
    vec![(id.to_string(), text.to_string())]
}

fn found(index: &SearchIndex, word: &str) -> Vec<String> {
    let mut ids: Vec<String> = index
        .search("kb", word, 100, None)
        .expect("a search")
        .into_iter()
        .map(|hit| hit.chunk_id)
        .collect();
    ids.sort();
    ids
}

/// Wait until this many writes wait for a commit: the committing caller is held at the writer, so they can only queue.
fn until_waiting(index: &SearchIndex, writes: usize) {
    let started = Instant::now();
    while index.waiting.lock().unwrap().writes.len() < writes {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the writes did not queue"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_write_is_readable_when_its_call_returns() {
    let (_dir, index) = open();
    index
        .reindex_document("kb", "d1", &chunk("c1", "alpha"))
        .unwrap();
    assert_eq!(found(&index, "alpha"), ["c1"]);
    // Rebuilding a document replaces its entries
    index
        .reindex_document("kb", "d1", &chunk("c2", "beta"))
        .unwrap();
    assert!(found(&index, "alpha").is_empty());
    assert_eq!(found(&index, "beta"), ["c2"]);
    index.delete_document("d1").unwrap();
    assert!(index.is_empty());
    index
        .reindex_document("kb", "d2", &chunk("c3", "gamma"))
        .unwrap();
    index.clear().unwrap();
    assert!(index.is_empty());
    assert_eq!(index.commits(), 5);
}

#[test]
fn writes_that_arrive_during_a_commit_share_the_next_one() {
    let (_dir, index) = open();
    // Held at the writer, the first caller's commit cannot start: everything that arrives meanwhile queues behind it
    let held = index.writer.lock().unwrap();
    let first = {
        let index = index.clone();
        std::thread::spawn(move || index.reindex_document("kb", "d0", &chunk("c0", "word")))
    };
    let started = Instant::now();
    while !index.waiting.lock().unwrap().committing {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
    let later: Vec<_> = (1..=7)
        .map(|n| {
            let index = index.clone();
            std::thread::spawn(move || {
                let (doc, id) = (format!("d{n}"), format!("c{n}"));
                index.reindex_document("kb", &doc, &chunk(&id, "word"))?;
                // Readable the moment the call returns, as with a commit of its own
                anyhow::ensure!(found(&index, "word").contains(&id), "{id} is not readable");
                Ok(())
            })
        })
        .collect();
    until_waiting(&index, 7);
    drop(held);
    first.join().unwrap().unwrap();
    for caller in later {
        caller.join().unwrap().unwrap();
    }
    assert_eq!(index.len(), 8);
    assert_eq!(
        index.commits(),
        2,
        "one commit for the first write, one for the seven that waited"
    );
}

#[test]
fn writes_in_one_commit_apply_in_the_order_they_were_asked_for() {
    let (_dir, index) = open();
    let held = index.writer.lock().unwrap();
    let first = {
        let index = index.clone();
        std::thread::spawn(move || index.reindex_document("kb", "other", &chunk("c0", "word")))
    };
    let started = Instant::now();
    while !index.waiting.lock().unwrap().committing {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
    // The same document three times, each asked for after the one before it queued: old text, new text, then deleted
    // and written once more
    let mut callers = Vec::new();
    for (n, write) in ["old", "new", "delete", "last"].into_iter().enumerate() {
        let writer = index.clone();
        callers.push(std::thread::spawn(move || match write {
            "delete" => writer.delete_document("d1"),
            text => writer.reindex_document("kb", "d1", &chunk(text, text)),
        }));
        until_waiting(&index, n + 1);
    }
    drop(held);
    first.join().unwrap().unwrap();
    for caller in callers {
        caller.join().unwrap().unwrap();
    }
    assert_eq!(index.commits(), 2);
    assert!(found(&index, "old").is_empty());
    assert!(found(&index, "new").is_empty());
    assert_eq!(found(&index, "last"), ["last"]);
    assert_eq!(index.len(), 2);
}

#[test]
fn a_clear_commits_alone_so_a_document_written_before_it_does_not_come_back() {
    let (_dir, index) = open();
    index
        .reindex_document("kb", "kept", &chunk("c-old", "word"))
        .unwrap();
    let held = index.writer.lock().unwrap();
    let first = {
        let index = index.clone();
        std::thread::spawn(move || index.reindex_document("kb", "other", &chunk("c0", "word")))
    };
    let started = Instant::now();
    while !index.waiting.lock().unwrap().committing {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
    // Queued in this order behind the held commit: a write, the clear, a write
    let mut callers = Vec::new();
    for (n, write) in ["before", "clear", "after"].into_iter().enumerate() {
        let writer = index.clone();
        callers.push(std::thread::spawn(move || match write {
            "clear" => writer.clear(),
            text => writer.reindex_document("kb", text, &chunk(text, "word")),
        }));
        until_waiting(&index, n + 1);
    }
    drop(held);
    first.join().unwrap().unwrap();
    for caller in callers {
        caller.join().unwrap().unwrap();
    }
    assert_eq!(found(&index, "word"), ["after"]);
    // The first write, the one before the clear, the clear, the one after it
    assert_eq!(index.commits(), 1 + 4);
}

/// How much faster: printed, not asserted, since it depends on the disk. Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn twenty_four_callers_index_a_thousand_documents() {
    let (_dir, index) = open();
    let started = Instant::now();
    let callers: Vec<_> = (0..24)
        .map(|caller| {
            let index = index.clone();
            std::thread::spawn(move || {
                for n in 0..42 {
                    let doc = format!("d{caller}-{n}");
                    index
                        .reindex_document(
                            "kb",
                            &doc,
                            &chunk(&doc, "some words of a short document"),
                        )
                        .unwrap();
                }
            })
        })
        .collect();
    for caller in callers {
        caller.join().unwrap();
    }
    let secs = started.elapsed().as_secs_f64();
    println!(
        "{} documents in {secs:.2} s: {:.0} a second, {} commits",
        index.len(),
        index.len() as f64 / secs,
        index.commits()
    );
}
