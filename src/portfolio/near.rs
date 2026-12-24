//! Which capabilities a need may be about. The AI is shown only these, so the right one has to be
//! among them, and every other one costs its time.
//!
//! Texts are compared by the embedding model or, without one, by their words: a word that few
//! texts have tells more than one that many have, and it counts in all its forms. Sentences that
//! many texts of a project share (a template, a definition of done) say nothing about one of them.
use std::collections::{HashMap, HashSet};

use super::read::Ability;

/// Capabilities shown per need, of all products together.
const MOST: usize = 8;
/// So many are shown, however far behind the best one they are.
const LEAST: usize = 3;
/// Others are left out when they are less than this alike; 1 is the best one, 0 the average.
const OF_BEST: f32 = 0.4;
/// A new one is shown as well, however many there are, when it is at least this alike.
const CLOSE: f32 = 0.7;
/// Linked ones are shown whatever their text says, but not more than this.
const LINKED: usize = 6;
/// Less alike than this, by the weighted words of [`Words`], makes a match doubtful.
const LIKE: f32 = 0.2;
/// Titles that are so much alike, by the weighted words, say the same.
pub(super) const SAME: f32 = 0.65;
/// The same where the embedding model finds them alike as well.
pub(super) const HALF_SAME: f32 = 0.5;

/// A sentence is a standard one when so many texts have it, and this share of them.
const SHARED: usize = 8;
const SHARE: f32 = 0.08;

/// Longer words are cut to their start, which most forms of a word have in common.
const STEM: usize = 6;
/// The title counts this many times.
const TITLE: f32 = 2.0;

const ENDINGS: [&str; 17] = [
    "ations", "ation", "ings", "ing", "ments", "ment", "ers", "ed", "es", "er", "s", "e", "ları",
    "leri", "lar", "ler", "nın",
];

/// Lower case, with one letter for the four forms of the Turkish i.
pub(crate) fn plain(text: &str) -> String {
    let lower = text.to_lowercase();
    let folded = lower.chars().filter(|c| *c != '\u{307}');
    folded.map(|c| if c == 'ı' { 'i' } else { c }).collect()
}

/// A word in the form it has in common with its other forms: "tracks", "tracking" → "track".
fn stem(word: &str) -> String {
    if word.chars().any(|c| c.is_ascii_digit()) {
        return word.to_string();
    }
    let long = |w: &&str| w.chars().count() >= 4;
    let mut endings = ENDINGS.iter();
    let cut = endings.find_map(|e| word.strip_suffix(*e).filter(long));
    let mut out: Vec<char> = cut.unwrap_or(word).chars().collect();
    match out[..] {
        // "planning" → "plann" → "plan"
        [_, _, _, .., x, y] if x == y => drop(out.pop()),
        // "copies" → "copi", and so "copy"
        [.., _, _, _, 'y'] => *out.last_mut().unwrap() = 'i',
        _ => {}
    }
    out.truncate(STEM);
    out.into_iter().collect()
}

fn stems(text: &str) -> impl Iterator<Item = String> {
    let text = plain(text);
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            let n = w.chars().count();
            n >= 3 || (n == 2 && w.chars().any(|c| c.is_ascii_digit()))
        })
        .filter(|w| !crate::stories::FILLERS.contains(w))
        .map(stem)
        .collect();
    words.into_iter()
}

/// The sentences and list entries of a text.
fn sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut before = ' ';
    for (i, c) in text.char_indices() {
        let end = matches!(before, '.' | '!' | '?' | ';' | ':') && c.is_whitespace();
        let entry = matches!(c, '\n' | '•');
        if end || entry {
            out.push(&text[from..i]);
            from = i + c.len_utf8();
        }
        before = c;
    }
    out.push(&text[from..]);
    out.retain(|s| s.chars().any(char::is_alphanumeric));
    out
}

fn same(sentence: &str) -> String {
    let words = sentence.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|w| !w.is_empty()).collect();
    plain(&words.join(" "))
}

