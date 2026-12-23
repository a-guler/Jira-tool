//! A standard as the app knows it: chapters, their clauses with the rules in them, tables,
//! definitions and figures, each with the page it is on, and what the reader is not sure about.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::layout::{self, Grid, Line};
use super::page::{Bounds, Drawn, Mark, Page, Turn};
use super::tables::{self, Piece};

macro_rules! pattern {
    ($vis:vis $name:ident, $re:expr) => {
        $vis static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($re).expect("a valid pattern"));
    };
}

/// How binding a sentence is.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Hash, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    May,
    #[default]
    Should,
    Must,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Rule {
    pub text: String,
    pub strength: Strength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Clause,
    Table,
    Figure,
    Definition,
}

/// What a clause or table holds: it decides how its tests are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// Nothing to test: an explanation, a reference, a definition
    #[default]
    Info,
    Rules,
    Limits,
    Conditions,
    Procedure,
    /// A table of allowed codes or values
    Codes,
    /// A table of fields with their length, type …
    Fields,
    /// A table that shows how something looks
    Pictures,
    /// Another table, read as rules about its rows
    Values,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Item {
    /// Its place in the document, from 1
    pub id: u32,
    pub chapter: String,
    pub kind: Kind,
    /// Its number in the document: "5.3.1", "TABLE A-III"
    pub number: String,
    pub title: String,
    pub text: String,
    pub page: u32,
    pub to: u32,
    pub content: Content,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<tables::Table>,
    /// Where a figure is, on `page`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<[f32; 4]>,
    /// Corrected by hand: the print of what was read (`compare::print`)
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub was: String,
    /// The conformance level or class it belongs to, as the document says it: "Level 2", "AA"
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub level: String,
    /// It describes the test for the requirements with these numbers (`checks`)
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// Foreword, scope, references, notes, index: nothing in it is tested
    Info,
    Definitions,
    Abbreviations,
    #[default]
    Main,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct Chapter {
    /// Unique in the document: its number, or a made-up one
    pub id: String,
    pub number: String,
    pub title: String,
    /// 1 = a chapter or annex, 2 = a section of it, 3
    pub level: u8,
    pub page: u32,
    pub to: u32,
    pub part: Part,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub annex: bool,
}

/// Something the reader is not sure about.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Notice {
    pub page: u32,
    /// no_text | signs | gap | contents | columns | no_table | no_figure
    pub kind: String,
    #[serde(default)]
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Marking {
    pub text: String,
    pub pages: usize,
    /// Nothing of the document is sent until someone allows it
    pub locks: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reading {
    pub name: String,
    pub title: String,
    pub edition: String,
    pub pages: usize,
    pub chapters: Vec<Chapter>,
    pub items: Vec<Item>,
    pub notices: Vec<Notice>,
    pub markings: Vec<Marking>,
    /// The pages whose text is turned: page → how
    pub turned: BTreeMap<u32, Turn>,
    pub wording: Wording,
}

/// How a document writes its requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Wording {
    /// Only words in capitals are binding (MUST, SHOULD, MAY)
    #[serde(default)]
    pub capitals: bool,
    /// As commands, with a discussion after them: "Enforce approved authorizations …"
    #[serde(default)]
    pub commands: bool,
}

/// What a file says about itself, apart from its pages.
#[derive(Debug, Clone, Default)]
pub struct About {
    pub title: String,
    pub marks: Vec<Mark>,
}

pattern!(
    MUST,
    r"(?ix)
    \b( shall | must | cannot | can\ not | may\ not | (is|are)\ (required|mandatory|prohibited|not\ (allowed|permitted))
      | (is|are)\ to\ (be|have|use|contain|include|provide|follow|comply|ensure) )\b
    | \wm[ae]l[ıi]d[ıi]r(lar|ler)?\b | \wm[ae]l[ıi](lar|ler)?\s*([.;:!,]|$)
    | \w(acakt[ıi]r|ecekt[ıi]r)(lar|ler)?\b
    | \b( zorunludur | zorunda(d[ıi]r(lar)?)? | mecburidir | gerekir | gereklidir | gerekmektedir | şartt[ıi]r
      | yasakt[ıi]r )"
);
pattern!(
    SHOULD,
    r"(?i)\b(should|(is|are) (recommended|encouraged|advised)|önerilir|tavsiye edilir|önerilmektedir)"
);
pattern!(
    MAY,
    r"(?i)\b(may|(is|are) (optional|permitted|allowed))\b|\w[ae]bilir(ler)?\b|\b(isteğe bağlıdır|opsiyoneldir)"
);
pattern!(
    LIMIT,
    r"(?i)\b(at least|at most|no (more|less|fewer|greater) than|not (exceed|be (less|more|greater)|less|more|greater)|maximum|minimum|(greater|less|more|fewer|higher|lower|larger|smaller) than|up to|between \S+ and|within|range of|en az|en fazla|en çok|azami|asgari|aralığında|arasında)\b|[<>≤≥±]|\+/-"
);
pattern!(
    NUMBER,
    r"\d|\b(one|two|three|four|five|six|seven|eight|nine|ten)\b"
);
pattern!(
    IF,
    r"(?i)\b(if|when|whenever|unless|where|in case|in the event|depending on|only when|otherwise|ise|eğer|durumunda|halinde|olduğunda|sürece|aksi)\b"
);
pattern!(
    ORDER,
    r"(?i)\b(step \d|first(ly)?|then|next|after(wards)?|before|finally|subsequent(ly)?|sequence|in the following order|procedure|followed by|upon (receipt|completion)|adım|önce|sonra|sırasıyla|ardından|prosedür)\b"
);
pattern!(
    HEAD_NUMBER,
    r"^(?:([A-Z])[.\-])?(\d{1,4}(?:\s?\.\d{1,3}){0,9})[.)]?(?:\s+|$)"
);
pattern!(
    ANNEX,
    r"(?i)^(appendix|annex|enclosure|ek|supplement|attachment)\s+([A-Z]{1,2}|\d{1,2}|[IVX]{1,5})\b\s*[.:–-]?\s*(.*)$"
);
pattern!(
    DIVISION,
    r"(?i)^(chapter|part|section|bölüm|kısım|volume)\s+([A-Z]|\d{1,3}|[IVX]{1,6})\b\s*[.:–-]?\s*(.*)$"
);
pattern!(
    PLAIN_CHAPTER,
    r"(?i)^(foreword|preface|introduction|concluding material|index|bibliography|references|glossary|record of changes|record of (specific )?reservations|summary of changes?|executive summary|abbreviations|definitions|terms and definitions|acronyms|acknowledge?ments?|lexicon|önsöz|giriş|kaynakça|kaynaklar|dizin|sözlük|kısaltmalar|tanımlar|terimler)$"
);
pattern!(
    CONTENTS,
    r"(?i)^(table of )?contents( *[-–] *continued)?$|^içindekiler$|^list of (tables|figures|illustrations)$"
);
pattern!(
    CONTENTS_LINE,
    r"^(.*?)\s*(?:(?:\.\s?){4,}|(?:[-–_]\s?){4,}|…{2,})[\s.]*([A-Z]{0,2}-?\d{1,4}|[ivxl]{1,6})$"
);
pattern!(
    CAPTION,
    r"(?i)^(table|tablo|çizelge|figure|fig\.|şekil)\s+([A-Z]{0,3}[-.–]?(?:\d{1,3}(?:[-.–]\d{1,3})*[a-z]?|[IVXLC]{1,7}(?:[-.–]\d{1,3})?)|[A-Z])\s*(?:[.:–—-]+\s*|\s+|$)(.*)$"
);
pattern!(
    CONTINUED,
    r"(?i)[\s,.–—(-]*\(?(continued|cont['’.]?d?\.?|devam[ıi]?)\)?\s*\.?$"
);
pattern!(
    LIST_MARK,
    r"^(?:\(?[a-zğışç]{1,2}[.)]|\(?\d{1,3}[)]|\d{1,2}\.|[-•*▪●◦–—‣⁃o·])\s+\S"
);
pattern!(
    NOTE,
    r"(?i)^\(?(notes?|examples?|not|notlar|örnek|dikkat|caution|warning)\)?\s*\d*\s*[:.–-]"
);
pattern!(
    INFORMATIVE,
    r"(?i)(this (appendix|annex|section) is (not a mandatory part|informative|for information|for guidance)|intended for guidance only|for information only|\(informative\)|bilgi amaçlıdır|\(bilgi için\))"
);
pattern!(
    pub(super) NAME,
    r"(?i)\b(MIL-(?:STD|DTL|PRF|HDBK|SPEC|I)-\d+(?:-\d+)?[A-Z]?|DOD-STD-\d+[A-Z]?|STANAG\s*(?:No\.?\s*)?\d{4}|STANREC\s*\d+|(?:APP|AEP|ATP|AJP|AQAP|AEDP|ADatP|ACP|AOP|AAP|STANAG|AECTP|ADMP|ALP|MC)-\d+(?:\.\d+)*(?:\s?\(?[A-Z]\)?)?(?:\(\d\))?|ISO(?:/IEC)?(?:/IEEE)?\s*\d+(?:-\d+)?(?::\d{4})?|IEC\s*\d+(?:-\d+)*|IEEE\s*(?:Std\s*)?\d+(?:\.\d+)*|DO-\d+[A-Z]?|(?-i:EN|TS|TR|ES|EG|GS)\s\d{3}\s\d{3}(?:-\d+)*|EN\s*\d+(?:-\d+)*|TS(?:\s?EN)?\s*\d+(?:-\d+)*|ARINC\s*\d+|RFC\s*\d+|DEF\s?STAN\s*[\d-]+)"
);
// a designation of any other publisher, alone in the header: "XS-4100A", "ABC-SPEC-0012 B"
pattern!(
    OWN_NAME,
    r"^[A-Z]{2,}[A-Z0-9]*(?:[ /-][A-Z0-9]+){0,4}[ /-]\d[\dA-Z./()-]*(?: [A-Z])?$"
);
// "Annex B to STANAG 1234"
pattern!(REFERS, r"(?i)^(to|of)\b");
pattern!(
    NO_NAME,
    r"(?i)^(page|sayfa|rev|revision|edition|version|issue|chapter|section|part|appendix|annex|table|figure|draft|copy|bölüm|ek|tablo|şekil|sürüm)\b"
);
pattern!(
    pub(super) EDITION,
    r"(?i)\b(edition\s+(?-i:[A-Z]|[IVX]+|\d+)\b(?:,?\s*version\s+\d+)?|(?-i:V)\d+\.\d+\.\d+|\(edition\s+\d+\)|version\s+\d+(?:\.\d+)*|(?-i:v)\d+(?:\.\d+)+|release\s+\d+(?:\.\d+)*|revision\s+(?-i:[A-Z]|[IVX]+|\d+)\b|\d{1,2}\s+(?:january|february|march|april|may|june|july|august|september|october|november|december)\s+\d{4}|(?:january|february|march|april|may|june|july|august|september|october|november|december)\s+(?:\d{1,2},\s*)?\d{4})\b"
);
// a line that is nothing but a marking, at the edge of a page
pattern!(
    LOCKED,
    r"(?i)\b((?:nato|eu)\s*[-/]?\s*(?:restricted|confidential|secret)|cosmic top secret|top secret|secret|confidential|restricted|hizmete özel|çok gizli|gizli|özel|(?:for )?official use only|fouo|cui|controlled unclassified information|commercial[- ]in[- ]confidence|company (?:confidential|proprietary)|proprietary|ticari gizli|şirkete özel|kişiye özel|itar|export controlled|distribution statement [b-fx]\b.*)"
);
pattern!(
    OPEN,
    r"(?i)\b((?:nato|eu)\s*[-/]?\s*unclassified|unclassified|tasnif dışı|not measurement sensitive|distribution statement a\b|approved for public release)"
);
pattern!(
    COPYRIGHT,
    r"(?i)(©|\(c\)\s*\d{4}|copyright|all rights reserved|no part of this (publication|document) may be reproduced|her hakkı saklıdır|telif)"
);

// "Verify that the application …": how lists of requirements to check are written
pattern!(
    TOLD,
    r"(?i)^(?:[-•*▪]\s+|\(?[a-z0-9]{1,2}[.)]\s+)?(?:verify|ensure|make sure|check|confirm|validate|demonstrate)\s+(?:and \w+\s+)?(?:that|whether|all|each|every|the|any|no)\b|\b(?:doğrulayın|emin olun|kontrol edin)(?:uz)?\b"
);
// what is no rule although it has the word of one: a word that is talked about, a month,
// "may or may not"
pattern!(
    NO_RULE,
    r#"(?i)["“”‘'’«]\s*(?:shall|must|should|may|will|can|required|recommended|optional)(?:\s+not)?\s*["“”’'»]|\bmay or may not\b|\bwhether\b[^.;:]{0,80}\bmay\b|\b(?:purpose|aim|goal|objective|intent|intention|idea|role)\b[^.;:]{0,60}?\b(?:is|are|was) to\b"#
);
pattern!(
    MONTH,
    r"\b\d{1,2}\s+May\b|\bMay\s+(?:\d{1,2},\s*)?\d{1,4}\b"
);
// how the words of the document are meant, its rights and its patents: nothing to test
pattern!(
    BOILER,
    r#"(?i)\binterpreted as (?:described|defined|specified)\b|\bkey ?words?\b.*\b(?:must|shall)\b|\bverbal forms?\b|\b(?:the )?words? (?:shall|must|should|may)\b|\bpatent rights?\b|\bintellectual property\b|\bbe reproduced\b|["“]as is["”]|\b(?:without|no) warrant(?:y|ies)\b|\bcopyright (?:notice|holder|owner|statement)s?\b|\bpermission (?:notice|of the publisher)\b"#
);
pattern!(
    CAPITALS,
    r"\b(?:MUST|SHALL|SHOULD|MAY|REQUIRED|RECOMMENDED|OPTIONAL)\b"
);
pattern!(SMALL, r"\b(?:shall|should|may|recommended|optional)\b");
pattern!(CAPITAL_WORDS, r"(?i)\b(?:RFC\s?(?:2119|8174)|BCP\s?14)\b");

pub fn strength(t: &str) -> Option<Strength> {
    strength_in(t, Wording::default())
}

/// A sentence that tells what to do: "Enforce …", "b. Assign account managers".
fn is_command(t: &str) -> bool {
    // (words that are no nouns)
    pattern!(
        SURE,
        r"^(?:(?i:acquire|adopt|align|allocate|allow|analy[sz]e|apply|approve|assess|assign|attach|authenticate|authorize|avoid|bind|choose|classify|collect|communicate|compare|comply|conduct|configure|confirm|connect|coordinate|correct|correlate|create|define|delete|deliver|deny|deploy|describe|designate|destroy|detect|determine|develop|disable|disconnect|display|disseminate|distribute|document|eliminate|employ|enable|encrypt|enforce|ensure|erase|establish|evaluate|exclude|execute|generate|identify|implement|include|incorporate|inform|inspect|insert|install|integrate|invalidate|invoke|isolate|keep|limit|maintain|make|manage|minimi[sz]e|mitigate|notify|obtain|obscure|partition|perform|permit|prevent|produce|prohibit|protect|provide|receive|reduce|refresh|reject|remediate|remove|replace|require|resolve|respond|restore|restrict|retain|retire|retrieve|revoke|sanitize|select|send|separate|specify|store|submit|switch|synchronize|terminate|transmit|uninstall|validate|verify|withhold)\b|\[Selection\b)"
    );
    // (these are nouns too: "Control of …" and "Test procedures are …" tell nothing)
    pattern!(
        ALSO,
        r"^(?i:address|alert|audit|block|change|check|control|design|escort|filter|issue|lock|log|mark|monitor|plan|process|protocol|purge|record|report|review|route|scan|screen|support|test|track|train|transport|update|use)\s+(?:(?i:a|an|the|all|any|each|every|only|that|whether|if|and|or|its|their|access|information|for|in)\b|\[|\p{Ll}+(?:ed|ing|al|ic|ical|ive)?\s\p{Ll}+)"
    );
    pattern!(
        TELLS,
        r"^(?:is|are|was|were|has|have|can|may|will|should|includes?|refers?|provides?|describes?|contains?)$"
    );
    pattern!(
        LINKS,
        r"^(?:that|which|who|when|where|if|as|and|or|to|for|until|whether)$"
    );
    pattern!(
        LEAD,
        r"^(?:(?:[-•*▪●◦–—]|\(?[a-z0-9]{1,3}[.)])\s+)*(?:(?i:control|requirement|practice)\s*:\s+)?(?:(?:When|Where|If|Prior to|Before|After|Upon|At|For|In|As|During|Based on|Within)\b[^.:;,]{3,160},\s+)?(?:(?:Do not|Never)\s+)?(?:\p{L}+ly\s+(?:and\s+\p{L}+ly\s+)?)?"
    );
    let t = t.trim();
    let own = &t[LEAD.find(t).map_or(0, |m| m.end())..];
    // "Refresh token rotation may be used" tells nothing to do, "Employ tools that are …" does
    let tells = || {
        let mut next = own.split(' ').skip(1).take(6);
        let stop = |w: &&str| TELLS.is_match(w) || LINKS.is_match(w);
        next.find(stop).is_some_and(|w| TELLS.is_match(w))
    };
    (SURE.is_match(own) || ALSO.is_match(own)) && !tells()
}

/// What explains the requirements above it: "Discussion: …", "References". In a document of
/// commands it holds no rules.
fn is_explained(t: &str) -> bool {
    pattern!(
        EXPLAINED,
        r"(?i)^(?:discussion|(?:supplemental |implementation |further |additional )?guidance|rationale|explanation|commentary|background|references?|related controls?|source controls?|supporting publications?)\s*(?::|$)"
    );
    EXPLAINED.is_match(t)
}

/// Requirements go on after an explanation: "Control enhancements:", "(2) NAME | OTHER NAME".
fn goes_on(t: &str) -> bool {
    pattern!(
        ON,
        r"^(?:(?i:control enhancements?|control|(?:security )?requirements?|practice|statement)\s*(?::|$)|\(\d{1,3}\)\s+\p{Lu}[\p{Lu}\d ,/&()—–-]+(?:\||$))"
    );
    ON.is_match(t)
}

/// Whether a document writes its requirements as commands: many of its clauses start with one, and
/// few say "shall".
pub(super) fn in_commands(items: &[&Item]) -> bool {
    let (mut told, mut said, mut all) = (0, 0, 0);
    let commands = Wording {
        commands: true,
        ..Default::default()
    };
    for i in items.iter().filter(|i| !is_explained(&i.title)) {
        let Some(first) = i.text.lines().map(str::trim).find(|l| !l.is_empty()) else {
            continue;
        };
        all += 1;
        told += usize::from(is_command(first) && !TOLD.is_match(first));
        let must = |r: &Rule| MUST.is_match(&r.text);
        said += usize::from(rules_of(&i.text, commands).iter().any(must));
    }
    told >= 10 && told * 4 >= all && told > 2 * said
}

/// `capitals`: the document says that only MUST, SHOULD and MAY in capitals are binding. "must"
/// and "shall" in small letters still count: nothing that may be a duty is dropped.
pub fn strength_in(t: &str, Wording { capitals, commands }: Wording) -> Option<Strength> {
    if BOILER.is_match(t) {
        return None;
    }
    let own = NO_RULE.replace_all(t, " ");
    let own = MONTH.replace_all(&own, " ");
    let hit = |r: &Regex| r.is_match(&own);
    let loud = |words: &[&str]| words.iter().any(|w| own.contains(w)) && CAPITALS.is_match(&own);
    if hit(&MUST) || hit(&TOLD) || commands && is_command(t) {
        Some(Strength::Must)
    } else if hit(&SHOULD) && (!capitals || loud(&["SHOULD", "RECOMMENDED"])) {
        Some(Strength::Should)
    } else if hit(&MAY) && (!capitals || loud(&["MAY", "OPTIONAL"])) {
        Some(Strength::May)
    } else {
        None
    }
}

/// Whether a document writes its binding words in capitals, as many web and internet standards do.
pub fn in_capitals<'a>(texts: impl Iterator<Item = &'a str>) -> bool {
    let (mut loud, mut small, mut said) = (0, 0, false);
    for t in texts {
        // a text that is all in capitals says nothing about its words
        let of = |f: fn(char) -> bool| t.chars().filter(|c| f(*c)).count();
        if of(char::is_lowercase) < of(char::is_uppercase) {
            continue;
        }
        said |= CAPITAL_WORDS.is_match(t);
        loud += CAPITALS.find_iter(t).count();
        small += SMALL.find_iter(t).count();
    }
    loud >= 5 && (said || loud > 3 * small)
}

