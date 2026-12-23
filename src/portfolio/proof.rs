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

fn words(text: &str) -> BTreeSet<String> {
    let text = super::near::plain(text);
    let all = text.split(|c: char| !c.is_alphanumeric());
    let tells = |w: &&str| w.chars().count() > 2 || w.chars().any(|c| c.is_ascii_digit());
    all.filter(|w| !w.is_empty())
        .filter(tells)
        .map(String::from)
        .collect()
}

/// Whether the quote is from the text of this capability.
pub(super) fn is_quoted(quote: &str, from: &Ability) -> bool {
    let quote = words(quote);
    let there = words(&format!("{} {} {}", from.key, from.text, from.body));
    let said = quote.intersection(&there).count() as f32;
    !quote.is_empty() && said >= QUOTED * quote.len() as f32
}

/// Whether a match says that a product does something, which has to be shown.
pub(super) fn claims(m: &Match) -> bool {
    m.how == "ai" && (m.status == COVERED || m.status == PARTIAL)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let c = ability(
            "P-1",
            "Take a card payment",
            "Customers pay with a credit or debit card on the payment page.",
        );
        let quoted = |q: &str| is_quoted(q, &c);
        assert!(quoted("pay with a credit or debit card"));
        assert!(quoted("\"Customers pay with a credit card\""));
        assert!(!quoted("pay contactless at the terminal up to 50 EUR"));
        assert!(!quoted(""));
        assert!(!quoted("a – b"));
        let tr = ability("P-2", "İzleri haritada göster", "");
        assert!(is_quoted("izleri haritada göster", &tr));
        assert!(is_quoted("İzleri haritada göster", &tr));
    }
}
