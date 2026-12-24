//! What a project calls things: the terms of its Project knowledge, and those of the products it
//! uses. "Assembly area: an area drawn on the map" tells the AI, and the search for similar texts,
//! that a requirement is about something the product calls by another name.
use anyhow::Result;

use super::near::{is_called, stems_of};
use super::Map;
use crate::analyzer::clip;
use crate::store::Store;

/// Terms that are told with one requirement, and the characters of a meaning.
const MOST: usize = 6;
const MEANING: usize = 160;

struct Term {
    name: String,
    /// The words of its name, in the form they have in common with their other forms
    words: Vec<String>,
    meaning: String,
}

impl Term {
    fn line(&self) -> String {
        format!("{}: {}", self.name, self.meaning)
    }
}

/// The terms that count for the requirements of an item.
#[derive(Default)]
pub struct Terms(Vec<Term>);

impl Terms {
    /// Of (term, meaning); the first meaning of a term counts.
    pub fn new(all: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut out: Vec<Term> = Vec::new();
        for (name, meaning) in all {
            let (name, meaning) = (name.trim(), meaning.trim());
            let known = |t: &Term| t.name.to_lowercase() == name.to_lowercase();
            if name.is_empty() || meaning.is_empty() || out.iter().any(known) {
                continue;
            }
            out.push(Term {
                name: name.into(),
                words: stems_of(name),
                meaning: clip(meaning, MEANING),
            });
        }
        Terms(out)
    }

    /// Of an item: those of its own project first, then those of what it is related to.
    pub fn of(store: &Store, map: &Map, id: &str) -> Result<Self> {
        let of = map.relations.iter().filter(|r| r.from == id);
        let mut projects: Vec<&str> = Vec::new();
        for i in std::iter::once(id).chain(of.map(|r| r.to.as_str())) {
            let project = map.item(i).map(|i| i.project.as_str());
            projects.extend(project.filter(|p| !projects.contains(p)));
        }
        let mut all = Vec::new();
        for p in projects {
            all.extend(crate::knowledge::own_terms(store, p)?);
        }
        Ok(Terms::new(all))
    }

    /// The terms that a text uses, as "term: meaning": those of its title first.
    pub fn said(&self, title: &str, body: &str) -> Vec<String> {
        if self.0.is_empty() {
            return vec![];
        }
        let texts = [title, body].map(|t| (t, stems_of(t)));
        let mut out: Vec<String> = Vec::new();
        for (text, words) in &texts {
            for t in &self.0 {
                let line = t.line();
                if out.len() < MOST && is_called(text, words, &t.name, &t.words) {
                    out.extend((!out.contains(&line)).then_some(line));
                }
            }
        }
        out
    }

    /// Whether a term still has the meaning it had.
    pub fn knows(&self, line: &str) -> bool {
        self.0.iter().any(|t| t.line() == line)
    }
}

/// What the terms mean, without their names.
pub(super) fn meanings(said: &[String]) -> String {
    let of = said.iter().filter_map(|l| l.split_once(": "));
    of.map(|x| x.1).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terms(all: &[(&str, &str)]) -> Terms {
        Terms::new(all.iter().map(|(t, m)| (t.to_string(), m.to_string())))
    }

    #[test]
    fn a_term_is_found_in_all_its_forms() {
        let t = terms(&[
            ("Assembly area", "an area drawn on the map"),
            ("assembly area", "something else"),
            ("AO", "area of operations"),
            ("Toplanma bölgesi", "haritada çizilen alan"),
            ("", "nothing"),
        ]);
        let said = |title: &str, body: &str| t.said(title, body);
        let area = "Assembly area: an area drawn on the map";
        assert_eq!(said("Enter the assembly areas of a unit", ""), [area]);
        assert_eq!(said("Show units", "All units in an Assembly Area."), [area]);
        assert_eq!(said("Areas for the assembly", "").len(), 0);
        assert_eq!(
            said("Restricted areas", "They are for the assembly.").len(),
            0
        );
        assert_eq!(said("Show the AO", ""), ["AO: area of operations"]);
        assert_eq!(said("Show the chaos", "").len(), 0);
        let of_tr = "Toplanma bölgesi: haritada çizilen alan";
        assert_eq!(said("Toplanma bölgeleri girilebilmeli", ""), [of_tr]);
        // with and without the body, the first ones are the same
        let both = said("Show the AO", "It has assembly areas.");
        assert_eq!(both, ["AO: area of operations", area]);
        assert!(t.knows(area) && !t.knows("Assembly area: something else"));
        assert_eq!(
            meanings(&both),
            "area of operations an area drawn on the map"
        );
    }
}