/// The sentences of a paragraph.
pub fn sentences(t: &str) -> Vec<String> {
    let chars: Vec<char> = t.chars().collect();
    let mut out: Vec<String> = vec![];
    let mut start = 0;
    let mut deep = 0i32;
    for i in 0..chars.len() {
        match chars[i] {
            '(' => deep += 1,
            ')' => deep = (deep - 1).max(0),
            _ => {}
        }
        let end = matches!(chars[i], '.' | '!' | '?')
            || (i > 0 && matches!(chars[i], ')' | '"' | '”') && matches!(chars[i - 1], '.' | '!'));
        if !end || deep > 0 || chars.get(i + 1) != Some(&' ') {
            continue;
        }
        let starts = chars[i + 2..]
            .iter()
            .find(|c| !matches!(c, '"' | '“' | '(' | '\''));
        if !starts.is_some_and(|c| c.is_uppercase() || c.is_ascii_digit()) {
            continue;
        }
        // "e.g. X", "Fig. 3", "No. 5", "U.S. Army", "a. Text", "2. Text"
        let word: String = chars[start..i]
            .iter()
            .rev()
            .take_while(|c| !c.is_whitespace())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let short = word.trim_start_matches(['(', '"']).to_lowercase();
        let known = [
            "fig", "figs", "no", "nos", "para", "paras", "sec", "vol", "ref", "e.g", "i.e", "etc",
            "vs", "cf", "approx", "dr", "mr", "st", "inc", "u.s", "bkz", "örn", "vb",
        ];
        let mark = word.chars().count() <= 2 && i - start <= 3;
        // "J. Smith", but not "... in TABLE I. The ..."
        let before: String = chars[start..i - word.chars().count()].iter().collect();
        let before = before
            .split_whitespace()
            .last()
            .unwrap_or_default()
            .to_lowercase();
        let referred = [
            "table", "figure", "appendix", "annex", "chapter", "section", "part", "tablo", "şekil",
            "ek", "bölüm",
        ]
        .contains(&before.trim_start_matches('('));
        let initial = short.len() == 1 && word.chars().all(char::is_uppercase) && !referred;
        if known.contains(&short.as_str()) && short != "etc" || mark || initial {
            continue;
        }
        let s: String = chars[start..=i].iter().collect();
        out.push(s.trim().to_string());
        start = i + 1;
    }
    let rest: String = chars[start.min(chars.len())..].iter().collect();
    if !rest.trim().is_empty() {
        out.push(rest.trim().to_string());
    }
    out
}

/// The rules in a text of paragraphs. A sentence that ends with ":" goes on with its list.
pub fn rules_of(text: &str, wording: Wording) -> Vec<Rule> {
    rules_with(text, wording, false)
}

/// `told`: a discussion follows on this text, so in a document of commands all of it is binding.
fn rules_with(text: &str, wording: Wording, told: bool) -> Vec<Rule> {
    let paras: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    // the kind of a mark: "a." and "b.", "1." and "2.", bullets
    #[derive(PartialEq, Clone, Copy)]
    enum Mark {
        Letter,
        Digit,
        Bullet,
    }
    let marked = |t: &str| -> Option<Mark> {
        let m = LIST_MARK.find(t)?.as_str();
        let m = m.split_whitespace().next()?;
        Some(match m.contains(['.', ')']) {
            false => Mark::Bullet,
            true if m.contains(|c: char| c.is_ascii_digit()) => Mark::Digit,
            true => Mark::Letter,
        })
    };
    let mut out: Vec<Rule> = vec![];
    let mut i = 0;
    let mut explained = false;
    let told = wording.commands && (told || paras.iter().any(|p| is_explained(p)));
    // "[Withdrawn: Incorporated into AC-2.]"
    let strength_of = |s: &str| match strength_in(s, wording) {
        None if told && !s.starts_with('[') && s.contains(' ') => Some(Strength::Must),
        x => x,
    };
    while i < paras.len() {
        let p = paras[i];
        i += 1;
        if wording.commands {
            explained = is_explained(p) || explained && !goes_on(p);
            if explained {
                continue;
            }
        }
        if NOTE.is_match(p) {
            continue;
        }
        let all = sentences(p);
        let last = all.len().saturating_sub(1);
        for (n, s) in all.into_iter().enumerate() {
            let Some(strength) = strength_of(&s).filter(|_| !s.ends_with('?')) else {
                continue;
            };
            let mut text = s;
            if n == last && text.ends_with(':') {
                // (the next item of the same list is no part of this one; bullets can be both)
                let own = marked(p);
                let below = |t: &str| {
                    let duty = || strength_of(t).is_some();
                    marked(t).is_some_and(|m| own != Some(m) || m == Mark::Bullet && !duty())
                };
                while i < paras.len() && below(paras[i]) && text.len() < 3000 {
                    text.push('\n');
                    text.push_str(paras[i]);
                    i += 1;
                }
            }
            out.push(Rule { text, strength });
        }
    }
    out
}

