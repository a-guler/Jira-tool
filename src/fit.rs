//! How much of a text goes to the AI, and who is told when it is not all of it.
//!
//! The lengths leave room for long stories and still fit a common context window; a text that is
//! too long for the model all the same is shortened when the server says so ([`crate::ai`]).
//! Either way [`cut`] notes whose text it was, and [`watch`] hands the notes to whoever shows the
//! answer: the page (in a header of the response), or the note at the end of a job. Texts that
//! give instructions to an AI are noted in the same way.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::sync::Locked;

/// Characters of the story a question is about: its description, and its acceptance criteria.
pub const STORY: usize = 30_000;
pub const CRITERIA: usize = 15_000;
/// One test of a story, and all of them together.
pub const TEST: usize = 6_000;
pub const TESTS: usize = 40_000;
/// A test keeps this much, however many there are.
const TEST_AT_LEAST: usize = 600;
/// An issue that is one of many in a question, or that stands behind it.
pub const ISSUE: usize = 4_000;
/// A field of such an issue.
pub const FIELD: usize = 2_000;
/// Tokens of the entries in one request where the model's context window is not known.
pub const ENTRIES: u64 = 30_000;

/// What a person should know about the questions behind an answer.
#[derive(Clone, Default)]
pub struct Notes {
    /// Whose texts were cut
    cut: BTreeSet<String>,
    /// Whose texts give instructions to an AI ([`crate::addressed`])
    addressed: BTreeSet<String>,
    /// Which model answered in place of which, and why
    backup: BTreeSet<String>,
}

impl Notes {
    /// About texts that were cut; empty: none was.
    pub fn cut(&self) -> String {
        told(&self.cut.iter().cloned().collect::<Vec<_>>())
    }
    pub fn addressed(&self) -> String {
        crate::addressed::told(&self.addressed)
    }
    /// About answers of the backup model.
    pub fn backup(&self) -> String {
        let all: Vec<&str> = self.backup.iter().map(String::as_str).collect();
        all.join("\n")
    }
}

tokio::task_local! {
    static NOTES: Arc<Mutex<Notes>>;
}

/// `backup` answers in place of `model`, which "is busy".
pub fn backup(backup: &str, model: &str, why: &str) {
    let told = format!("Answered by the backup model {backup}: {model} {why}.");
    let _ = NOTES.try_with(|n| n.locked().backup.insert(told));
}

/// The text of the issue `of` gives instructions to an AI.
pub fn addressed(of: &str) {
    let _ = NOTES.try_with(|n| n.locked().addressed.insert(of.to_string()));
}

/// Not all of a text is sent; `of`: whose it is (a Jira key), or nothing.
pub fn cut(of: &str) {
    let key = |c: char| c.is_ascii_alphanumeric() || "-_".contains(c);
    let of = match of.chars().all(key) && of.contains('-') {
        true => of,
        false => "",
    };
    let _ = NOTES.try_with(|n| n.locked().cut.insert(of.to_string()));
}

/// `work`, and what there is to know about its questions.
pub async fn watch<F: std::future::Future>(work: F) -> (F::Output, Notes) {
    let all = Arc::new(Mutex::new(Notes::default()));
    let out = NOTES.scope(all.clone(), work).await;
    let all = all.locked().clone();
    (out, all)
}

/// The start of a text of `of`, noted when that is not all.
pub fn text(of: &str, t: &str, most: usize) -> String {
    let t = t.trim();
    if t.chars().count() > most {
        cut(of);
    }
    crate::analyzer::clip(&crate::addressed::plain(t), most)
}

/// What each of several texts may have at most, so that all of them fit: short ones leave their
/// room to the long ones.
pub fn share(lengths: impl IntoIterator<Item = usize>) -> usize {
    let mut all: Vec<usize> = lengths.into_iter().collect();
    all.sort_unstable();
    let (mut room, mut left) = (TESTS, all.len());
    for n in all {
        let each = room / left;
        if n > each {
            return each.clamp(TEST_AT_LEAST, TEST);
        }
        (room, left) = (room - n, left - 1);
    }
    TEST
}

/// A sentence about texts that were cut; empty: none was.
pub fn told(cut: &[String]) -> String {
    let named: Vec<&str> = cut
        .iter()
        .map(String::as_str)
        .filter(|k| !k.is_empty())
        .collect();
    if named.is_empty() {
        return match cut.is_empty() {
            true => String::new(),
            false => "A text was too long for the AI: only part of it was sent.".into(),
        };
    }
    let more = match named.len() {
        0..=10 => String::new(),
        n => format!(" (+{})", n - 10),
    };
    let some = named[..named.len().min(10)].join(", ");
    format!("Too long to send to the AI as a whole, only part of it was sent: {some}{more}")
}

/// Entries as they go into requests: at most `most` in one, and fewer when they are long.
pub fn batches<T>(all: Vec<T>, most: usize, text: impl Fn(&T) -> &str) -> Vec<Vec<T>> {
    let mut out: Vec<Vec<T>> = vec![];
    let mut room = 0;
    for x in all {
        let n = crate::limits::estimate_tokens(text(&x));
        match out.last_mut().filter(|b| b.len() < most && n <= room) {
            Some(b) => b.push(x),
            None => {
                out.push(vec![x]);
                room = ENTRIES;
            }
        }
        room = room.saturating_sub(n);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn what_was_cut_is_told() {
        let (t, notes) = watch(async {
            text("SHOP-2", "short", 10);
            cut("3");
            addressed("SHOP-4");
            text("SHOP-1", "a long text of a story", 6)
        })
        .await;
        assert_eq!(t, "a long …[truncated]");
        assert!(notes.cut().ends_with("sent: SHOP-1"), "{}", notes.cut());
        assert!(notes.addressed().ends_with(": SHOP-4"));
        assert!(told(&[String::new()]).starts_with("A text was"));
        assert_eq!(told(&[]), "");
        // where nobody watches, nothing is noted
        cut_outside();
    }
    fn cut_outside() {
        cut("SHOP-9");
    }

    #[test]
    fn long_tests_share_the_room() {
        assert_eq!(share([100, 200, 9000]), TEST);
        // 20 of 100 leave 38,000 for 10 long ones
        let all = std::iter::repeat_n(100, 20).chain(std::iter::repeat_n(5000, 10));
        assert_eq!(share(all), 3800);
        assert_eq!(share(std::iter::repeat_n(5000, 500)), TEST_AT_LEAST);
        assert_eq!(share([]), TEST);
    }

    #[test]
    fn long_entries_go_in_fewer() {
        let long = "word ".repeat(20_000);
        let all = vec!["a", "b", "c", &long, "d", "e"];
        let sizes: Vec<usize> = batches(all, 2, |t| t).iter().map(Vec::len).collect();
        assert_eq!(sizes, [2, 2, 2]);
        let all = vec![long.as_str(); 3];
        let sizes: Vec<usize> = batches(all, 8, |t| t).iter().map(Vec::len).collect();
        assert_eq!(sizes, [1, 1, 1]);
    }
}
