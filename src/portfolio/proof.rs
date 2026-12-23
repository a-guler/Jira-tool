//! Whether a match between a need and capabilities stands: the AI has to quote the words of the
//! product that say so, and what is doubtful is looked at a second time, strictly.
use std::collections::BTreeSet;

use super::compare::Match;
use super::read::Ability;
use super::{COVERED, PARTIAL};

/// How a match is marked for which no words of the product could be quoted.
pub const UNPROVEN: &str = "unproven";

/// So much of a quote has to be in the text of the capabilities.
const QUOTED: f32 = 0.75;

pub const DOUBT_SYSTEM: &str = "You are a systems engineer who checks the result of a comparison. \
For each numbered need of a project, capabilities of a product were named that are said to do it, \
completely or in part. Many of these results are wrong: the capability only shares a word, a \
subject, a screen or a device with the need. You get each need with the capabilities named for it.
For each need answer:
- capabilities: the keys of those that really do what the need asks for, or a part of it; only keys \
  listed under that need; often none.
- quote: the words of their text that say so, copied exactly and not translated, at most 25 words; \
  empty when there are none.
- verdict: covered (they do all of it as they are), partial (they do a part of it, or with other \
  limits, conditions, data or interfaces) or missing (they do something else).
- delta: for partial and missing, what the project has to add or change, in one short sentence \
  that names the behaviour, limit or condition; else empty.
- kind: for partial and missing, what the delta is about: limit, interface, data, environment or \
  function; else none.
Be strict. Ask what the product does according to its text, and whether that is what the need asks \
for: the same action on the same thing for the same purpose. Do not assume what the text does not \
say. Without words to quote, the verdict is missing. Answer for every need, by its number.";

fn words(text: &str) -> BTreeSet<String> {
    let text = text.to_lowercase();
    let all = text.split(|c: char| !c.is_alphanumeric());
    let tells = |w: &&str| w.chars().count() > 2 || w.chars().any(|c| c.is_ascii_digit());
    all.filter(|w| !w.is_empty())
        .filter(tells)
        .map(String::from)
        .collect()
}

/// Whether the quote is from the text of these capabilities.
pub(super) fn is_quoted<'a>(quote: &str, from: impl Iterator<Item = &'a Ability>) -> bool {
    let quote = words(quote);
    if quote.is_empty() {
        return false;
    }
    let mut there = BTreeSet::new();
    for c in from {
        there.extend(words(&format!("{} {} {}", c.key, c.text, c.body)));
    }
    quote.intersection(&there).count() as f32 >= QUOTED * quote.len() as f32
}

/// Whether a match says that a product does something, which has to be shown.
pub(super) fn claims(m: &Match) -> bool {
    m.how == "ai" && (m.status == COVERED || m.status == PARTIAL)
}

/// Whether to look again: nothing of the product was quoted, or what was named is not even alike
/// (less than `like`) and nobody linked it. `near`: what was shown, as places in `offers`.
pub(super) fn is_doubtful(
    m: &Match,
    near: &[(usize, f32, bool)],
    offers: &[Ability],
    like: f32,
) -> bool {
    let picked = || near.iter().filter(|x| m.caps.contains_key(&offers[x.0].id));
    claims(m)
        && (!is_quoted(&m.quote, picked().map(|x| &offers[x.0]))
            || !picked().any(|x| x.2 || x.1 >= like))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn ability(id: &str, text: &str, body: &str) -> Ability {
        Ability {
            id: id.into(),
            key: id.into(),
            text: text.into(),
            body: body.into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_quote_has_to_be_in_the_text() {
        let c = [ability(
            "P-1",
            "Take a card payment",
            "Customers pay with a credit or debit card on the payment page.",
        )];
        let quoted = |q: &str| is_quoted(q, c.iter());
        assert!(quoted("pay with a credit or debit card"));
        assert!(quoted("\"Customers pay with a credit card\""));
        assert!(!quoted("pay contactless at the terminal up to 50 EUR"));
        assert!(!quoted(""));
        assert!(!quoted("a – b"));
        let tr = [ability("P-2", "İzleri haritada göster", "")];
        assert!(
            is_quoted("izleri haritada göster", tr.iter())
                || is_quoted("İzleri haritada göster", tr.iter())
        );
    }

    #[test]
    fn what_is_not_shown_or_not_alike_is_looked_at_again() {
        let offers = [
            ability("P-1", "Search products by name", ""),
            ability("P-2", "Draw a map layer", ""),
        ];
        let m = |cap: &str, quote: &str| Match {
            status: COVERED.into(),
            how: "ai".into(),
            caps: BTreeMap::from([(cap.to_string(), "h".to_string())]),
            quote: quote.into(),
            ..Default::default()
        };
        let near = [(0usize, 0.8f32, false), (1, 0.2, false)];
        let doubtful = |m: &Match| is_doubtful(m, &near, &offers, 0.6);
        assert!(!doubtful(&m("P-1", "search products by name")));
        assert!(doubtful(&m("P-1", "")), "nothing quoted");
        assert!(doubtful(&m("P-2", "draw a map layer")), "not alike");
        // the team linked it: only the quote counts
        let near = [(1usize, 0.2f32, true)];
        assert!(!is_doubtful(
            &m("P-2", "draw a map layer"),
            &near,
            &offers,
            0.6
        ));
        assert!(is_doubtful(&m("P-2", ""), &near, &offers, 0.6));
        // nothing is claimed
        let mut no = m("P-1", "");
        no.status = super::super::MISSING.into();
        assert!(!doubtful(&no));
    }
}