/// What a clause is about, from its rules.
pub fn content_of(text: &str, rules: &[Rule]) -> Content {
    if rules.is_empty() {
        return Content::Info;
    }
    let all: String = rules
        .iter()
        .map(|r| r.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let steps = ORDER.find_iter(text).count();
    let limit = |t: &str| {
        LIMIT.find_iter(t).any(|m| {
            let from = t[..m.start()]
                .char_indices()
                .rev()
                .nth(20)
                .map_or(0, |x| x.0);
            let to = t[m.end()..]
                .char_indices()
                .nth(25)
                .map_or(t.len(), |x| m.end() + x.0);
            NUMBER.is_match(&t[from..to])
        })
    };
    let ifs = IF.find_iter(&all).count();
    if steps >= 3 && steps * 2 > rules.len() {
        Content::Procedure
    } else if limit(&all) {
        Content::Limits
    } else if ifs >= 2 {
        Content::Conditions
    } else {
        Content::Rules
    }
}

pub(super) fn part_of(title: &str) -> Option<Part> {
    pattern!(
        INFO,
        r"(?i)^(foreword|preface|introduction( and .*)?|overview|background|scope( and .*)?|purpose( and .*)?|general scope|applicable documents|referenced? documents?|references|(normative|informative|non-normative) references|references and .*|related documents|(final )?notes|intended use|acquisition requirements|concluding material|index|bibliography|record of .*|summary of changes?|executive summary|acknowledge?ments?( and .*)?|subject term.*|changes from previous issue|supersession.*|kapsam|amaç|giriş|önsöz|kaynak(lar|ça)|atıf yapılan .*|ilgili dokümanlar|uygulanabilir dokümanlar|notlar|dizin|.*\((informative|non-normative|bilgi için)\))$"
    );
    // what stands around the text of a published standard
    pattern!(
        AROUND,
        r"(?i)^(abstract|frontispiece|cover|title page|(table of )?contents|içindekiler|list of (tables|figures|illustrations)|(revision|version|document|change|publication) (history|log|record|control)|changes( since .*| from .*)?|change ?log( .*)?|what['’]s new.*|copyright( .*)?|licen[cs]e(s| agreement| notice| terms| information)?|legal( notices?| information| disclaimer)?|notices?|disclaimers?|trademarks?|patents?( .*)?|intellectual property.*|status of (this|the) .*|contributors?( .*)?|authors?(['’]?s?['’]? address(es)?)?|editors?|submitters?|submitting organi[sz]ations|key ?words|iana considerations|about (this|the) (standard|document|specification|book|edition)|how to (read|use) this .*|(document |typographical |notational )?conventions( (used|and) .*)?|further reading|sürüm geçmişi|değişiklik (geçmişi|kaydı|günlüğü)|telif hakkı.*|lisans.*|yasal (uyarı|bildirim).*|teşekkür(ler)?|katkıda bulunanlar|hakkında|.* hakkında|standart hakkında)$"
    );
    pattern!(
        ABBREVIATIONS,
        r"(?i)\b(acronyms|abbreviations|abbreviated terms|kısaltmalar)\b"
    );
    pattern!(
        TERMS,
        r"(?i)^(terms|definitions?|glossary|lexicon|terminology|sözlük|tanımlar|terimler)\b|\b(terms? (and )?definitions?|definitions used|tanımlar)\b"
    );
    let t = title.trim().trim_end_matches('.');
    if ABBREVIATIONS.is_match(t) && !TERMS.is_match(t) {
        Some(Part::Abbreviations)
    } else if TERMS.is_match(t) {
        Some(Part::Definitions)
    } else if INFO.is_match(t) || AROUND.is_match(t) {
        Some(Part::Info)
    } else {
        None
    }
}

/// Something on a page, by its height.
enum Seen {
    Line(Line),
    Grid(Grid),
}

pub(super) struct Caption {
    pub table: bool,
    pub number: String,
    pub title: String,
    continued: bool,
}

pub(super) fn caption(t: &str) -> Option<Caption> {
    let c = CAPTION.captures(t)?;
    let word = c[1].to_lowercase();
    let title = c.get(3).map_or("", |m| m.as_str()).trim();
    // "Table IV shows that …", "Figure 3 and …": a sentence, not a caption
    let first = title.chars().next();
    let after = c.get(2).map_or("", |m| &t[m.end()..]);
    let marked = after.trim_start().starts_with(['.', ':', '-', '–', '—']);
    if !marked && first.is_some_and(|f| f.is_lowercase()) || title.len() > 300 {
        return None;
    }
    if !marked && !title.is_empty() && strength(title).is_some() {
        return None;
    }
    let continued = CONTINUED.is_match(title);
    Some(Caption {
        table: word.starts_with("tab") || word.starts_with("çiz"),
        number: format!("{} {}", c[1].trim_end_matches('.'), &c[2]),
        title: CONTINUED
            .replace(title, "")
            .trim()
            .trim_end_matches('.')
            .to_string(),
        continued,
    })
}

/// Whether a caption without its number is only "- Continued."
fn is_open(title: &str) -> bool {
    title.ends_with(['-', '–', '—', ',']) || {
        let last = title.rsplit(' ').next().unwrap_or("");
        ["and", "of", "for", "the", "in", "to", "with", "a", "ve"].contains(&last)
    }
}

/// The words of the document, to know whether a hyphen at the end of a line belongs to the word.
#[derive(Default)]
struct Words(HashSet<String>);

impl Words {
    fn of(pages: &[Vec<Line>]) -> Self {
        let mut all = HashSet::new();
        for w in pages.iter().flatten().flat_map(|l| &l.words) {
            let t = w.text.trim_matches(|c: char| !c.is_alphanumeric());
            if t.chars().count() > 3 {
                all.insert(t.to_lowercase());
            }
        }
        Words(all)
    }

    fn join(&self, a: &mut String, b: &str) {
        let dash = a.ends_with('-') || a.ends_with('\u{ad}');
        if !dash {
            if !a.is_empty() && !a.ends_with(' ') {
                a.push(' ');
            }
            a.push_str(b);
            return;
        }
        let head: String = a
            .trim_end_matches(['-', '\u{ad}'])
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let tail: String = b.chars().take_while(|c| c.is_alphanumeric()).collect();
        let whole = format!("{head}{tail}").to_lowercase();
        let small = tail.chars().next().is_some_and(char::is_lowercase);
        if head.is_empty() {
            a.push(' ');
        } else if a.ends_with('\u{ad}') || (small && self.0.contains(&whole)) {
            a.pop();
        }
        a.push_str(b);
    }
}

/// The columns with levels of a list of requirements, from its head: "# | Description | Level".
fn levels_named(l: &Line) -> Option<(f32, Vec<(String, f32)>)> {
    let parts = l.parts(1.2);
    let [number, text, levels @ ..] = &parts[..] else {
        return None;
    };
    let is = |r: &Regex, l: &Line| r.is_match(l.text().trim());
    if levels.is_empty() || !is(&tables::NUMBERS, number) || !is(&tables::TEXTS, text) {
        return None;
    }
    if !levels.iter().all(|l| is(&tables::LEVELS, l)) {
        return None;
    }
    let from = levels[0].at.x0;
    Some((
        from,
        levels.iter().map(|l| (l.text(), l.at.mid().0)).collect(),
    ))
}

/// Takes the levels off the right of a line of a requirement, and says them: "L1, L2", "Level 2".
fn levels_off(l: &mut Line, side: &(f32, Vec<(String, f32)>)) -> String {
    pattern!(SIGN, r"^(?:\d{1,5}|[✓✔●•■xX√☑]|A{1,3}|[–-])$");
    let (from, names) = side;
    let at = l
        .words
        .iter()
        .rposition(|w| w.at.x0 < from - 8.0 || !SIGN.is_match(&w.text));
    let at = at.map_or(0, |i| i + 1);
    let end = l.words[..at].last().map_or(f32::MIN, |w| w.at.x1);
    if l.words.get(at).is_none_or(|w| w.at.x0 - end < 0.8 * l.size) {
        return String::new();
    }
    let signs = l.words.split_off(at);
    if let Some(b) = l.words.iter().map(|w| w.at).reduce(|a, b| a.with(&b)) {
        l.at = b;
    }
    let mut out: Vec<String> = vec![];
    for w in signs {
        let x = w.at.mid().0;
        let near = |n: &&(String, f32)| ((n.1 - x).abs() * 10.0) as i32;
        let Some((name, _)) = names.iter().min_by_key(near) else {
            continue;
        };
        out.extend(tables::level_said(name, &w.text));
    }
    out.join(", ")
}

/// The number of a clause: "5.3.1", "A.5.2".
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Number {
    annex: Option<char>,
    at: Vec<u32>,
}

impl Number {
    pub(super) fn parse(t: &str) -> Option<(Number, String, &str)> {
        let c = HEAD_NUMBER.captures(t)?;
        let mut at = c[2]
            .split('.')
            .map(|n| n.trim().parse())
            .collect::<Result<Vec<u32>, _>>()
            .ok()?;
        // "6.0 NOTES" is chapter 6
        while at.len() > 1 && at.last() == Some(&0) {
            at.pop();
        }
        let annex = c.get(1).and_then(|m| m.as_str().chars().next());
        let whole = c.get(0)?;
        let mut shown = whole
            .as_str()
            .trim()
            .trim_end_matches(['.', ')'])
            .replace(' ', "");
        while shown.ends_with(".0") {
            shown.truncate(shown.len() - 2);
        }
        Some((Number { annex, at }, shown, &t[whole.end()..]))
    }

    /// Whether `next` can be the clause after this one, and whether some are missing between.
    fn before(&self, next: &Number, tens: bool) -> Option<bool> {
        if self.annex != next.annex {
            return None;
        }
        let (a, b) = (&self.at, &next.at);
        let same = a.iter().zip(b).take_while(|(x, y)| x == y).count();
        if same == b.len() {
            return None;
        }
        let low = |v: &[u32]| v.iter().all(|n| *n <= 1);
        if same == a.len() {
            // the first below it
            let first = b[same];
            return (first <= 3 && low(&b[same + 1..])).then_some(first > 1);
        }
        let step = if tens && same == 0 { 10 } else { 1 };
        let gap = b[same].checked_sub(a[same])?;
        (gap > 0 && gap <= 4 * step && low(&b[same + 1..])).then_some(gap > step)
    }
}

/// What a number starts: its title, and the text after it on the line.
fn title_of(
    line: &Line,
    number: &str,
    rest: &str,
    contents: &HashMap<String, String>,
    alone: bool,
) -> (String, String) {
    if let Some(t) = contents.get(number) {
        let (t, r) = (t.trim().trim_end_matches('.'), rest.trim());
        let head: String = r.chars().take(t.chars().count()).collect();
        if !t.is_empty() && head.to_lowercase() == t.to_lowercase() {
            let left = r[head.len()..].trim_start_matches(['.', ' ', ':']);
            return (head, left.to_string());
        }
    }
    // the words in bold or underlined
    let own: Vec<_> = {
        let mut skip = number.len();
        let mut words = line.words.iter();
        while skip > 0 {
            let Some(w) = words.next() else { break };
            skip = skip.saturating_sub(w.text.len());
        }
        words.collect()
    };
    let marked: Vec<&str> = own
        .iter()
        .take_while(|w| w.bold)
        .map(|w| w.text.as_str())
        .collect();
    if !marked.is_empty() && marked.len() <= 16 {
        let t = marked.join(" ");
        let left = own[marked.len()..].iter().map(|w| w.text.as_str());
        let left = left.collect::<Vec<_>>().join(" ");
        if t.chars().filter(|c| c.is_alphabetic()).count() > 2 {
            return (t.trim_end_matches(['.', ':']).to_string(), left);
        }
    }
    let r = rest.trim();
    let letters = r.chars().filter(|c| c.is_alphabetic()).count();
    let capitals = r.chars().filter(|c| c.is_uppercase()).count();
    if letters > 2 && capitals * 10 >= letters * 9 && r.len() < 110 {
        return (r.trim_end_matches('.').to_string(), String::new());
    }
    pattern!(RUN_IN, r"^(\p{Lu}[^.:;]{1,90}?)\.(?:\s+(\S.*))?$");
    pattern!(
        SENTENCE,
        r"(?i)\b(shall|is|are|must|should|may|will|can|has|have|was|were|does|do|provides?|defines?|contains?)\b"
    );
    if let Some(c) = RUN_IN.captures(r) {
        let t = &c[1];
        let capital = c
            .get(2)
            .is_none_or(|m| !m.as_str().starts_with(char::is_lowercase));
        if capital && !SENTENCE.is_match(t) && strength(t).is_none() && t.split(' ').count() <= 12 {
            return (
                t.to_string(),
                c.get(2).map_or("", |m| m.as_str()).to_string(),
            );
        }
    }
    let short = r.split(' ').count() <= 12 && !r.ends_with(['.', ',', ';', ':']);
    if alone
        && short
        && !r.is_empty()
        && !SENTENCE.is_match(r)
        && strength(r).is_none()
        && !r.starts_with(char::is_lowercase)
    {
        return (r.to_string(), String::new());
    }
    (String::new(), r.to_string())
}

/// A bookmark as a heading: its number, its title, and whether it is an annex.
pub(super) fn heading_of(title: &str, in_annexes: bool) -> (String, String, bool) {
    pattern!(
        MARKED,
        r"^(?:(?i:(chapter|part|section|clause|annex|appendix|enclosure|bölüm|kısım|madde|ek))\s+)?([A-Z]{0,2}\d{1,4}(?:\.\d{1,4})*|[A-Z](?:\.\d{1,4})+|[A-Z]|[IVX]{1,6})(?:[.:)]\s*|\s*[-–—:]\s*|\s+|$)(.*)$"
    );
    let t = title.trim();
    pattern!(
        DATE,
        r"(?i)^\d{1,2}\.?\s+(?:january|february|march|april|may|june|july|august|september|october|november|december|ocak|şubat|mart|nisan|mayıs|haziran|temmuz|ağustos|eylül|ekim|kasım|aralık)\s+\d{4}\b"
    );
    let Some(c) = MARKED.captures(t).filter(|_| !DATE.is_match(t)) else {
        return (String::new(), t.into(), false);
    };
    let word = c
        .get(1)
        .map_or(String::new(), |w| w.as_str().to_lowercase());
    let (n, rest) = (c[2].to_string(), c[3].trim().to_string());
    let letter = n.chars().all(char::is_alphabetic);
    let annex = ["annex", "appendix", "enclosure", "ek"].contains(&word.as_str());
    // "A Guide to …" is a title
    if letter && !annex && word.is_empty() && !in_annexes {
        return (String::new(), t.into(), false);
    }
    // "3 phases of …", "2019 changes"
    let single = !n.contains('.');
    if word.is_empty() && single && !letter && (rest.starts_with(char::is_lowercase) || n.len() > 3)
    {
        return (String::new(), t.into(), false);
    }
    let named = !word.is_empty() && !annex && letter;
    let number = if named { format!("{} {n}", &c[1]) } else { n };
    let own = letter && !named;
    (number, rest, annex || own)
}

/// Letters and digits only, in small letters, to compare a line with a bookmark.
fn bare(t: &str) -> String {
    pattern!(
        WORD,
        r"(?i)^\s*(chapter|part|section|clause|annex|appendix|enclosure|bölüm|kısım|madde|ek)\s+"
    );
    let t = WORD.replace(t, "");
    let t = t.chars().filter(|c| c.is_alphanumeric());
    t.flat_map(char::to_lowercase).collect()
}

/// The bookmarks as headings with their lines on the pages.
#[derive(Default)]
struct Marked {
    /// Number, title, level, whether it is an annex
    heads: Vec<(String, String, u8, bool)>,
    /// (page, height of the line) → the heading that starts there, or None: its title goes on
    at: HashMap<(u32, i32), Option<usize>>,
    numbers: HashSet<String>,
    /// The numbers whose heading was found: elsewhere they are only named
    placed: HashSet<String>,
    /// How many parts the numbers have
    deep: usize,
}

fn height(l: &Line) -> i32 {
    (l.base * 4.0).round() as i32
}

impl Marked {
    /// Finds the lines of the bookmarks. Running heads that repeat a title are taken off the pages.
    /// Bookmarks that do not fit to the pages are not used.
    fn find(mut marks: Vec<Mark>, lines: &mut [Vec<Line>]) -> Marked {
        marks.retain(|m| m.page > 0 && !CONTENTS.is_match(m.title.trim()));
        // one mark for the whole document above all others
        if marks.iter().filter(|m| m.level == 1).count() == 1 && marks.len() > 4 {
            marks.retain(|m| m.level > 1);
            marks.iter_mut().for_each(|m| m.level -= 1);
        }
        if marks.len() < 4 {
            return Marked::default();
        }
        let letters: HashSet<char> = (marks.iter())
            .filter_map(|m| {
                let mut c = m.title.chars();
                let (a, b) = (c.next()?, c.next()?);
                (a.is_ascii_uppercase() && matches!(b, ' ' | '.' | ':')).then_some(a)
            })
            .collect();
        let annexes = letters.contains(&'A') && letters.contains(&'B');
        // "AC-2 Account management", "AC-3 …": numbers of the publisher's own
        pattern!(CODED, r"^([A-Z]{2,5})-\d{1,3}(?:\.\d{1,3})*\s");
        let mut codes: HashMap<&str, usize> = HashMap::new();
        for c in marks.iter().filter_map(|m| CODED.captures(&m.title)) {
            *codes
                .entry(c.get(1).map_or("", |x| x.as_str()))
                .or_default() += 1;
        }
        let coded = |t: &str| {
            let c = CODED.captures(t)?;
            let (number, title) = t.split_once(char::is_whitespace)?;
            (codes.get(&c[1]).is_some_and(|n| *n > 2) && !title.trim().is_empty())
                .then(|| (number.to_string(), title.trim().to_string(), false))
        };
        let mut out = Marked::default();
        let (mut found, mut tables) = (0, 0);
        let mut kept: HashSet<(usize, i32)> = HashSet::new();
        let mut titles: HashSet<String> = HashSet::new();
        for m in &marks {
            let want = bare(&m.title);
            let own = coded(m.title.trim());
            let is_coded = own.is_some();
            let (number, title, annex) = own.unwrap_or_else(|| heading_of(&m.title, annexes));
            if !number.is_empty() {
                titles.insert(want.clone());
            }
            let k = out.heads.len();
            let on = m.page as usize - 1;
            // a list of tables among the bookmarks
            let captioned = |l: &Line| {
                caption(&l.text()).is_some_and(|c| c.number.ends_with(&format!(" {number}")))
            };
            let mut best: Option<(f32, usize, usize, usize)> = None;
            let mut inside = false;
            for p in [on, on + 1] {
                let Some(page) = lines.get(p).filter(|_| best.is_none() && !want.is_empty()) else {
                    continue;
                };
                for i in 0..page.len() {
                    let mut have = String::new();
                    let mut n = 0;
                    while let Some(l) = page.get(i + n).filter(|_| n < 5) {
                        let next = have.clone() + &bare(&l.text());
                        if !want.starts_with(&next) {
                            // "5.1 General. The system …": the text follows on the line
                            inside |= n == 0 && next.starts_with(&want) && !number.is_empty();
                            break;
                        }
                        have = next;
                        n += 1;
                        if have == want {
                            break;
                        }
                    }
                    if n == 0 || have != want || kept.contains(&(p, height(&page[i]))) {
                        continue;
                    }
                    let size = page[i].size + if page[i].bold() { 0.6 } else { 0.0 };
                    // a running head is no larger, and stands above
                    if best.is_none_or(|b| size > b.0 - 0.1) {
                        best = Some((size, p, i, n));
                    }
                }
            }
            let table = || lines.get(on).is_some_and(|p| p.iter().any(captioned));
            if best.is_none() && !inside && table() {
                tables += 1;
                continue;
            }
            found += usize::from(best.is_some() || inside);
            if let Some((_, p, i, n)) = best {
                out.placed.insert(number.clone());
                for (j, l) in lines[p][i..i + n].iter().enumerate() {
                    kept.insert((p, height(l)));
                    let its = (p as u32 + 1, height(l));
                    out.at.insert(its, (j == 0).then_some(k));
                }
            }
            let parts = number.matches('.').count() + 1;
            if number.chars().any(|c| c.is_ascii_digit()) && !is_coded {
                out.deep = out.deep.max(parts);
                out.numbers.insert(number.clone());
            }
            out.heads.push((number, title, m.level, annex));
        }
        if found * 10 < (marks.len() - tables) * 6 {
            return Marked::default();
        }
        for (p, page) in lines.iter_mut().enumerate() {
            let last = page.len().saturating_sub(1);
            let mut i = 0;
            page.retain(|l| {
                let edge = i == 0 || i == last;
                i += 1;
                if !edge || kept.contains(&(p, height(l))) {
                    return true;
                }
                // (with the number of the page before or after it)
                let t = bare(&l.text());
                let digits = |t: &str| t.chars().all(|c| c.is_ascii_digit());
                let head = |x: &String| {
                    t.strip_prefix(x.as_str()).is_some_and(digits)
                        || t.strip_suffix(x.as_str()).is_some_and(digits)
                };
                !titles.iter().any(head)
            });
        }
        out
    }
}

struct Builder {
    out: Reading,
    marked: Marked,
    /// The numbers of the chapters start with this letter: "V5.2"
    letter: Option<char>,
    /// The columns with levels at the right of a list of requirements: where they start, and the
    /// name and the middle of each
    side: Option<(f32, Vec<(String, f32)>)>,
    /// The last requirement in a frame of its own: text that follows does not belong to it, but
    /// the frame can go on on the next page
    boxed: Option<usize>,
    contents: HashMap<String, String>,
    /// Headings that stand in the document again and again: "References" below each requirement
    again: HashSet<String>,
    words: Words,
    /// The last clause number, and whether the numbers go in tens
    last: Number,
    tens: bool,
    /// The annex the pages say they belong to
    annex: Option<String>,
    /// The current clause goes on: the last paragraph is not finished
    open: bool,
    /// Where paragraphs of the page start
    ids: HashMap<String, usize>,
    /// A table whose rows can go on on the next page: its place in `items`
    table: Option<usize>,
    /// The lines of lists of abbreviations: (item, page, line)
    columns: Vec<(usize, u32, Line)>,
    /// The size of the running text
    size: f32,
    /// The title of an annex or chapter follows below this height
    titled: Option<f32>,
    /// The title of a clause that can go on on the next line: its height, and whether the clause
    /// is a chapter
    heading: Option<(f32, bool)>,
    /// Its next line belongs to it only in capitals
    in_capitals: bool,
}

impl Builder {
    fn notice(&mut self, page: u32, kind: &str, detail: String) {
        self.out.notices.push(Notice {
            page,
            kind: kind.into(),
            detail,
        });
    }

    fn chapter(&mut self, number: &str, title: &str, level: u8, page: u32, annex: bool) {
        let id = match number {
            "" => format!("s{}", self.out.chapters.len() + 1),
            n => n.to_string(),
        };
        let n = self.ids.entry(id.clone()).or_default();
        *n += 1;
        let id = if *n > 1 { format!("{id}~{n}") } else { id };
        // a section belongs to what its chapter is
        let above = self.out.chapters.iter().rev().find(|c| c.level < level);
        let from = above.map_or(Part::Main, |c| c.part);
        let own = part_of(title).filter(|p| level < 3 || *p != Part::Info);
        let part = match own {
            // "A.1 Scope" of an annex, and "5.1 General" with rules in it
            Some(p) => p,
            None => from,
        };
        self.out.chapters.push(Chapter {
            id,
            number: number.to_string(),
            title: title.to_string(),
            level,
            page,
            to: page,
            part,
            annex,
        });
        self.open = false;
    }

    fn here(&mut self, page: u32) -> (String, Part) {
        if self.out.chapters.is_empty() {
            self.chapter("", "", 1, page, false);
        }
        let c = self.out.chapters.last().expect("a chapter");
        (c.id.clone(), c.part)
    }

    fn item(&mut self, kind: Kind, number: &str, title: &str, text: &str, page: u32) -> usize {
        let (chapter, _) = self.here(page);
        self.out.items.push(Item {
            id: self.out.items.len() as u32 + 1,
            chapter,
            kind,
            number: number.to_string(),
            title: title.to_string(),
            text: text.to_string(),
            page,
            to: page,
            ..Default::default()
        });
        self.out.items.len() - 1
    }

    /// The clause the text belongs to: the last one, if a table or a figure stands between.
    fn clause(&mut self, page: u32) -> usize {
        let (chapter, _) = self.here(page);
        let at = self.out.items.iter().rposition(|i| i.kind == Kind::Clause);
        match at.filter(|i| self.boxed != Some(*i)) {
            Some(i) if self.out.items[i].chapter == chapter => i,
            _ => {
                let c = self.out.chapters.last().expect("a chapter");
                let (number, title) = (c.number.clone(), c.title.clone());
                self.item(Kind::Clause, &number, &title, "", page)
            }
        }
    }

    /// A line of running text. `new`: it starts a paragraph.
    fn text(&mut self, t: &str, new: bool, page: u32) {
        if t.is_empty() {
            return;
        }
        let i = self.clause(page);
        let item = &mut self.out.items[i];
        item.to = item.to.max(page);
        let ended = item.text.ends_with(['.', ':', ';', '?', '!']);
        if item.text.is_empty() {
            item.text = t.to_string();
        } else if new && (ended || !self.open || LIST_MARK.is_match(t) || is_explained(t)) {
            item.text.push('\n');
            item.text.push_str(t);
        } else {
            let mut all = std::mem::take(&mut item.text);
            self.words.join(&mut all, t);
            self.out.items[i].text = all;
        }
        self.open = true;
    }

    /// A numbered line, if its number follows the last one.
    fn numbered(&mut self, line: &Line, t: &str, alone: bool, page: u32) -> bool {
        let Some((n, shown, rest)) = self.number_in(t) else {
            return false;
        };
        let rest = rest.as_str();
        if rest.starts_with([',', ';', ')', '(', '-', '–', '=', '/', '%'])
            || (rest.is_empty() && n.at.len() < 2)
        {
            return false;
        }
        let annexes = self.out.chapters.iter().rev().find(|c| c.level == 1);
        let in_annex = annexes.is_some_and(|c| c.annex);
        let loose = annexes.is_none_or(|c| c.number.is_empty() || c.annex);
        // the bookmarks name all the numbers of this kind, but not this one
        let named = |n: usize| {
            self.marked
                .numbers
                .iter()
                .any(|x| x.starts_with(&format!("{n}.")))
        };
        if n.annex.is_none()
            && !in_annex
            && n.at.len() <= self.marked.deep
            && !self.marked.numbers.contains(&shown)
            && (n.at.len() == 1 || named(n.at[0] as usize))
        {
            return false;
        }
        if n.at.len() > 1 && !in_annex && self.marked.placed.contains(&shown) {
            return false;
        }
        let title_line = |b: &Self| title_of(line, &shown, rest, &b.contents, alone);
        // "6. Text" can be a note or an item of a list: a chapter is named in the contents, or
        // stands out
        let chapters_listed = self.contents.keys().any(|k| !k.contains('.'));
        let known = self.contents.contains_key(&shown);
        let headed = |t: &(String, String)| {
            let capitals = t.0.chars().any(char::is_alphabetic) && t.0.to_uppercase() == t.0;
            match chapters_listed && n.annex.is_none() && !in_annex {
                true => known,
                false => !t.0.is_empty() && t.1.is_empty() && (capitals || line.bold() || alone),
            }
        };
        // notes below a table are smaller than the text
        if line.size < 0.88 * self.size && n.at.len() < 2 {
            return false;
        }
        if n.annex.is_none()
            && self.last.annex.is_some()
            && !self.last.at.is_empty()
            && n.at.len() == 1
        {
            return false;
        }
        let mut gap = false;
        // named in the contents with this title: it is taken wherever it stands
        let same = |a: &str, b: &str| {
            let plain = |t: &str| {
                t.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
                    .to_lowercase()
            };
            let (a, b) = (plain(a), plain(b));
            a.len() > 3 && (b.starts_with(&a) || a.starts_with(&b) && b.len() > 3)
        };
        let listed = self.contents.get(&shown).is_some_and(|t| same(t, rest));
        let new = !self.out.chapters.iter().any(|c| c.number == shown);
        let fits = listed && new
            || match self.last.before(&n, self.tens) {
                Some(g) => {
                    gap = g;
                    // "6. Text" inside chapter 5 can be an item of a list
                    n.at.len() > 1 || self.last.at.len() <= 1 || headed(&title_line(self))
                }
                None if n.annex.is_some() && n.annex != self.last.annex => {
                    // "B.1" after "A.7.2": the next annex, if it is in one
                    in_annex && n.at.iter().all(|x| *x <= 1)
                        || n.at == [1] && headed(&title_line(self))
                }
                // the first number of the document or annex, or of the chapters after a foreword
                None if self.last.at.is_empty() || loose => {
                    let first = n.at[0] <= 1
                        || (n.at == [10] && in_annex)
                        || (self.last.at.is_empty() && n.at[0] < 6);
                    first
                        && n.at[1..].iter().all(|x| *x <= 1)
                        && (self.last.at.is_empty() || headed(&title_line(self)) || known)
                }
                None => false,
            };
        // numbered paragraphs of a foreword are no chapters
        if !fits {
            return false;
        }
        let (title, left) = title_line(self);
        if gap && n.at.len() > 1 && !in_annex_reset(&self.last, &n) {
            self.notice(page, "gap", format!("{} → {shown}", self.last_shown()));
        }
        if self.last.at.is_empty() || n.at.len() == 1 && self.last.at.len() == 1 {
            self.tens = in_annex && n.at[0] % 10 == 0 && n.at[0] > 0;
        }
        self.last = n.clone();
        let mut level = n.at.len() + usize::from(n.annex.is_some() || in_annex);
        let list = n.at.len() == 1 && title.is_empty();
        if n.at.len() == 1
            && loose
            && !in_annex
            && self.last_plain()
            && !headed(&(title.clone(), left.clone()))
        {
            level = 9;
        }
        let chapter = level <= 3 && !title.is_empty() && !list;
        if chapter {
            if n.at.len() == 1 && self.last_plain() {
                level = 1;
            }
            if level > 1 && n.annex.is_none() && !in_annex {
                self.chapter_above(n.at[0], page);
            }
            self.chapter(&shown, &title, level as u8, page, false);
        }
        self.item(Kind::Clause, &shown, &title, &left, page);
        self.open = !left.is_empty();
        let whole = left.is_empty() && !title.is_empty() && !t.ends_with('.');
        self.heading = (whole && line.words.iter().all(|w| w.bold)
            || whole && t.to_uppercase() == t)
            .then_some((line.base, chapter));
        true
    }

    /// The number at the start of a line, also of "V5.2 Title" in a document that numbers its
    /// chapters so.
    fn number_in(&self, t: &str) -> Option<(Number, String, String)> {
        let own = self.letter.and_then(|c| t.strip_prefix(c));
        if let Some(rest) = own.filter(|r| r.starts_with(|c: char| c.is_ascii_digit())) {
            let rest = rest.replacen(':', " ", usize::from(rest.find(':') < rest.find(' ')));
            let (n, shown, after) = Number::parse(&rest)?;
            let letter = self.letter.unwrap_or_default();
            return Some((n, format!("{letter}{shown}"), after.trim().to_string()));
        }
        let (n, shown, rest) = Number::parse(t)?;
        Some((n, shown, rest.to_string()))
    }

    /// "4.1 …" while chapter 3 is open: the title of chapter 4 was not seen, but it has begun.
    fn chapter_above(&mut self, first: u32, page: u32) {
        let top = self.out.chapters.iter().rev().find(|c| c.level == 1);
        let digits = |t: &str| -> Option<u32> {
            let d = t.trim_start_matches(|c: char| !c.is_ascii_digit());
            d.parse().ok()
        };
        let open = match top {
            Some(c) if !c.number.is_empty() => match digits(&c.number) {
                Some(n) => n < first,
                None => false,
            },
            _ => true,
        };
        if open {
            let shown = first.to_string();
            let title = self.contents.get(&shown).cloned().unwrap_or_default();
            self.chapter(&shown, &title, 1, page, false);
        }
    }

    /// The heading of a bookmark on this line. Says whether the line was one, or a part of it.
    fn bookmarked(&mut self, line: &Line, page: u32) -> bool {
        let Some(k) = self.marked.at.get(&(page, height(line))).copied() else {
            return false;
        };
        let Some(k) = k else { return true };
        let (number, title, level, annex) = self.marked.heads[k].clone();
        if annex && level == 1 {
            self.start_annex(&number, &title, page);
            self.titled = None;
            return true;
        }
        let digits = number.trim_start_matches(|c: char| c.is_alphabetic());
        match Number::parse(digits).filter(|_| !digits.is_empty()) {
            Some((mut n, _, _)) => {
                if annex || self.last.annex.is_some() {
                    n.annex = number.chars().next().filter(char::is_ascii_uppercase);
                }
                self.last = n;
            }
            None if level == 1 => self.last = Number::default(),
            None => {}
        }
        if level == 1 {
            self.annex = None;
        }
        match level {
            1..=3 => self.chapter(&number, &title, level, page, false),
            _ => {
                let number = match number.is_empty() {
                    true => self
                        .out
                        .chapters
                        .last()
                        .map_or(String::new(), |c| c.number.clone()),
                    false => number,
                };
                self.item(Kind::Clause, &number, &title, "", page);
                self.open = false;
            }
        }
        true
    }

    fn last_shown(&self) -> String {
        let n: Vec<String> = self.last.at.iter().map(u32::to_string).collect();
        match self.last.annex {
            Some(a) => format!("{a}.{}", n.join(".")),
            None => n.join("."),
        }
    }

    /// Whether the current chapter has no number and is no annex: a foreword.
    fn last_plain(&self) -> bool {
        let c = self.out.chapters.iter().rev().find(|c| c.level == 1);
        c.is_none_or(|c| c.number.is_empty())
    }

    fn start_annex(&mut self, number: &str, title: &str, page: u32) {
        self.annex = Some(number.to_uppercase());
        self.last = Number {
            annex: None,
            at: vec![],
        };
        let mut c = number.chars();
        if let (Some(a), None) = (c.next(), c.next()) {
            if a.is_ascii_uppercase() {
                self.last.annex = Some(a);
            }
        }
        self.tens = false;
        self.chapter(number, title, 1, page, true);
        self.titled = title.is_empty().then_some(0.0);
    }
}

fn in_annex_reset(a: &Number, b: &Number) -> bool {
    a.annex != b.annex
}

/// Marks the underlined words like the bold ones: in many standards the titles are underlined.
fn underlined(p: &mut Page) {
    let mut used: HashSet<usize> = HashSet::new();
    for w in p.words.iter_mut().filter(|w| w.turn == Turn::No) {
        let under = p.across.iter().position(|r| {
            let below = r.at - w.base;
            below > -0.05 * w.size
                && below < 0.28 * w.size
                && r.a < w.at.x0 + 0.2 * w.at.wide().max(4.0)
                && r.b > w.at.x1 - 0.2 * w.at.wide().max(4.0)
        });
        if let Some(i) = under {
            w.bold = true;
            used.insert(i);
        }
    }
    // the line under a caption is no part of the drawing above it
    let mut i = 0;
    p.across.retain(|_| {
        i += 1;
        !used.contains(&(i - 1))
    });
}

/// The drawings of a page that belong together, as regions.
fn regions(p: &Page) -> Vec<Bounds> {
    let mut out: Vec<Bounds> = vec![];
    let lines = p
        .across
        .iter()
        .filter(|r| r.b - r.a < 0.6 * p.wide)
        .map(|r| Bounds {
            x0: r.a,
            y0: r.at - 0.5,
            x1: r.b,
            y1: r.at + 0.5,
        });
    let drawn = p.drawn.iter().map(|d| d.1);
    for b in drawn.chain(lines.filter(|_| !p.drawn.is_empty())) {
        let mut b = b;
        loop {
            let grown = Bounds {
                x0: b.x0 - 18.0,
                y0: b.y0 - 18.0,
                x1: b.x1 + 18.0,
                y1: b.y1 + 18.0,
            };
            let near = out.iter().position(|o| {
                o.x0 < grown.x1 && o.x1 > grown.x0 && o.y0 < grown.y1 && o.y1 > grown.y0
            });
            match near {
                Some(i) => b = b.with(&out.swap_remove(i)),
                None => break,
            }
        }
        out.push(b);
    }
    out.retain(|b| b.high() > 14.0 && b.wide() > 14.0);
    out.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    out
}

/// Two columns of text: the lines of the left one first.
fn in_columns(lines: Vec<Line>, wide: f32) -> Vec<Line> {
    if lines.len() < 14 {
        return lines;
    }
    let mid = wide / 2.0;
    let mut split = 0;
    let mut long = 0;
    let mut gap = (0.0f32, wide);
    for l in &lines {
        let left = l
            .words
            .iter()
            .filter(|w| w.at.mid().0 < mid)
            .map(|w| w.at.x1);
        let right = l
            .words
            .iter()
            .filter(|w| w.at.mid().0 >= mid)
            .map(|w| w.at.x0);
        let (a, b) = (left.fold(0.0, f32::max), right.fold(wide, f32::min));
        if a > 0.0 && b < wide {
            match b - a > 1.6 * l.size && a < mid && b > mid - 20.0 {
                true => {
                    split += 1;
                    gap = (gap.0.max(a), gap.1.min(b));
                }
                false => long += 1,
            }
        }
    }
    if split * 10 < lines.len() * 6 || long * 5 > split || gap.1 - gap.0 < 6.0 {
        return lines;
    }
    let cut = (gap.0 + gap.1) / 2.0;
    let mut out: Vec<Line> = vec![];
    let mut right: Vec<Line> = vec![];
    for l in lines {
        let whole = l
            .words
            .iter()
            .any(|w| w.at.x0 < cut - 4.0 && w.at.x1 > cut + 4.0);
        let (a, b): (Vec<_>, Vec<_>) = l.words.iter().cloned().partition(|w| w.at.mid().0 < cut);
        if whole {
            out.append(&mut right);
            out.push(l);
            continue;
        }
        out.extend(layout::lines(a));
        right.extend(layout::lines(b));
    }
    out.append(&mut right);
    out
}

/// What stands on many pages somewhere in the middle: old documents that were typed in again keep
/// the heads and feet of their pages there.
fn repeated(pages: &mut [Vec<Line>]) {
    let plain = |t: &str| -> String {
        let it = t.chars().filter(|c| !c.is_whitespace());
        it.map(|c| if c.is_ascii_digit() { '#' } else { c })
            .collect()
    };
    let mut on: HashMap<String, HashSet<usize>> = HashMap::new();
    // "Discussion" and "References" below every requirement are no heads: they stand on some pages
    // more than once
    let mut twice: HashMap<String, HashSet<usize>> = HashMap::new();
    for (i, p) in pages.iter().enumerate() {
        for l in p.iter().filter(|l| l.words.len() < 9) {
            let t = l.text();
            // the end of a sentence, or the names of columns, can be the same on many pages
            let end = t.starts_with(char::is_lowercase) && t.ends_with(['.', ';', ',', ':']);
            if !end && levels_named(l).is_none() {
                let t = plain(&t);
                let short = l.words.len() < 4;
                if !on.entry(t.clone()).or_default().insert(i) && short {
                    twice.entry(t).or_default().insert(i);
                }
            }
        }
    }
    let least = (pages.len() / 5).max(4);
    let often = |t: &str| {
        let t = plain(t);
        t.chars().filter(|c| c.is_alphabetic()).count() > 3
            && !t.contains('|')
            && on.get(&t).is_some_and(|n| {
                let more = twice.get(&t).map_or(0, HashSet::len);
                n.len() >= least && more * 10 < n.len()
            })
    };
    for p in pages {
        let gone: Vec<bool> = p.iter().map(|l| often(&l.text())).collect();
        let number = |l: &Line| {
            let t = l.text();
            let t = t.trim_matches(['-', ' ']);
            !t.is_empty()
                && t.len() < 6
                && t.chars().all(|c| c.is_ascii_digit() || "ivxlc".contains(c))
        };
        let mut i = 0;
        p.retain(|l| {
            let near = gone.get(i + 1) == Some(&true) || (i > 0 && gone[i - 1]);
            let keep = !gone[i] && !(near && number(l));
            i += 1;
            keep
        });
    }
}

/// The two columns of a list of abbreviations: where the second one starts.
fn second_column(lines: &[&Line]) -> Option<f32> {
    let mut at: HashMap<i32, usize> = HashMap::new();
    for l in lines {
        let mut seen = HashSet::new();
        for w in l.words.iter().skip(1).take(6) {
            let k = (w.at.x0 / 3.0).round() as i32;
            if seen.insert(k) {
                *at.entry(k).or_default() += 1;
            }
        }
    }
    let near = |k: i32| at.get(&k).copied().unwrap_or(0) + at.get(&(k + 1)).copied().unwrap_or(0);
    let best = at.keys().copied().max_by_key(|k| (near(*k), -*k))?;
    (near(best) * 10 >= lines.len() * 6).then_some(best as f32 * 3.0 - 2.0)
}

/// A watermark, or a logo in the head of the pages: a drawing at the same place on most of them.
fn watermarks(pages: &mut [Page]) {
    let place = |d: &(Drawn, Bounds)| {
        let r = |v: f32| (v / 2.0).round() as i32;
        (r(d.1.x0), r(d.1.y0), r(d.1.x1), r(d.1.y1))
    };
    let mut on: HashMap<(i32, i32, i32, i32), usize> = HashMap::new();
    for p in pages.iter() {
        let its: HashSet<_> = p.drawn.iter().map(place).collect();
        its.into_iter().for_each(|k| *on.entry(k).or_default() += 1);
    }
    let least = (pages.len() / 2).max(4);
    for p in pages {
        p.drawn
            .retain(|d| on.get(&place(d)).is_none_or(|n| *n < least));
    }
}

/// Reads the pages of a document.
pub fn standard(mut pages: Vec<Page>, file: &str, about: &About) -> Reading {
    let count = pages.len();
    let mut turned = BTreeMap::new();
    let mut grids: Vec<Vec<Grid>> = vec![];
    let mut lines: Vec<Vec<Line>> = vec![];
    let mut drawings: Vec<Vec<Bounds>> = vec![];
    let mut notices: Vec<Notice> = vec![];
    let mut first: Vec<Line> = vec![];
    watermarks(&mut pages);
    for (i, p) in pages.iter_mut().enumerate() {
        let n = i as u32 + 1;
        let turn = layout::upright(p);
        if turn != Turn::No {
            turned.insert(n, turn);
        }
        let pictures = p.drawn.iter().any(|d| d.0 == Drawn::Picture);
        let letters: usize = p.words.iter().map(|w| w.text.chars().count()).sum();
        let mut add = |kind: &str, detail: String| {
            notices.push(Notice {
                page: n,
                kind: kind.into(),
                detail,
            })
        };
        if letters < 20 && pictures {
            add("no_text", String::new());
        }
        if p.unknown > 5 && p.unknown * 50 > p.letters {
            add("signs", p.unknown.to_string());
        }
        // (a cover can stand in a frame)
        let upright = |p: &Page| {
            let words = p.words.iter().filter(|w| w.turn == Turn::No).cloned();
            layout::lines(words.collect())
        };
        if i == 0 {
            first = upright(p);
        }
        grids.push(layout::grids(p));
        underlined(p);
        lines.push(upright(p));
        drawings.push(regions(p));
    }
    let highs: Vec<f32> = pages.iter().map(|p| p.high).collect();
    let edges = layout::edges(&mut lines, &highs);
    repeated(&mut lines);
    let called = named(&first, &lines, &edges, file, &about.title);
    let markings = markings(&edges, &lines, &called.1);
    let marked = Marked::find(about.marks.clone(), &mut lines);
    let words = Words::of(&lines);
    let again = {
        let mut on: HashMap<String, usize> = HashMap::new();
        for l in lines.iter().flatten().filter(|l| l.words.len() < 5) {
            let t = l.text();
            let t = t.trim_end_matches(['.', ':']);
            if PLAIN_CHAPTER.is_match(t) {
                *on.entry(t.to_lowercase()).or_default() += 1;
            }
        }
        on.retain(|_, n| *n > 5);
        on.into_keys().collect()
    };
    let size = {
        let mut by: HashMap<i32, usize> = HashMap::new();
        for l in lines.iter().flatten() {
            *by.entry((l.size * 2.0).round() as i32).or_default() += l.words.len();
        }
        let most = by.into_iter().max_by_key(|(k, n)| (*n, *k));
        most.map_or(10.0, |(k, _)| k as f32 / 2.0)
    };
    let capitals = {
        let all: Vec<String> = lines.iter().flatten().map(Line::text).collect();
        in_capitals(all.iter().map(String::as_str))
    };
    let mut b = Builder {
        marked,
        letter: letter_of(&lines),
        side: None,
        boxed: None,
        out: Reading {
            wording: Wording {
                capitals,
                commands: false,
            },
            pages: count,
            notices,
            markings,
            turned,
            ..Default::default()
        },
        contents: HashMap::new(),
        again,
        words,
        last: Number::default(),
        tens: false,
        annex: None,
        open: false,
        ids: HashMap::new(),
        table: None,
        columns: vec![],
        size,
        titled: None,
        heading: None,
        in_capitals: false,
    };
    (b.out.name, b.out.title, b.out.edition) = called;
    for (number, title, ..) in &b.marked.heads {
        if !number.is_empty() && !title.is_empty() {
            b.contents.insert(number.clone(), title.clone());
        }
    }
    // the contents, before anything else: they name the chapters
    let mut listed: Vec<(String, String)> = vec![];
    let mut contents: HashSet<usize> = HashSet::new();
    for (i, page) in lines.iter().enumerate() {
        let entries: Vec<(String, String)> = page
            .iter()
            .filter_map(|l| {
                let t = l.text();
                let c = CONTENTS_LINE.captures(&t)?;
                Some((c[1].trim().to_string(), c[2].to_string()))
            })
            .collect();
        let entries = match entries.len() < 3 || entries.len() * 3 < page.len() {
            true => plain_contents(page, i > 0 && contents.contains(&(i - 1))),
            false => entries,
        };
        if entries.is_empty() {
            continue;
        }
        contents.insert(i);
        for (t, _) in entries {
            if let Some((_, shown, rest)) = b.number_in(&t) {
                if !rest.is_empty() {
                    b.contents
                        .entry(shown.clone())
                        .or_insert_with(|| rest.trim_end_matches('.').to_string());
                    listed.push((shown, rest.to_string()));
                }
            }
        }
    }
    // the last chapter of the contents stands after all of them
    let after = contents.iter().copied().filter(|i| *i < count / 2).max();
    for i in 0..count {
        let n = i as u32 + 1;
        let page = &pages[i];
        let mut heads: Vec<Line> = vec![];
        for (at, t) in &edges[i] {
            // the caption of a table that goes on is on every page at the same height
            if caption(t).is_some() {
                heads.push(Line {
                    base: *at,
                    size: 10.0,
                    at: Bounds {
                        x0: 72.0,
                        y0: at - 9.0,
                        x1: 500.0,
                        y1: at + 2.0,
                    },
                    words: vec![super::page::Word::plain(t, *at)],
                });
            }
            if let Some(c) = ANNEX.captures(t) {
                let number = c[2].to_uppercase();
                let new = b.annex.as_ref() != Some(&number);
                if new && !contents.contains(&i) && t.len() < 60 && !b.annex_known(&number) {
                    b.start_annex(&number, "", n);
                }
            }
        }
        if contents.contains(&i) {
            continue;
        }
        let mine = in_columns(std::mem::take(&mut lines[i]), page.wide);
        let mine: Vec<Line> = mine.into_iter().flat_map(beside_text).collect();
        // the words inside a drawing belong to it
        let mut areas = std::mem::take(&mut drawings[i]);
        let captions: Vec<Caption> = mine.iter().filter_map(|l| caption(&l.text())).collect();
        let has_figure = captions.iter().any(|c| !c.table);
        let has_table =
            heads.iter().any(|_| true) || captions.iter().any(|c| c.table) || b.table.is_some();
        let mut seen: Vec<(f32, Seen)> = vec![];
        for g in std::mem::take(&mut grids[i]) {
            let small = g.at.wide() < 0.35 * page.wide && g.at.high() < 0.2 * page.high;
            if has_figure && (small || !has_table) {
                areas.push(g.at);
            } else {
                seen.push((g.at.y0, Seen::Grid(g)));
            }
        }
        let inside = |l: &Line| {
            let (x, y) = l.at.mid();
            let one = |a: &Bounds| x > a.x0 - 4.0 && x < a.x1 + 4.0 && y > a.y0 && y < a.y1;
            has_figure && areas.iter().any(one) && caption(&l.text()).is_none()
        };
        // text that runs beside a drawing: the words of the drawing are not part of its lines
        let beside: Vec<Bounds> = areas
            .iter()
            .filter(|a| has_figure && a.wide() < 0.65 * page.wide && a.high() > 50.0)
            .copied()
            .collect();
        let in_drawing = |w: &super::page::Word| {
            let (x, y) = w.at.mid();
            beside
                .iter()
                .any(|a| x > a.x0 - 4.0 && x < a.x1 + 4.0 && y > a.y0 && y < a.y1)
        };
        let mine =
            mine.into_iter()
                .flat_map(|l| match l.words.iter().any(in_drawing) && !inside(&l) {
                    true => layout::lines(l.words.into_iter().filter(|w| !in_drawing(w)).collect()),
                    false => vec![l],
                });
        // two captions next to each other: the lines below them are split at the same place, and
        // the right one comes after the left one
        let mut cut: Option<(f32, f32)> = None;
        let mut second: Vec<Line> = vec![];
        for l in heads.into_iter().chain(mine) {
            if inside(&l) {
                continue;
            }
            let parts = side_by_side(l.clone());
            if let [_, right, ..] = &parts[..] {
                cut = Some((right.at.x0 - 2.0, l.base));
            }
            match cut {
                Some((x, base)) if l.base - base < 2.0 * l.size => {
                    let (a, b): (Vec<_>, Vec<_>) =
                        l.words.iter().cloned().partition(|w| w.at.x0 < x);
                    seen.extend(
                        layout::lines(a)
                            .into_iter()
                            .map(|l| (l.base, Seen::Line(l))),
                    );
                    second.extend(layout::lines(b));
                    cut = Some((x, l.base));
                }
                _ => {
                    cut = None;
                    // after the left caption, at its height: the order is kept by a small step
                    let at = l.base;
                    let all = second.drain(..).enumerate();
                    seen.extend(all.map(|(i, l)| (at - 1.0 + i as f32 * 0.01, Seen::Line(l))));
                    seen.push((l.base, Seen::Line(l)));
                }
            }
        }
        let end = page.high;
        seen.extend(second.into_iter().map(|l| (end, Seen::Line(l))));
        seen.sort_by(|a, b| a.0.total_cmp(&b.0));
        let early = after.is_some_and(|a| i <= a) || (after.is_none() && i == 0 && count > 3);
        b.page(n, page, seen, &areas, early);
    }
    b.finish(&listed);
    b.out
}

/// The letter in front of the numbers of the chapters, in documents with "V5.2 Title" and
/// requirements "5.2.1" below it.
fn letter_of(lines: &[Vec<Line>]) -> Option<char> {
    pattern!(OWN, r"^([A-Z])(\d{1,2}(?:\.\d{1,2})+)[.:]?\s+\p{L}");
    let mut by: HashMap<char, HashSet<String>> = HashMap::new();
    for l in lines.iter().flatten() {
        if let Some(c) = OWN.captures(&l.text()) {
            let letter = c[1].chars().next()?;
            by.entry(letter).or_default().insert(c[2].to_string());
        }
    }
    let (letter, n) = by.into_iter().max_by_key(|(c, n)| (n.len(), *c))?;
    (n.len() > 4).then_some(letter)
}

/// A page of contents without page numbers: titles under the word "Contents", or a page that goes
/// on with them.
fn plain_contents(page: &[Line], after: bool) -> Vec<(String, String)> {
    pattern!(END, r"^(.*?\D)\s+(\d{1,4})$");
    let start = match page
        .iter()
        .take(4)
        .position(|l| CONTENTS.is_match(&l.text()))
    {
        Some(i) => i + 1,
        None if after => 0,
        None => return vec![],
    };
    let texts: Vec<String> = page[start..].iter().map(Line::text).collect();
    let titles = texts
        .iter()
        .filter(|t| t.len() < 110 && !t.ends_with(['.', ';', ',', ':']) && strength(t).is_none());
    let titles: Vec<&String> = titles.collect();
    let numbers: Vec<u32> = (titles.iter())
        .filter_map(|t| Some(Number::parse(t)?.0.at[0]))
        .collect();
    let rising = numbers.windows(2).filter(|w| w[0] <= w[1]).count() + 1;
    let paged = titles.iter().filter(|t| END.is_match(t)).count();
    let most = titles.len() * 10 >= texts.len() * 9;
    let whole =
        numbers.len() > 4 && rising * 10 >= numbers.len() * 8 && numbers.len() * 2 > titles.len();
    if !most || !(whole || titles.len() > 4 && paged * 10 >= titles.len() * 8) {
        return vec![];
    }
    let split = |t: &&String| match END.captures(t) {
        Some(c) if paged * 2 > titles.len() => (c[1].to_string(), c[2].to_string()),
        _ => (t.to_string(), String::new()),
    };
    titles.iter().map(split).collect()
}

/// The caption of a figure at the right of the text is a line of its own.
fn beside_text(l: Line) -> Vec<Line> {
    let mut parts = l.parts(1.2);
    let last = parts
        .last()
        .and_then(|p| caption(&p.text()))
        .is_some_and(|c| !c.table);
    if parts.len() != 2 || !last || caption(&parts[0].text()).is_some() {
        return vec![l];
    }
    // after the text at its left
    parts[1].base += 0.05;
    parts
}

/// "FIGURE 10. Points   FIGURE 11. Events" on one line: two captions.
fn side_by_side(l: Line) -> Vec<Line> {
    let parts = l.parts(0.9);
    let starts: Vec<usize> = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| caption(&p.text()).is_some())
        .map(|(i, _)| i)
        .collect();
    if starts.len() < 2 {
        return vec![l];
    }
    let mut out: Vec<Vec<super::page::Word>> = vec![];
    for (i, p) in parts.into_iter().enumerate() {
        if i == 0 || starts.contains(&i) {
            out.push(vec![]);
        }
        out.last_mut().expect("a part").extend(p.words);
    }
    out.into_iter().flat_map(layout::lines).collect()
}