/// These texts without the sentences that many of them share.
pub(super) fn lean(texts: &[&str]) -> Vec<String> {
    let mut count: HashMap<String, usize> = HashMap::new();
    let split: Vec<Vec<(&str, String)>> = texts
        .iter()
        .map(|t| {
            let all = sentences(t).into_iter();
            all.map(|s| (s, same(s))).collect()
        })
        .collect();
    for t in &split {
        let once: HashSet<&String> = t.iter().map(|s| &s.1).collect();
        for s in once {
            *count.entry(s.clone()).or_default() += 1;
        }
    }
    let most = SHARED.max((SHARE * texts.len() as f32).ceil() as usize);
    split
        .iter()
        .map(|t| {
            let own = t.iter().filter(|s| count[&s.1] < most);
            own.map(|s| s.0.trim()).collect::<Vec<_>>().join(" ")
        })
        .collect()
}

/// What a long text says about something, in at most so many characters: its first sentence and
/// those with the most words in common, where numbers count as well, in their order.
pub(super) fn passages(text: &str, about: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_string();
    }
    let wanted: HashSet<String> = stems(about).collect();
    let all = sentences(text);
    let tells = |s: &str| {
        let mine: HashSet<String> = stems(s).collect();
        let number = s.chars().any(|c| c.is_ascii_digit());
        mine.intersection(&wanted).count() as f32 + if number { 0.5 } else { 0.0 }
    };
    let mut order: Vec<(usize, f32)> = all.iter().map(|s| tells(s)).enumerate().collect();
    order[1..].sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut left = most;
    let mut shown: Vec<usize> = Vec::new();
    for (i, _) in order {
        let long = all[i].chars().count() + 3;
        if long <= left {
            left -= long;
            shown.push(i);
        }
    }
    shown.sort_unstable();
    let mut out = String::new();
    let mut next = 0;
    for i in shown {
        out.push_str(if i == next { " " } else { " … " });
        out.push_str(all[i].trim());
        next = i + 1;
    }
    match out.trim() {
        // one long sentence
        "" => crate::analyzer::clip(text, most),
        out => out.to_string(),
    }
}

/// The words of texts, weighted.
pub(super) struct Words {
    /// Of each text: its words by number, with their weight; the squares add up to 1
    all: Vec<Vec<(u32, f32)>>,
}

impl Words {
    /// Of texts with a title and the rest.
    pub fn of(texts: &[(&str, &str)]) -> Self {
        let mut number: HashMap<String, u32> = HashMap::new();
        let mut having: Vec<f32> = Vec::new();
        let mut all: Vec<HashMap<u32, f32>> = Vec::with_capacity(texts.len());
        for (title, rest) in texts {
            let mut mine: HashMap<u32, f32> = HashMap::new();
            for (text, counts) in [(title, TITLE), (rest, 1.0)] {
                for w in stems(text) {
                    let next = number.len() as u32;
                    let id = *number.entry(w).or_insert(next);
                    *mine.entry(id).or_default() += counts;
                }
            }
            having.resize(number.len(), 0.0);
            mine.keys().for_each(|id| having[*id as usize] += 1.0);
            all.push(mine);
        }
        let n = texts.len() as f32;
        // a word that comes up again adds less each time
        let weight = |id: u32, count: f32| {
            let rare = (1.0 + (n - having[id as usize] + 0.5) / (having[id as usize] + 0.5)).ln();
            rare * count / (count + 1.2)
        };
        let of_length_1 = |m: HashMap<u32, f32>| {
            let mut v: Vec<(u32, f32)> = m.into_iter().map(|(id, c)| (id, weight(id, c))).collect();
            let length = v.iter().map(|x| x.1 * x.1).sum::<f32>().sqrt();
            v.iter_mut()
                .for_each(|x| x.1 /= length.max(f32::MIN_POSITIVE));
            v.sort_unstable_by_key(|x| x.0);
            v
        };
        Words {
            all: all.into_iter().map(of_length_1).collect(),
        }
    }

    pub fn sim(&self, a: usize, b: usize) -> f32 {
        let (x, y) = (&self.all[a], &self.all[b]);
        let (mut i, mut j, mut sum) = (0, 0, 0.0);
        while let (Some(p), Some(q)) = (x.get(i), y.get(j)) {
            match p.0.cmp(&q.0) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    sum += p.1 * q.1;
                    (i, j) = (i + 1, j + 1);
                }
            }
        }
        sum
    }
}