/// The name, the title and the edition of the document, from its first pages.
fn named(
    first: &[Line],
    lines: &[Vec<Line>],
    edges: &[Vec<(f32, String)>],
    file: &str,
    told: &str,
) -> (String, String, String) {
    let heads = edges.iter().flatten().map(|e| e.1.as_str());
    let mut often: HashMap<String, usize> = HashMap::new();
    for t in heads {
        if let Some(m) = NAME.find(t) {
            *often.entry(m.as_str().to_string()).or_default() += 1;
        }
    }
    let texts: Vec<String> = first.iter().map(Line::text).collect();
    let on_first = texts
        .iter()
        .find_map(|t| NAME.find(t).map(|m| m.as_str().to_string()));
    let name = often
        .into_iter()
        .max_by_key(|(t, n)| (*n, t.len()))
        .map(|x| x.0);
    // of most pages
    let own = || {
        let mut on: HashMap<&str, usize> = HashMap::new();
        for page in edges {
            let its: HashSet<&str> = page
                .iter()
                .map(|e| e.1.trim())
                .filter(|t| t.len() <= 40 && OWN_NAME.is_match(t) && !NO_NAME.is_match(t))
                .collect();
            its.into_iter().for_each(|t| *on.entry(t).or_default() += 1);
        }
        on.into_iter()
            .filter(|(_, n)| n * 2 > edges.len())
            .max_by_key(|(t, n)| (*n, t.len()))
            .map(|x| x.0.to_string())
    };
    let name = name.or(on_first).or_else(own);
    let name = name.unwrap_or_else(|| file.to_string());
    let size = first.iter().map(|l| l.size).fold(0.0, f32::max);
    let all_small = first.iter().all(|l| (l.size - size).abs() < 1.0);
    // "Approved: 2022-09-08", "Superseding …" on a cover
    pattern!(
        COVER,
        r"(?i)^(?:approved|supersed\w+|dated?|issued|published)\b.*\d|\d{4}-\d{2}-\d{2}|:$"
    );
    let of_title = |l: &&Line| {
        let t = l.text();
        let words = t.chars().filter(|c| c.is_alphabetic()).count() > 5;
        let big = l.size > 0.72 * size && !all_small || all_small && l.bold();
        let named = NAME.is_match(&t) || OWN_NAME.is_match(t.trim());
        words && big && !named && !EDITION.is_match(&t) && !OPEN.is_match(&t)
    };
    let its: Vec<&Line> = first
        .iter()
        .filter(of_title)
        .filter(|l| !COVER.is_match(l.text().trim()))
        .collect();
    let title: Vec<String> = its.iter().take(5).map(|l| l.text()).collect();
    let mut early = texts.iter().chain([]).cloned().collect::<Vec<_>>();
    early.extend(lines.iter().take(3).flatten().map(Line::text).take(60));
    pattern!(
        DAY,
        r"(?i)\b(?:approved|dated?|issued|published|approval date)\s*:?\s*(\d{4}-\d{2}-\d{2})\b"
    );
    let edition = early.iter().find_map(|t| {
        EDITION
            .find(t)
            .map(|m| m.as_str().trim_start_matches('(').to_string())
            .map(|t| {
                if t.contains('(') {
                    t
                } else {
                    t.replace(')', "")
                }
            })
    });
    let edition = edition.or_else(|| Some(texts.iter().find_map(|t| DAY.captures(t))?[1].into()));
    let mut title = title.join(" ");
    // the title the file gives itself, if it is on the first pages, or nothing else is known
    pattern!(
        NO_TITLE,
        r"(?i)^(microsoft|untitled|document\d*$|layout \d|slide \d)|\.(docx?|pdf|indd|tex|dvi|fm|odt)\b"
    );
    let words = told.split_whitespace().count() > 1 && !NO_TITLE.is_match(told);
    let shown = texts
        .iter()
        .cloned()
        .chain(lines.iter().take(2).flatten().map(Line::text));
    let shown = bare(&shown.collect::<String>());
    let on = |w: &&str| !bare(w).is_empty() && shown.contains(&bare(w));
    let most =
        told.split_whitespace().filter(on).count() * 5 >= told.split_whitespace().count() * 4;
    // (a small line of the cover that was taken for the title)
    let line = first.iter().any(|l| {
        let own = bare(told);
        l.size < 0.9 * size && !own.is_empty() && bare(&l.text()) == own
    });
    if words && (title.is_empty() || most && !line) {
        title = told.to_string();
    }
    if title.len() > 200 {
        title = title.chars().take(200).collect();
    }
    (name, title, edition.unwrap_or_default())
}

/// What a line says about who may see the document, and whether it locks it.
fn marking(t: &str) -> Option<(String, bool)> {
    let whole = t.trim_matches(|c: char| !c.is_alphanumeric() && c != '©');
    for (re, locks) in [(&*OPEN, false), (&*LOCKED, true)] {
        if let Some(m) = re.find(whole) {
            // most of the line, so not a sentence about markings
            if m.len() * 10 >= whole.len() * 5 || whole.to_lowercase().starts_with("distribution") {
                let t = m.as_str().to_uppercase();
                return Some((t.chars().take(60).collect(), locks));
            }
        }
    }
    None
}

/// The markings in some lines of a document without pages.
pub(super) fn marked_as<'a>(texts: impl Iterator<Item = &'a str>) -> Vec<Marking> {
    let found: BTreeMap<String, bool> = texts.filter_map(marking).collect();
    let mut out: Vec<Marking> = (found.into_iter())
        .map(|(text, locks)| Marking {
            text,
            pages: 1,
            locks,
        })
        .collect();
    out.sort_by_key(|m| !m.locks);
    out
}

/// How the document is classified: said at the edge of its pages, or on a line of its own on the
/// first ones.
fn markings(edges: &[Vec<(f32, String)>], lines: &[Vec<Line>], title: &str) -> Vec<Marking> {
    let mut found: BTreeMap<(String, bool), HashSet<usize>> = BTreeMap::new();
    let title = bare(title);
    let mut look = |i: usize, t: &str| {
        // "Protecting Controlled Unclassified Information" is the title of the document
        let titled = |m: &(String, bool)| {
            let (all, own) = (bare(t), bare(&m.0));
            all.len() > own.len() + 3 && title.contains(&all)
        };
        if let Some(m) = marking(t).filter(|m| !titled(m)) {
            found.entry(m).or_default().insert(i);
        }
    };
    for (i, e) in edges.iter().enumerate() {
        e.iter().for_each(|(_, t)| look(i, t));
    }
    for (i, p) in lines.iter().enumerate().take(4) {
        p.iter().for_each(|l| look(i, &l.text()));
    }
    let copy = lines
        .iter()
        .take(6)
        .flatten()
        .find(|l| COPYRIGHT.is_match(&l.text()));
    let mut out: Vec<Marking> = found
        .into_iter()
        .map(|((text, locks), on)| Marking {
            text,
            pages: on.len(),
            locks,
        })
        .collect();
    if copy.is_some() {
        out.push(Marking {
            text: "©".into(),
            pages: 1,
            locks: false,
        });
    }
    out.sort_by_key(|m| (!m.locks, std::cmp::Reverse(m.pages)));
    out
}