/// A capability that a need may be about.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Near {
    /// Its place among the capabilities
    pub at: usize,
    /// Linked with the need in Jira
    pub linked: bool,
    /// Its text is alike enough for a match not to be doubtful
    pub like: bool,
}

/// The best first, each with how alike it is on a scale from the average (0) to the best (1).
fn ranked(sims: &[f32]) -> Vec<(usize, f32)> {
    let mean = sims.iter().sum::<f32>() / sims.len().max(1) as f32;
    let mut all: Vec<(usize, f32)> = sims.iter().copied().enumerate().collect();
    all.retain(|x| x.1 > 0.0);
    all.sort_by(|a, b| b.1.total_cmp(&a.1));
    let range = all.first().map_or(1.0, |b| (b.1 - mean).max(f32::EPSILON));
    all.iter_mut().for_each(|x| x.1 = (x.1 - mean) / range);
    all
}

/// Whether one is about as alike as the best of them.
fn is_close(sims: &[f32], at: usize) -> bool {
    let mean = sims.iter().sum::<f32>() / sims.len().max(1) as f32;
    let best = sims.iter().copied().fold(0.0, f32::max);
    sims[at] > 0.0 && sims[at] - mean >= CLOSE * (best - mean)
}

/// The capabilities to show with a need. `words`: how alike each is by [`Words`]; `meaning`: by
/// the embedding model, and from where on that is a match. The two find different ones, so they
/// take turns.
pub(super) fn pick(words: &[f32], meaning: Option<(&[f32], f32)>, linked: &[bool]) -> Vec<Near> {
    let by_words = ranked(words);
    let by_meaning = meaning.map_or(vec![], |m| ranked(m.0));
    let mut out: Vec<usize> = Vec::new();
    let first = if by_meaning.is_empty() {
        &by_words
    } else {
        &by_meaning
    };
    out.extend(first.iter().map(|x| x.0).filter(|i| linked[*i]));
    out.extend((0..linked.len()).filter(|i| linked[*i] && first.iter().all(|x| x.0 != *i)));
    out.truncate(LINKED);
    let of_links = out.len();
    for turn in 0..by_words.len().max(by_meaning.len()) {
        for list in [&by_meaning, &by_words] {
            let Some((i, sim)) = list.get(turn).filter(|x| !out.contains(&x.0)) else {
                continue;
            };
            let shown = out.len() - of_links;
            if shown < LEAST || (shown < MOST && *sim >= OF_BEST) {
                out.push(*i);
            }
        }
        if out.len() - of_links >= MOST {
            break;
        }
    }
    let near = out.into_iter().map(|i| Near {
        at: i,
        linked: linked[i],
        like: is_like(words, meaning, i),
    });
    near.collect()
}

fn is_like(words: &[f32], meaning: Option<(&[f32], f32)>, at: usize) -> bool {
    words[at] >= LIKE || meaning.is_some_and(|(m, from)| m[at] >= from)
}

/// The capabilities to show with a need that was compared before and is open only for those that
/// are `new`. None: it has nothing to do with them.
pub(super) fn with_new(
    mut near: Vec<Near>,
    words: &[f32],
    meaning: Option<(&[f32], f32)>,
    new: &[usize],
) -> Option<Vec<Near>> {
    let mut any = false;
    let mut more = 0;
    for &at in new {
        if near.iter().any(|x| x.at == at) {
            any = true;
        } else if more < LEAST
            && (is_close(words, at) || meaning.is_some_and(|m| is_close(m.0, at)))
        {
            // many like it do not crowd it out
            (any, more) = (true, more + 1);
            near.push(Near {
                at,
                linked: false,
                like: is_like(words, meaning, at),
            });
        }
    }
    any.then_some(near)
}

/// The capabilities to show with a need once the AI has named likely ones by their titles: the
/// linked ones, those `named`, then the similar ones while there is room.
pub(super) fn with_named(near: &[Near], named: &[usize]) -> Vec<Near> {
    let of = |at: usize| near.iter().find(|x| x.at == at).copied();
    let mut out: Vec<Near> = near.iter().filter(|x| x.linked).copied().collect();
    let linked = out.len();
    let new = named.iter().map(|&at| {
        of(at).unwrap_or(Near {
            at,
            linked: false,
            like: false,
        })
    });
    for x in new.chain(near.iter().copied()) {
        if out.len() - linked < MOST && !out.iter().any(|o| o.at == x.at) {
            out.push(x);
        }
    }
    out
}