impl Builder {
    fn annex_known(&self, number: &str) -> bool {
        self.out
            .chapters
            .iter()
            .any(|c| c.annex && c.number == number)
    }

    /// One page, from the top to the bottom.
    fn page(&mut self, n: u32, page: &Page, seen: Vec<(f32, Seen)>, areas: &[Bounds], early: bool) {
        let steps: Vec<f32> = {
            let l = seen.iter().filter(|s| matches!(s.1, Seen::Line(_)));
            let l: Vec<f32> = l.map(|s| s.0).collect();
            l.windows(2)
                .map(|w| w[1] - w[0])
                .filter(|d| *d > 3.0)
                .collect()
        };
        let step = usual(&steps).unwrap_or(14.0);
        let left = {
            let x: Vec<f32> = seen
                .iter()
                .filter_map(|s| match &s.1 {
                    Seen::Line(l) => Some(l.at.x0),
                    _ => None,
                })
                .collect();
            usual(&x).unwrap_or(72.0)
        };
        let text_wide = seen.iter().filter_map(|s| match &s.1 {
            Seen::Line(l) => Some(l.at.x1),
            _ => None,
        });
        let right = text_wide.fold(0.0, f32::max);
        // the caption that waits for its table or goes on on the next line: (item, its base)
        let mut captioned: Option<(usize, f32, bool)> = None;
        let mut named_table: Option<(Caption, usize)> = None;
        let mut before: Option<(f32, f32)> = None;
        let mut used: HashSet<usize> = HashSet::new();
        let mut typed: Vec<Line> = vec![];
        let mut title_open: Option<f32> = self.titled.take();
        let count = seen.len();
        let mut tables_here = 0;
        let mut rest = seen.into_iter().enumerate().peekable();
        while let Some((at, (y, s))) = rest.next() {
            let mut line = match s {
                Seen::Grid(g) => {
                    self.flush_typed(&mut typed, named_table.as_ref().map(|t| t.1), n);
                    tables_here += 1;
                    let item = named_table.take().map(|t| t.1);
                    self.grid(g, item, n, at == 0 || tables_here == 1 && before.is_none());
                    before = None;
                    captioned = None;
                    title_open = None;
                    continue;
                }
                Seen::Line(l) => l,
            };
            // the levels at the right of a list of requirements are no part of their text
            if let Some(names) = levels_named(&line) {
                self.side = Some(names);
                before = Some((y, line.at.x1));
                continue;
            }
            let level = match &self.side {
                Some(side) => levels_off(&mut line, side),
                None => String::new(),
            };
            if line.words.is_empty() {
                self.level(&level);
                continue;
            }
            let t = line.text();
            if self.marked.at.contains_key(&(n, height(&line))) {
                self.flush_typed(&mut typed, named_table.take().map(|t| t.1), n);
                self.bookmarked(&line, n);
                (captioned, title_open, before) = (None, None, Some((y, line.at.x1)));
                (self.heading, self.table) = (None, None);
                continue;
            }
            let gap = before.map_or(f32::MAX, |(b, _)| y - b);
            let indent = line.at.x0 - left;
            let centered = {
                let (l, r) = (line.at.x0 - left, right - line.at.x1);
                l > 30.0 && (l - r).abs() < 40.0
            };
            let next_base = rest.peek().map(|x| x.1 .0);
            let alone = gap > 1.35 * step && next_base.is_none_or(|b| b - y > 1.35 * step);
            before = Some((y, line.at.x1));
            // a table or figure is named
            if let Some(c) = caption(&t).filter(|_| {
                gap > 1.1 * step
                    || line.bold()
                    || centered
                    || at < 3
                    || t.starts_with(char::is_uppercase)
                        && t.split(' ').next().is_some_and(|w| w.to_uppercase() == w)
            }) {
                self.flush_typed(&mut typed, named_table.as_ref().map(|t| t.1), n);
                title_open = None;
                let i = self.captioned(&c, n);
                if c.table {
                    captioned = Some((i, y, c.title.is_empty() || !line.text().ends_with('.')));
                    named_table = Some((c, i));
                } else {
                    self.figure(i, &line, areas, &mut used, page, n);
                    captioned = Some((i, y, !line.text().ends_with('.')));
                }
                continue;
            }
            // the title of a table goes on
            if let Some((i, base, open)) = captioned {
                let near = y - base < 1.5 * step.max(line.size) && !LIST_MARK.is_match(&t);
                let its = self.out.items[i].title.clone();
                if near
                    && (open || is_open(&its))
                    && t.len() < 160
                    && NOTE.find(&t).is_none()
                    && Number::parse(&t).is_none()
                {
                    let more = CONTINUED
                        .replace(&t, "")
                        .trim()
                        .trim_end_matches('.')
                        .to_string();
                    let first = self.out.items[i].page == n;
                    if first && !more.is_empty() && !its.ends_with(&more) {
                        let mut all = CONTINUED
                            .replace(&its, "")
                            .trim_end_matches(['-', ' ', '–'])
                            .to_string();
                        self.words.join(&mut all, &more);
                        self.out.items[i].title = all;
                    }
                    captioned = Some((i, y, !t.ends_with('.')));
                    continue;
                }
                captioned = None;
            }
            if CONTENTS.is_match(&t) && at < 4 {
                continue;
            }
            // tables typed with | and -, or with gaps, under a caption
            let is_typed =
                t.contains('|') || (t.len() > 6 && t.chars().all(|c| "-_=+ ".contains(c)));
            if is_typed
                && (named_table.is_some() || t.matches('|').count() > 1 || !typed.is_empty())
            {
                typed.push(line);
                continue;
            }
            if let Some((_, i)) = &named_table {
                let i = *i;
                let table = self.out.items[i].table.is_none() || !typed.is_empty();
                let parts = line.parts(1.2).len();
                if table
                    && (parts > 1
                        || !typed.is_empty()
                            && gap < 1.8 * step
                            && indent > 0.0
                            && line.at.x1 < 0.6 * right)
                {
                    typed.push(line);
                    continue;
                }
            }
            if !typed.is_empty() {
                let i = named_table.take().map(|t| t.1);
                self.flush_typed(&mut typed, i, n);
            }
            named_table = None;
            // an annex or chapter
            let big = line.size > 1.25 * self.size && t.len() < 100;
            let lonely = t.len() < 90 && (centered || line.bold() || alone || big || at < 2);
            if lonely {
                if let Some(c) = ANNEX.captures(&t).filter(|c| {
                    c[3].is_empty() || t.to_uppercase() == t || c[3].starts_with(char::is_uppercase)
                }) {
                    let number = c[2].to_uppercase();
                    let title = if REFERS.is_match(&c[3]) { "" } else { &c[3] };
                    if !self.annex_known(&number) {
                        self.start_annex(&number, title.trim(), n);
                        self.titled = None;
                        title_open = title.is_empty().then_some(y);
                    } else if title_open.is_none() && self.annex.as_ref() == Some(&number) {
                        title_open = Some(y);
                    }
                    continue;
                }
                if let Some(c) = DIVISION.captures(&t).filter(|c| {
                    strength(&c[3]).is_none()
                        && (t.to_uppercase() == t || line.bold() || centered || big)
                }) {
                    let number = format!("{} {}", &c[1], &c[2]);
                    self.last = Number::default();
                    self.chapter(&number, c[3].trim(), 1, n, false);
                    title_open = c[3].is_empty().then_some(y);
                    continue;
                }
                let plain = t.trim_end_matches(['.', ':']);
                let again = self.again.contains(&plain.to_lowercase());
                if PLAIN_CHAPTER.is_match(plain) && Number::parse(&t).is_none() && !again {
                    let known = self
                        .out
                        .chapters
                        .last()
                        .is_some_and(|c| c.title.eq_ignore_ascii_case(plain));
                    if !known {
                        self.last = Number::default();
                        self.annex = None;
                        self.chapter("", plain, 1, n, false);
                    }
                    title_open = None;
                    continue;
                }
            }
            // the title of the annex on the lines below it
            if let Some(base) = title_open {
                let capitals = t.to_uppercase() == t || centered || line.bold() || big;
                let numbered = Number::parse(&t).is_some_and(|x| !x.2.is_empty());
                let near = base == 0.0 || y - base < 5.0 * step;
                if capitals && !numbered && near && t.len() < 120 {
                    if let Some(c) = self.out.chapters.last_mut() {
                        if !c.title.is_empty() {
                            c.title.push(' ');
                        }
                        c.title.push_str(&t);
                        if c.part == Part::Main {
                            c.part = part_of(&c.title).unwrap_or(Part::Main);
                        }
                    }
                    title_open = Some(y);
                    continue;
                }
                title_open = None;
            }
            // the pages before the contents have a title and no clauses
            if early && self.out.chapters.is_empty() {
                continue;
            }
            if self.numbered(&line, &t, alone || big, n) {
                self.table = None;
                self.level(&level);
                continue;
            }
            // the title of the clause goes on
            let below = self.in_capitals;
            if let Some((base, chapter)) = self.heading.take() {
                let capitals = t.to_uppercase() == t && t.chars().any(char::is_alphabetic);
                let bold = line.words.iter().take_while(|w| w.bold).count();
                let only = std::mem::take(&mut self.in_capitals);
                let more = match capitals {
                    true => line.words.len(),
                    false if only => 0,
                    false => bold,
                };
                if y > base && y - base < 1.3 * step.max(line.size * 1.1) && more > 0 {
                    let of = |w: &[super::page::Word]| {
                        w.iter()
                            .map(|w| w.text.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    let (a, b) = (of(&line.words[..more]), of(&line.words[more..]));
                    let i = self.out.items.len() - 1;
                    let mut title = std::mem::take(&mut self.out.items[i].title);
                    self.words.join(&mut title, a.trim_end_matches('.'));
                    if let Some(c) = self.out.chapters.last_mut().filter(|_| chapter) {
                        c.title = title.clone();
                    }
                    self.out.items[i].title = title;
                    self.text(&b, false, n);
                    continue;
                }
            }
            // "(2) ACCOUNT MANAGEMENT | AUTOMATED …" below "AC-2"
            pattern!(
                MORE,
                r"^(\(\d{1,3}\))\s+\p{Lu}[\p{Lu}\d ,/&()’'—–-]+\|\s*(\p{Lu}[^\p{Ll}]*)?$"
            );
            if let Some(c) = MORE.captures(&t) {
                let (chapter, part) = self.here(n);
                let its = self.out.chapters.iter().find(|x| x.id == chapter);
                let number = its.map_or(String::new(), |x| x.number.clone());
                if part == Part::Main && !number.is_empty() {
                    let title = c.get(2).map_or("", |m| m.as_str().trim());
                    self.item(Kind::Clause, &format!("{number}{}", &c[1]), title, "", n);
                    self.open = false;
                    self.heading = Some((y, false));
                    self.in_capitals = true;
                    continue;
                }
            }
            // a heading without a number
            let next_far = next_base.is_none_or(|b| b - y > 1.15 * step);
            let heading = (line.bold() || big)
                && t.len() < 100
                && gap > 1.2 * step
                && next_far
                && !below
                && !t.ends_with(['.', ',', ';'])
                && !LIST_MARK.is_match(&t);
            if heading {
                let (_, part) = self.here(n);
                if part != Part::Abbreviations {
                    let c = self.out.chapters.last().expect("a chapter");
                    let number = c.number.clone();
                    self.item(Kind::Clause, &number, t.trim_end_matches(':'), "", n);
                    self.open = false;
                    continue;
                }
            }
            let (_, part) = self.here(n);
            if part == Part::Abbreviations {
                // kept as lines, split into two columns at the end
                let i = self.clause(n);
                let item = &mut self.out.items[i];
                item.to = n;
                if !item.text.is_empty() {
                    item.text.push('\n');
                }
                let parts: Vec<String> = line.parts(0.75).iter().map(Line::text).collect();
                item.text.push_str(&parts.join("\t"));
                self.columns.push((i, n, line));
                continue;
            }
            let new = gap > 1.35 * step
                || LIST_MARK.is_match(&t)
                || (indent > 12.0 && gap > 1.1 * step)
                || NOTE.is_match(&t)
                || is_explained(&t);
            self.table = self
                .table
                .filter(|_| at + 1 < count && gap < 3.0 * step && NOTE.is_match(&t));
            self.text(&t, new, n);
            self.level(&level);
        }
        self.flush_typed(&mut typed, named_table.map(|t| t.1), n);
        // figures without a caption are part of the text: they are seen on the page
        if let Some(c) = self.out.chapters.last_mut() {
            c.to = n;
        }
    }
}

fn usual(all: &[f32]) -> Option<f32> {
    let mut count: HashMap<i32, usize> = HashMap::new();
    for v in all {
        *count.entry((v * 2.0).round() as i32).or_default() += 1;
    }
    let near = |k: i32| (-1..=1).filter_map(|d| count.get(&(k + d))).sum::<usize>();
    count
        .keys()
        .copied()
        .max_by_key(|k| (near(*k), -*k))
        .map(|k| k as f32 / 2.0)
}

impl Builder {
    /// The item of a caption: a new one, or the one that goes on.
    fn captioned(&mut self, c: &Caption, n: u32) -> usize {
        let kind = if c.table { Kind::Table } else { Kind::Figure };
        let same = |i: &Item| i.kind == kind && i.number.eq_ignore_ascii_case(&c.number);
        // the same number again soon after is the same table, whatever is written behind it
        let known = self.out.items.iter().rposition(same);
        let known = known.filter(|i| c.continued || self.out.items[*i].to + 1 >= n);
        if let Some(i) = known {
            let item = &mut self.out.items[i];
            item.to = n;
            if item.title.is_empty() {
                item.title = c.title.clone();
            }
            return i;
        }
        self.item(kind, &c.number, &c.title, "", n)
    }

    /// The drawing a caption belongs to: the one just above it, or below.
    fn figure(
        &mut self,
        i: usize,
        line: &Line,
        areas: &[Bounds],
        used: &mut HashSet<usize>,
        page: &Page,
        n: u32,
    ) {
        let over = |a: &Bounds| a.x0 < line.at.x1 + 20.0 && a.x1 > line.at.x0 - 20.0;
        let free = |i: &usize| !used.contains(i) && over(&areas[*i]);
        let above = (0..areas.len())
            .filter(free)
            .filter(|i| areas[*i].y1 < line.at.y0 + 8.0)
            .min_by(|a, b| (line.at.y0 - areas[*a].y1).total_cmp(&(line.at.y0 - areas[*b].y1)));
        let below = (0..areas.len())
            .filter(free)
            .filter(|i| areas[*i].y0 > line.at.y1 - 8.0)
            .min_by(|a, b| areas[*a].y0.total_cmp(&areas[*b].y0));
        let Some(first) = above.or(below) else {
            if self.out.items[i].place.is_none() {
                let what = self.out.items[i].number.clone();
                self.notice(n, "no_figure", what);
            }
            return;
        };
        used.insert(first);
        // the other pieces of the same drawing
        let mut at = areas[first];
        let is_above = above.is_some();
        loop {
            let more = (0..areas.len()).filter(|i| !used.contains(i)).find(|i| {
                let a = &areas[*i];
                let near = a.y0 < at.y1 + 40.0 && a.y1 > at.y0 - 40.0;
                let side = a.x0 < at.x1 + 40.0 && a.x1 > at.x0 - 40.0;
                near && side && (a.y1 < line.at.y0 + 8.0) == is_above && over(a)
            });
            let Some(m) = more else { break };
            used.insert(m);
            at = at.with(&areas[m]);
        }
        let item = &mut self.out.items[i];
        if item.page == n && item.place.is_none() {
            let edge = 8.0;
            item.place = Some([
                (at.x0 - edge).max(0.0),
                (at.y0 - edge).max(0.0),
                (at.x1 + edge).min(page.wide),
                (at.y1 + edge).min(page.high),
            ]);
        }
    }

    /// The conformance level of the clause that is open.
    fn level(&mut self, t: &str) {
        let last = self.out.items.iter_mut().rev();
        let Some(i) = last.take(3).find(|i| i.kind == Kind::Clause) else {
            return;
        };
        if !t.is_empty() && !i.level.contains(t) {
            if !i.level.is_empty() {
                i.level.push_str(", ");
            }
            i.level.push_str(t);
        }
    }

    /// A requirement in a frame: "Requirement 4 | /req/response", "A | The response SHALL …".
    fn framed(&mut self, g: &Grid, n: u32, first: bool) -> bool {
        let rows: Vec<Vec<String>> = (g.rows.iter())
            .map(|r| r.cells.iter().flatten().map(|c| c.text.clone()).collect())
            .collect();
        if let Some(f) = tables::framed(&rows) {
            let i = self.item(Kind::Clause, &f.number, &f.title, &f.text, n);
            self.boxed = Some(i);
            self.table = None;
            return true;
        }
        // the frame goes on at the top of the next page
        let Some(i) = self
            .boxed
            .filter(|i| first && self.out.items[*i].to + 1 == n)
        else {
            return false;
        };
        let part = |r: &Vec<String>| r.first().is_some_and(|c| c.trim().chars().count() < 3);
        if g.columns() > 3 || !rows.iter().all(part) {
            return false;
        }
        let item = &mut self.out.items[i];
        item.to = n;
        for l in rows.iter().filter_map(|r| tables::frame_line(r)) {
            // the rest of the row at the end of the page before
            item.text.push(if l.1 { '\n' } else { ' ' });
            item.text.push_str(&l.0);
        }
        true
    }

    /// A table with ruled lines. `item`: the caption above it.
    fn grid(&mut self, g: Grid, item: Option<usize>, n: u32, first: bool) {
        if item.is_none() && self.framed(&g, n, first) {
            return;
        }
        let piece = Piece::of(&g, n);
        if piece.rows.is_empty() && item.is_none() {
            return;
        }
        // without a caption at the top of a page: the table of the page before
        let open = self.table.filter(|t| {
            let i = &self.out.items[*t];
            let cols = i.table.as_ref().map_or(0, |t| t.columns.len());
            first && i.to + 1 >= n && cols == piece.names.len()
        });
        // a caption at the end of the page before
        let last = self.out.items.iter().rposition(|i| i.kind == Kind::Table);
        let named = last.filter(|i| {
            let i = &self.out.items[*i];
            i.table.is_none() && i.to + 1 >= n && first
        });
        let i = item.or(named).or(open).unwrap_or_else(|| {
            // the clause it stands in: "C.5.5.2", else the chapter
            let clause = self.out.items.iter().rev().find(|i| i.kind == Kind::Clause);
            let (number, title) = match (clause, self.out.chapters.last()) {
                (Some(i), Some(c)) if i.chapter == c.id && !i.number.is_empty() => {
                    (i.number.clone(), i.title.clone())
                }
                (_, Some(c)) => (c.number.clone(), c.title.clone()),
                _ => (String::new(), String::new()),
            };
            self.item(Kind::Table, &number, &title, "", n)
        });
        self.add(i, piece, n);
    }

    fn add(&mut self, i: usize, piece: Piece, n: u32) {
        let item = &mut self.out.items[i];
        item.to = item.to.max(n);
        let fits = match &mut item.table {
            Some(t) => t.go_on(piece),
            None => {
                item.table = Some(tables::Table::start(piece));
                true
            }
        };
        if !fits {
            let what = item.number.clone();
            self.notice(n, "columns", what);
        }
        self.table = Some(i);
    }

    /// A table without lines: rows that were collected below a caption, or typed with |.
    fn flush_typed(&mut self, lines: &mut Vec<Line>, item: Option<usize>, n: u32) {
        let lines = std::mem::take(lines);
        if lines.is_empty() {
            return;
        }
        if let Some(p) = Piece::typed(&lines, n) {
            let i = item.unwrap_or_else(|| {
                let c = self.out.chapters.last();
                let (number, title) = c
                    .map(|c| (c.number.clone(), c.title.clone()))
                    .unwrap_or_default();
                self.item(Kind::Table, &number, &title, "", n)
            });
            self.add(i, p, n);
            return;
        }
        for l in lines {
            let t = l.text();
            if t.chars().any(char::is_alphanumeric) {
                self.text(&t, true, n);
            }
        }
    }

    fn finish(&mut self, listed: &[(String, String)]) {
        // what the contents name and the pages do not have
        let have: HashSet<&str> = self
            .out
            .chapters
            .iter()
            .map(|c| c.number.as_str())
            .collect();
        let items: HashSet<&str> = self.out.items.iter().map(|i| i.number.as_str()).collect();
        let mut missing: Vec<Notice> = vec![];
        let marks = &self.marked.numbers;
        for (n, t) in listed
            .iter()
            .filter(|x| marks.is_empty() || marks.contains(&x.0))
        {
            if !have.contains(n.as_str()) && !items.contains(n.as_str()) {
                missing.push(Notice {
                    page: 0,
                    kind: "contents".into(),
                    detail: format!("{n} {t}"),
                });
            }
        }
        self.out.notices.append(&mut missing);
        // an annex that says it is for information only
        let told: HashSet<String> = self
            .out
            .items
            .iter()
            .filter(|i| i.kind == Kind::Clause && INFORMATIVE.is_match(&i.text))
            .map(|i| i.chapter.clone())
            .collect();
        let mut inform = false;
        let chapters = self.out.chapters.clone();
        for (k, c) in chapters.iter().enumerate() {
            if c.level == 1 {
                let its = chapters[k..].iter().enumerate();
                let mut its = its.take_while(|(j, x)| *j == 0 || x.level > 1).take(3);
                inform = c.annex
                    && (its.any(|(_, x)| told.contains(&x.id)) || INFORMATIVE.is_match(&c.title));
            }
            if inform {
                self.out.chapters[k].part = Part::Info;
            }
            // an annex that has all it says below "Scope"
            let next = chapters[k + 1..]
                .iter()
                .find(|x| x.level <= c.level)
                .map_or(self.out.pages as u32, |x| x.page);
            let annex = chapters[..k]
                .iter()
                .rev()
                .find(|x| x.level == 1)
                .is_some_and(|x| x.annex);
            if !inform && annex && c.level == 2 && c.part == Part::Info && next > c.page + 4 {
                self.out.chapters[k].part = Part::Main;
            }
        }
        front(&mut self.out.chapters);
        self.abbreviations();
        classify(&mut self.out);
    }

    /// The lines of the lists of abbreviations as pairs.
    fn abbreviations(&mut self) {
        let mut by: BTreeMap<usize, Vec<(u32, Line)>> = BTreeMap::new();
        for (i, n, l) in std::mem::take(&mut self.columns) {
            by.entry(i).or_default().push((n, l));
        }
        let mut new: Vec<(usize, Vec<Item>)> = vec![];
        for (i, lines) in by {
            let all: Vec<&Line> = lines.iter().map(|l| &l.1).collect();
            let Some(x) = second_column(&all) else {
                continue;
            };
            let chapter = self.out.items[i].chapter.clone();
            let mut pairs: Vec<Item> = vec![];
            for (n, l) in &lines {
                let (a, b): (Vec<_>, Vec<_>) = l.words.iter().cloned().partition(|w| w.at.x0 < x);
                let text = |w: Vec<super::page::Word>| {
                    layout::lines(w)
                        .iter()
                        .map(Line::text)
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let (a, b) = (text(a), text(b));
                match pairs.last_mut() {
                    _ if !a.is_empty() && !b.is_empty() && a.chars().count() < 40 => {
                        pairs.push(Item {
                            chapter: chapter.clone(),
                            kind: Kind::Definition,
                            title: a,
                            text: b,
                            page: *n,
                            to: *n,
                            ..Default::default()
                        })
                    }
                    Some(p) if a.is_empty() && !b.is_empty() => {
                        p.text.push(' ');
                        p.text.push_str(&b);
                    }
                    _ => {}
                }
            }
            if pairs.len() * 2 > lines.len() {
                self.out.items[i].text.clear();
                new.push((i, pairs));
            }
        }
        for (i, pairs) in new.into_iter().rev() {
            self.out.items.splice(i + 1..i + 1, pairs);
        }
    }
}

/// The cover, and what stands before the first chapter when the chapters have numbers: they tell
/// about the document.
pub(super) fn front(all: &mut [Chapter]) {
    // the highest level that has several chapters with a number
    let numbered = |c: &Chapter| !c.annex && c.number.contains(|c: char| c.is_ascii_digit());
    let level = (1..=3).find(|n| {
        let its = all.iter().filter(|c| c.level == *n && numbered(c));
        its.count() > 2
    });
    let own = |c: &Chapter| Some(c.level) == level && numbered(c);
    let first = all
        .iter()
        .position(own)
        .filter(|_| all.iter().filter(|c| own(c)).count() > 2);
    let cover = all
        .first()
        .is_some_and(|c| c.number.is_empty() && c.title.is_empty());
    let front = first.unwrap_or(usize::from(cover && all.len() > 1));
    for c in all[..front].iter_mut().filter(|c| c.part == Part::Main) {
        c.part = Part::Info;
    }
}

/// How binding a clause is whose text has no word for it: "Requirement 4", or one with a
/// conformance level ("Level AA").
fn given(i: &Item) -> Option<Strength> {
    pattern!(REQUIRED, r"(?i)^(requirement|req|gereksinim)\b");
    pattern!(CLASS, r"(?i)^requirements? class");
    let n = i.number.as_str();
    let starts = |t: &str| n.to_lowercase().starts_with(t);
    if CLASS.is_match(n) {
        None
    } else if REQUIRED.is_match(n) {
        Some(Strength::Must)
    } else if starts("recommendation") || starts("öneri") {
        Some(Strength::Should)
    } else if starts("permission") || starts("izin") {
        Some(Strength::May)
    } else {
        (!i.level.is_empty()).then_some(Strength::Must)
    }
}

/// The conformance level of a clause that stands in its text, in a line of its own: "(Level AA)".
fn levels_in_text(items: &mut [Item]) {
    pattern!(
        LEVEL,
        r"^\(?(?:(?i:level|seviye|düzey)\s+)?(A{1,3}|\d|L\d)\)?$"
    );
    let at = |i: &Item| {
        let own = i.kind == Kind::Clause && i.level.is_empty();
        let mut first = i.text.lines().take(2).filter(|_| own);
        first.position(|l| LEVEL.is_match(l.trim()))
    };
    let found: Vec<(usize, usize)> = (items.iter().enumerate())
        .filter_map(|(n, i)| Some((n, at(i)?)))
        .collect();
    if found.len() < 8 {
        return;
    }
    for (n, l) in found {
        let mut lines: Vec<&str> = items[n].text.lines().collect();
        let level = LEVEL.captures(lines.remove(l).trim());
        let level = level.map_or(String::new(), |c| c[1].to_string());
        let text = lines.join("\n");
        (items[n].text, items[n].level) = (text, level);
    }
}

/// The clauses of a list of requirements in a table: a row for each, with its number.
fn listed(out: &mut Reading) {
    let wording = out.wording;
    let mut items = Vec::with_capacity(out.items.len());
    for i in std::mem::take(&mut out.items) {
        let its = i
            .table
            .as_ref()
            .and_then(|t| tables::requirements(t, wording));
        match its {
            Some(all) => items.extend(all.into_iter().map(|r| Item {
                chapter: i.chapter.clone(),
                number: r.number,
                title: r.title,
                text: r.text,
                level: r.level,
                page: if r.page > 0 { r.page } else { i.page },
                to: if r.page > 0 { r.page } else { i.to },
                ..Default::default()
            })),
            None => items.push(i),
        }
    }
    out.items = items;
}

/// What the rows of a table say in words: "`stop_id`: Required if …".
fn rules_in(t: &tables::Table, wording: Wording) -> Vec<Rule> {
    use tables::Role;
    // "Customer cannot be reached" says what a code means
    pattern!(CANNOT, r"(?i)\b(?:cannot|can not|can't)\b");
    let mut out = vec![];
    for r in &t.rows {
        let texts = (t.columns.iter().zip(&r.cells))
            .filter(|(c, text)| {
                matches!(c.role, Role::Description | Role::Other) && text.len() > 25
            })
            .map(|(_, text)| text.split_whitespace().collect::<Vec<_>>().join(" "));
        let name = match (t.code_of(r), t.name_of(r)) {
            (c, _) if !c.is_empty() => c,
            (_, n) => n,
        };
        for text in texts.filter(|x| *x != name) {
            for rule in rules_of(&text, wording) {
                if strength_in(&CANNOT.replace_all(&rule.text, " "), wording).is_none() {
                    continue;
                }
                let text = match name.is_empty() {
                    true => rule.text,
                    false => format!("{name}: {}", rule.text),
                };
                out.push(Rule { text, ..rule });
            }
        }
    }
    out
}

/// "It shall satisfy the criterion in Table 10.1", and that table is only a text in a frame, read
/// as the text of the clause: no table is missing. The clauses with the number of such a frame.
fn in_frames(items: &mut Vec<Item>) -> HashMap<usize, String> {
    let mut out = HashMap::new();
    let mut kept: Vec<Item> = Vec::with_capacity(items.len());
    for i in std::mem::take(items) {
        let own = kept.last().filter(|c| {
            let open = i.kind == Kind::Table && i.table.is_none() && !i.number.is_empty();
            open && c.kind == Kind::Clause
                && c.chapter == i.chapter
                && after_name(&c.text, &i.number).is_some_and(|t| t.len() > 40)
        });
        match own {
            Some(_) => {
                out.insert(kept.len() - 1, i.number);
            }
            None => kept.push(i),
        }
    }
    *items = kept;
    out
}

/// The paragraphs after the one that names a table, up to the first note.
fn after_name(text: &str, number: &str) -> Option<String> {
    let mut paras = text.lines();
    let number = number.to_lowercase();
    // (named at its end, and what follows is a sentence, not the rows of a table)
    paras.find(|p| {
        let p = p.trim_end_matches(['.', ':']).to_lowercase();
        p.ends_with(&number)
    })?;
    let rest: Vec<&str> = paras.take_while(|p| !NOTE.is_match(p)).collect();
    let sentence = |t: &&&str| t.split(' ').count() > 7 && t.ends_with(['.', ':', ';']);
    rest.first().filter(sentence)?;
    Some(rest.join("\n"))
}

/// What the items hold, once their chapters are known; their ids, and where each chapter ends.
pub(super) fn classify(out: &mut Reading) {
    listed(out);
    levels_in_text(&mut out.items);
    let framed = in_frames(&mut out.items);
    out.wording.commands = {
        let mains = out.chapters.iter().filter(|c| c.part == Part::Main);
        let main: HashSet<&str> = mains.map(|c| c.id.as_str()).collect();
        let its = |i: &&Item| i.kind == Kind::Clause && main.contains(i.chapter.as_str());
        in_commands(&out.items.iter().filter(its).collect::<Vec<_>>())
    };
    let wording = out.wording;
    // an "Overview" or "Introduction" that has several duties in it is more than that
    pattern!(
        LOOSE,
        r"(?i)^(introduction|overview|background|conventions|giriş|genel bakış)\b"
    );
    let mut duties: HashMap<&str, usize> = HashMap::new();
    for i in out.items.iter().filter(|i| i.kind == Kind::Clause) {
        let its = rules_of(&i.text, wording);
        let n = its.iter().filter(|r| r.strength == Strength::Must).count();
        *duties.entry(&i.chapter).or_default() += n;
    }
    for c in out.chapters.iter_mut().filter(|c| c.part == Part::Info) {
        if LOOSE.is_match(&c.title) && duties.get(c.id.as_str()).is_some_and(|n| *n > 2) {
            c.part = Part::Main;
        }
    }
    // types and their duties, described in a chapter "Definitions"
    let terms = |c: &&mut Chapter| c.part == Part::Definitions;
    for c in out.chapters.iter_mut().filter(terms) {
        let named = part_of(&c.title).is_none() && !c.number.is_empty() && c.title.contains(' ');
        if named && duties.get(c.id.as_str()).is_some_and(|n| *n > 0) {
            c.part = Part::Main;
        }
    }
    let parts: HashMap<String, Part> = out
        .chapters
        .iter()
        .map(|c| (c.id.clone(), c.part))
        .collect();
    let mut alone: Vec<Notice> = vec![];
    // the clauses with a "Discussion" of their own below them
    let discussed: HashSet<usize> = (out.items.windows(2).enumerate())
        .filter(|(_, w)| w[0].number == w[1].number && is_explained(&w[1].title))
        .filter(|(_, w)| w[0].kind == Kind::Clause && !is_explained(&w[0].title))
        .map(|(n, _)| n)
        .collect();
    for (n, i) in out.items.iter_mut().enumerate() {
        let part = parts.get(&i.chapter).copied().unwrap_or_default();
        match i.kind {
            Kind::Clause => {
                if part == Part::Definitions && !i.title.is_empty() && !i.text.is_empty() {
                    i.kind = Kind::Definition;
                    continue;
                }
                if part == Part::Main && !(wording.commands && is_explained(&i.title)) {
                    i.rules = rules_with(&i.text, wording, discussed.contains(&n));
                    if let Some(s) = given(i).filter(|_| i.rules.is_empty()) {
                        i.rules = vec![Rule {
                            text: i.text.chars().take(3000).collect(),
                            strength: s,
                        }];
                    }
                    // the rule and the text it names belong together
                    if let Some(number) = framed.get(&n) {
                        let text = after_name(&i.text, number).unwrap_or_default();
                        let named = |r: &Rule| r.text.contains(number.as_str());
                        if let Some(k) = i.rules.iter().position(named) {
                            i.rules.retain(|r| named(r) || !text.contains(&r.text));
                            let k = k.min(i.rules.len() - 1);
                            let own = &mut i.rules[k].text;
                            own.push('\n');
                            own.extend(text.chars().take(3000));
                        }
                    }
                    i.content = content_of(&i.text, &i.rules);
                }
            }
            Kind::Table => {
                let Some(t) = &mut i.table else {
                    alone.push(Notice {
                        page: i.page,
                        kind: "no_table".into(),
                        detail: i.number.clone(),
                    });
                    continue;
                };
                t.roles();
                if part == Part::Main {
                    i.content = t.content();
                    // rows of a document of commands are read as rows
                    let words = Wording {
                        commands: false,
                        ..wording
                    };
                    i.rules = rules_in(t, words);
                }
            }
            Kind::Figure if part == Part::Main => i.content = Content::Pictures,
            _ => {}
        }
    }
    out.notices.append(&mut alone);
    // where the requirements are a list with numbers or levels, the texts between them explain
    let own = |i: &Item| {
        i.kind == Kind::Clause
            && (!i.level.is_empty() || given(i).is_some() || TOLD.is_match(&i.text))
    };
    let lists = out.items.iter().filter(|i| own(i)).count();
    let ruled = |i: &&Item| i.kind == Kind::Clause && !i.rules.is_empty();
    if lists >= 15 && lists * 10 >= out.items.iter().filter(ruled).count() * 6 {
        for i in out
            .items
            .iter_mut()
            .filter(|i| i.kind == Kind::Clause && !own(i))
        {
            i.rules.retain(|r| r.strength == Strength::Must);
            i.content = content_of(&i.text, &i.rules);
        }
    }
    super::checks::find(&out.chapters, &mut out.items);
    // a clause without a text is only a heading
    out.items
        .retain(|i| i.kind != Kind::Clause || !i.text.trim().is_empty());
    for (n, i) in out.items.iter_mut().enumerate() {
        i.id = n as u32 + 1;
    }
    // where each chapter ends
    let last = out.pages as u32;
    for k in 0..out.chapters.len() {
        let c = &out.chapters[k];
        let next = out.chapters[k + 1..].iter().find(|x| x.level <= c.level);
        let to = next.map_or(last, |x| x.page).max(c.page);
        out.chapters[k].to = to;
    }
    out.notices.sort_by_key(|n| n.page);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sentence_may_end_with_the_number_of_a_table() {
        let t = "The code shall be one of the codes in TABLE I. If there is none, see Fig. 3 (as J. Smith says). It ends here.";
        let s = sentences(t);
        assert_eq!(s.len(), 3, "{s:?}");
        assert!(
            s[0].ends_with("TABLE I.") && s[1].ends_with("says)."),
            "{s:?}"
        );
        assert_eq!(
            sentences("A. Text of the U.S. Army e.g. in part B").len(),
            1
        );
    }

    #[test]
    fn a_command_is_told_from_a_heading_and_a_description() {
        for t in [
            "Enforce approved authorizations for access to the system.",
            "b. Assign account managers;",
            "(3) Automatically disable accounts after 30 days.",
            "Upon termination of employment, revoke all credentials.",
            "Review the list of users every month.",
            "Employ tools that are approved.",
            "Do not store passwords in plain text.",
        ] {
            assert!(is_command(t), "{t}");
        }
        for t in [
            "Refresh token rotation may be used.",
            "Control of access is a wide field.",
            "Test procedures are described in annex B.",
            "The list of users is kept by the owner.",
        ] {
            assert!(!is_command(t), "{t}");
        }
    }

    #[test]
    fn an_explanation_ends_where_the_next_requirement_starts() {
        assert!(is_explained("DISCUSSION") && is_explained("Related Controls: AC-3, AC-5."));
        assert!(!is_explained(
            "References to other documents shall be dated."
        ));
        assert!(goes_on("(2) TOOL LIST | LOST TOOLS") && goes_on("Control Enhancements:"));
        assert!(!goes_on("(2) The list can be kept on paper."));
        let text = "Keep a list of all tools:\na. with their place; and\nb. with their owner.\nDiscussion: Lost tools must not be underestimated.\n(1) TOOL LIST | LOST TOOLS\nReport lost tools within a day.";
        let commands = Wording {
            commands: true,
            ..Default::default()
        };
        let rules = rules_of(text, commands);
        let all: Vec<&str> = rules.iter().map(|r| r.text.as_str()).collect();
        assert!(!all.iter().any(|t| t.contains("underestimated")), "{all:?}");
        assert!(all.iter().any(|t| t.contains("within a day")), "{all:?}");
        assert!(
            all.iter().any(|t| t.contains("with their owner")),
            "{all:?}"
        );
    }

    fn line(text: &str, size: f32) -> Line {
        let words = text
            .split(' ')
            .map(|w| crate::standards::page::Word::plain(w, size))
            .collect();
        Line {
            at: Bounds::default(),
            base: 0.0,
            size,
            words,
        }
    }

    #[test]
    fn name_title_and_edition_are_read_from_the_cover() {
        let cover = [
            line("EN 399 645 V2.1.1 (2020-06)", 12.0),
            line("Lamps and Switches; Rules for Lamps in Homes", 20.0),
        ];
        let read = |first: &[Line], told: &str| named(first, &[], &[], "file", told);
        let (name, title, edition) = read(&cover, "");
        assert_eq!(name, "EN 399 645");
        assert_eq!(title, "Lamps and Switches; Rules for Lamps in Homes");
        assert_eq!(edition, "V2.1.1");
        // only a day is known, and the title of the file is a small line of the cover
        let cover = [
            line("RULES FOR LAMPS", 20.0),
            line("Approved: 2022-09-08", 12.0),
            line("The purpose of this document", 12.0),
        ];
        let (_, title, edition) = read(&cover, "The purpose of this document");
        assert_eq!(
            (title.as_str(), edition.as_str()),
            ("RULES FOR LAMPS", "2022-09-08")
        );
    }

    #[test]
    fn a_title_that_names_a_marking_is_no_marking() {
        let title = "Protecting Controlled Unclassified Information";
        let first = vec![line(title, 20.0)];
        assert_eq!(markings(&[], std::slice::from_ref(&first), title).len(), 0);
        let head = vec![(10.0, "CONTROLLED UNCLASSIFIED INFORMATION".to_string())];
        let all = markings(&[head], &[first], title);
        assert!(all.len() == 1 && all[0].locks, "{all:?}");
    }

    #[test]
    fn short_lines_below_every_clause_are_no_running_heads() {
        let page = |n: usize| {
            let texts = ["Rules for Lamps", "Discussion", "A lamp is", "Discussion"];
            let mut its: Vec<Line> = texts.iter().map(|t| line(t, 10.0)).collect();
            its.push(line(
                &format!("Text of clause {}", ["one", "two"][n % 2]),
                10.0,
            ));
            its
        };
        let mut pages: Vec<Vec<Line>> = (0..6).map(page).collect();
        repeated(&mut pages);
        let left: Vec<String> = pages[0].iter().map(Line::text).collect();
        assert!(!left.contains(&"Rules for Lamps".to_string()), "{left:?}");
        assert!(left.contains(&"Discussion".to_string()), "{left:?}");
    }

    #[test]
    fn a_table_that_frames_a_text_belongs_to_its_clause() {
        let clause = "The page shall satisfy the criterion in Table 9.1.\nA user can stop every sound that plays longer than three seconds.\nNOTE: This is new.";
        let said = after_name(clause, "Table 9.1").unwrap_or_default();
        assert!(said.contains("stop every sound"), "{said}");
        // rows are no sentence: such a table is missing
        let rows = "The formats are listed in Table 2.5.\nName Size Kind\nRGB 24 colour";
        assert_eq!(after_name(rows, "Table 2.5"), None);
    }
}