/// Whether somebody linked a need with a capability in Jira, themselves or by a story of it.
pub(super) fn is_linked(need: &Ability, c: &Ability) -> bool {
    let of_need = |key: &String| *key == need.key || need.stories.contains(key);
    need.links.contains(&c.key) || c.links.iter().any(of_need)
}

/// The words of a text in the form they have in common with their other forms.
pub(super) fn stems_of(text: &str) -> Vec<String> {
    stems(text).collect()
}

/// Whether a text (with its `words`) uses a term (with the words of its name), in any form.
pub(super) fn is_called(text: &str, words: &[String], name: &str, of_name: &[String]) -> bool {
    if of_name.is_empty() {
        // an abbreviation of two letters
        return crate::knowledge::mentions(text, name);
    }
    let same = |(a, b): (&String, &String)| {
        let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
        a == b || (short.chars().count() >= 4 && long.starts_with(short.as_str()))
    };
    (words.windows(of_name.len())).any(|w| w.iter().zip(of_name).all(same))
}

/// The two say the same, word for word: the AI need not be asked.
pub(super) fn is_same(a: &Ability, b: &Ability) -> bool {
    let words = |t: &str| t.split_whitespace().count();
    // two titles of a word or two can still mean different things
    (words(&a.text) >= 3 || !a.body.trim().is_empty())
        && same(&a.text) == same(&b.text)
        && same(&a.body) == same(&b.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_ai_named_is_shown_before_what_has_similar_words() {
        let near = |at, linked, like| Near { at, linked, like };
        let by_words: Vec<Near> = (0..9).map(|i| near(i, i == 8, i < 2)).collect();
        let shown = with_named(&by_words, &[40, 1]);
        let places: Vec<usize> = shown.iter().map(|x| x.at).collect();
        assert_eq!(places, [8, 40, 1, 0, 2, 3, 4, 5, 6]);
        assert_eq!(shown[1], near(40, false, false));
        assert_eq!(shown[2], near(1, false, true));
        assert_eq!(with_named(&[], &[3]), [near(3, false, false)]);
    }

    #[test]
    fn words_count_in_all_their_forms() {
        for (a, b) in [
            ("tracks", "tracking"),
            ("copies", "copy"),
            ("planning", "plans"),
            ("messages", "message"),
            ("haritalar", "harita"),
            ("sending", "sends"),
            ("İzleme", "izleme"),
        ] {
            assert_eq!(stems(a).next(), stems(b).next(), "{a} {b}");
        }
        assert_ne!(stems("station").next(), stems("state").next());
        // short words tell only with a number in them
        assert_eq!(stems("of an A4 page on x").collect::<Vec<_>>(), ["a4"]);
    }

    #[test]
    fn rare_words_tell_more() {
        let texts = [
            ("Show the weather", "The operator sees wind and rain"),
            ("Weather layer", "Wind and rain are shown to the operator"),
            ("Show a track", "The operator sees the track"),
            ("Show a route", "The operator sees the route"),
            ("Show a unit", "The operator sees the unit"),
        ];
        let w = Words::of(&texts);
        assert!(
            w.sim(0, 1) > 3.0 * w.sim(0, 2),
            "{} {}",
            w.sim(0, 1),
            w.sim(0, 2)
        );
        assert!((w.sim(0, 0) - 1.0).abs() < 1e-4);
        assert_eq!(Words::of(&[("", ""), ("a b", "")]).sim(0, 1), 0.0);
    }

    #[test]
    fn sentences_of_a_template_are_left_out() {
        let done = "The feature is documented. Tests are written and passed.";
        let all: Vec<String> = (0..20)
            .map(|i| match i {
                0..=9 => format!("Speed of 1.{i} m/s is shown. {done}"),
                _ => format!("Colour {i} is shown\n- in the list\n- on the map"),
            })
            .collect();
        let texts: Vec<&str> = all.iter().map(String::as_str).collect();
        let lean = lean(&texts);
        assert_eq!(lean[3], "Speed of 1.3 m/s is shown.");
        assert_eq!(lean[12], "Colour 12 is shown");
        // what only a few have in common is theirs
        assert_eq!(super::lean(&texts[..7])[3], all[3]);
    }

    #[test]
    fn a_long_text_is_cut_to_what_matters() {
        let text = "The map shows tracks. Colours can be chosen by the user in the settings. \
                    Tracks are refreshed every 5 s. The legend is printed below the map. \
                    Old tracks are removed.";
        assert_eq!(passages(text, "Refresh the tracks", 500), text);
        assert_eq!(
            passages(text, "Refresh the tracks", 90),
            "The map shows tracks. … Tracks are refreshed every 5 s. … Old tracks are removed."
        );
        let long = "word ".repeat(50);
        assert!(passages(&long, "x", 20).starts_with("word word word"));
        assert!(passages(&long, "x", 20).len() < 40);
    }

    #[test]
    fn the_same_text_is_seen_as_the_same() {
        let a = |text: &str, body: &str| Ability {
            text: text.into(),
            body: body.into(),
            ..Default::default()
        };
        assert!(is_same(
            &a("Show the wind layer.", ""),
            &a("show the  wind layer", "")
        ));
        assert!(is_same(&a("Search", "By name."), &a("Search", "by name")));
        assert!(!is_same(&a("Search", "By name."), &a("Search", "By city.")));
        assert!(!is_same(&a("Search", ""), &a("Search", "")), "too short");
    }

    #[test]
    fn the_best_of_words_and_meaning_are_shown() {
        let at = |n: Vec<Near>| n.iter().map(|n| n.at).collect::<Vec<_>>();
        let none = [false; 6];
        // at least three, more only when they are nearly as good
        let words = [0.9, 0.1, 0.1, 0.05, 0.05, 0.0];
        assert_eq!(at(pick(&words, None, &none)), [0, 1, 2]);
        let words = [0.9, 0.8, 0.8, 0.7, 0.05, 0.0];
        assert_eq!(at(pick(&words, None, &none)), [0, 1, 2, 3]);
        // each finds what the other one does not
        let meaning = [0.4, 0.4, 0.4, 0.4, 0.9, 0.4];
        let near = pick(&words, Some((&meaning, 0.7)), &none);
        assert_eq!(at(near.clone())[..2], [4, 0]);
        assert!(near[0].like && near[1].like);
        // linked ones come first, whatever they say
        let linked = [false, false, false, false, false, true];
        let near = pick(&words, None, &linked);
        assert_eq!(at(near.clone()), [5, 0, 1, 2, 3]);
        assert!(near[0].linked && !near[0].like);
        // a new one is shown although eight others are as good
        let mut words = [0.05; 40];
        words[..8].fill(0.9);
        words[8] = 0.8;
        let near = pick(&words, None, &[false; 40]);
        assert_eq!(near.len(), MOST);
        let shown = |new: &[usize]| with_new(near.clone(), &words, None, new).map(at);
        assert_eq!(shown(&[8]), Some(vec![0, 1, 2, 3, 4, 5, 6, 7, 8]));
        assert_eq!(shown(&[2, 9]), Some(vec![0, 1, 2, 3, 4, 5, 6, 7]));
        assert_eq!(shown(&[9]), None);
        assert!(pick(&[], None, &[]).is_empty());
        assert!(pick(&[0.0; 6], None, &none).is_empty());
    }

    #[test]
    fn the_same_title_in_other_words() {
        let titles = [
            "Customer can see their invoices",
            "Customers see their invoices",
            "Customer can update their address",
            "Customer can delete their account",
            "Import waypoints from a CSV file",
            "Send an alarm by email",
            "Send an alarm by SMS",
            "Waypoints are imported from CSV",
            "Harita çevrimdışı kullanılır",
            "Çevrimdışı harita kullanımı",
        ];
        let w = Words::of(&titles.map(|t| (t, "")));
        let same = |a: usize, b: usize| w.sim(a, b) >= SAME;
        assert!(same(0, 1) && same(4, 7) && same(8, 9));
        // the same user or the same verb is not enough
        assert!(!same(0, 2) && !same(0, 3) && !same(2, 3) && !same(5, 6));
    }
}
