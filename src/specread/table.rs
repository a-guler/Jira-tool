//! Tables of requirements: a sheet of Excel, a CSV file, or a table in Word, PDF or Confluence.
//! The header is searched for (titles may stand above it) and says which column is what.
use super::*;

/// What a column holds, from its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Col {
    /// `sure`: "Requirement ID"; not: "No", "#"
    Id {
        sure: bool,
    },
    /// `sure`: "Requirement"; not: "Description"
    Text {
        sure: bool,
    },
    Title,
    Section,
    Type,
    Status,
    /// Of a list of revisions or abbreviations
    Other,
}

pattern!(
    H_ID,
    r"^((object |artifact )?(id|identifier|identification)|kimlik|tanımlayıcı|anahtar|(sys(tem)?|sw|hw|software|user|customer|sistem|yazılım|donanım|kullanıcı)?\s*(req(uirement)?s?|srs|sss|gereksinim|ister|isterin|madde|kural|item|spec)\.?[ _-]*(id|identifier|no|nr|number|num|#|code|key|ref|numaras[ıi]|no'su|kodu|kimliği))\.?$"
);
pattern!(
    H_NUMBER,
    r"^(no|nr|num|number|#|numara(s[ıi])?|ref(erence)?( ?(no|id))?|req|s[ıi]ra( ?no)?|s\. ?no|code|kod|key)\.?$"
);
pattern!(
    H_TYPE,
    r"^((object|artifact|item|req(uirement)?|gereksinim|ister|öge|öğe|kay[ıi]t)\.? )?(type|kind|class|classification|tür[üu]?|tip[i]?|s[ıi]n[ıi]f[ıi]?)$"
);
pattern!(
    H_STATUS,
    r"^((object|artifact|item|req(uirement)?|gereksinim|ister)\.? )?(status|state|durum[u]?)$"
);
pattern!(
    H_SECTION,
    r"^(section|chapter|category|feature|area|module|function|group|bölüm|bolum|kategori|modül|modul|fonksiyon|grup|konu)$"
);
pattern!(
    H_TITLE,
    r"^((object|artifact|req(uirement)?|gereksinim|ister)\.? )?(heading|title|name|summary|short text|ba[sş]l[ıi]k|ba[sş]l[ıi][gğ][ıi]|ad[ıi]?|özet)$"
);
pattern!(
    H_NOT_TEXT,
    r"(verif|valid|test|method|yöntem|rationale|gerekçe|priority|öncelik|source|kaynak|comment|remark|yorum|note|parent|trace|izlen|owner|sorumlu|allocat|link|risk|critical|kritik|history|geçmiş|change|değişiklik|count|say[ıi]s[ıi])"
);
pattern!(
    H_TEXT_SURE,
    r"(requirement|gereksinim|ister(ler)?$|^ister|shall|object text|statement|primary text)"
);
pattern!(
    H_TEXT,
    r"(description|text|definition|content|specification|detail|aç[ıi]klama|tan[ıi]m|metin|metn|içerik|detay)"
);
pattern!(
    H_OTHER,
    r"^(rev(ision)?\.?( no)?|version|issue|sürüm|revizyon( no)?|date|tarih|author|prepared by|approved by|changed by|haz[ıi]rlayan|yazan|onay(layan)?|abbreviation|acronym|term|k[ıi]saltma|terim|meaning|anlam[ıi]?)$"
);
pattern!(
    INFO,
    r"^(info|information|informational|informative|note|comment|remark|definition|description|text|prose|rationale|example|figure|table|bilgi|bilgilendirme|not|aç[ıi]klama|tan[ıi]m|metin|[sş]ekil|tablo|gerekçe|örnek)$"
);
pattern!(
    HEADS,
    r"^(heading|header|title|section|chapter|folder|ba[sş]l[ıi]k|bölüm|klasör)$"
);
pattern!(
    DELETED,
    r"^(deleted|removed|obsolete|rejected|withdrawn|cancell?ed|not applicable|n/a|silindi|silinmi[sş]|iptal|iptal edildi|geçersiz|kald[ıi]r[ıi]ld[ıi]|reddedildi)$"
);

/// Lower case with the Turkish İ as i, without marks at the end.
fn plain(cell: &str) -> String {
    let t = squash(cell).replace('İ', "i").to_lowercase();
    t.trim_end_matches([':', '*', ' ']).to_string()
}

fn column(cell: &str) -> Option<Col> {
    let t = plain(cell);
    if t.is_empty() || t.chars().count() > 50 {
        return None;
    }
    Some(if H_ID.is_match(&t) {
        Col::Id { sure: true }
    } else if H_NUMBER.is_match(&t) {
        Col::Id { sure: false }
    } else if H_TYPE.is_match(&t) {
        Col::Type
    } else if H_STATUS.is_match(&t) {
        Col::Status
    } else if H_SECTION.is_match(&t) {
        Col::Section
    } else if H_TITLE.is_match(&t) {
        Col::Title
    } else if H_OTHER.is_match(&t) {
        Col::Other
    } else if asks(&t) || H_NOT_TEXT.is_match(&t) {
        return None;
    } else if H_TEXT_SURE.is_match(&t) {
        Col::Text { sure: true }
    } else if H_TEXT.is_match(&t) {
        Col::Text { sure: false }
    } else {
        return None;
    })
}

type Rows = [Vec<String>];

/// How sure it is that a table lists requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Sure {
    /// A list of revisions or abbreviations
    Not,
    /// It has a text column, no more
    Maybe,
    Yes,
}

struct Head {
    row: usize,
    cols: Vec<Option<Col>>,
    sure: Sure,
}

pub(super) fn is_head(cells: &[String]) -> bool {
    let cols: Vec<Col> = cells.iter().filter_map(|c| column(c)).collect();
    cols.iter().any(|c| matches!(c, Col::Id { .. }))
        && cols.iter().any(|c| matches!(c, Col::Text { .. }))
}

pub(super) fn is_id_head(cell: &str) -> bool {
    matches!(column(cell), Some(Col::Id { .. }))
}

fn has(cols: &[Option<Col>], f: impl Fn(Col) -> bool) -> bool {
    cols.iter().flatten().any(|c| f(*c))
}

/// The header: the first row that names an id and a text column, else the first that names the
/// requirement, else the first with a text column.
fn head_of(rows: &Rows) -> Option<Head> {
    let mut best: Option<(u8, Head)> = None;
    for (row, cells) in rows.iter().take(40).enumerate() {
        let filled = cells.iter().filter(|c| !c.is_empty()).count();
        let cols: Vec<Option<Col>> = cells.iter().map(|c| column(c)).collect();
        let text = has(&cols, |c| matches!(c, Col::Text { .. }));
        let text_sure = has(&cols, |c| c == Col::Text { sure: true });
        let id = has(&cols, |c| matches!(c, Col::Id { .. }));
        let id_sure = has(&cols, |c| c == Col::Id { sure: true });
        let title = has(&cols, |c| c == Col::Title);
        let others = cols.iter().flatten().filter(|c| **c == Col::Other).count();
        // one cell alone is a title of the document, unless the table has one column
        let one = filled == 1
            && rows
                .iter()
                .all(|r| r.iter().filter(|c| !c.is_empty()).count() < 2);
        if !(text || (id_sure && title)) || (filled < 2 && !(one && text_sure)) {
            continue;
        }
        let (rank, sure) = match () {
            () if id_sure || (id && text_sure) => (4, Sure::Yes),
            () if text_sure => (3, Sure::Yes),
            () if others > 0 => (1, Sure::Not),
            () => (2, Sure::Maybe),
        };
        if best.as_ref().is_none_or(|b| rank > b.0) {
            best = Some((rank, Head { row, cols, sure }));
        }
    }
    best.map(|b| b.1)
}

fn at(r: &[String], c: Option<usize>) -> &str {
    c.and_then(|c| r.get(c)).map_or("", |t| t.trim())
}

fn joined(r: &[String]) -> String {
    let cells: Vec<&str> = r
        .iter()
        .map(String::as_str)
        .filter(|c| !c.is_empty())
        .collect();
    cells.join(" ")
}

/// The rows below the header. `every`: a row counts also when it asks for nothing.
fn below(rows: &Rows, head: &Head, every: bool) -> Vec<Block> {
    let mut out: Vec<Block> = rows[..head.row]
        .iter()
        .map(|r| Block::Left(joined(r), Why::OtherTable))
        .collect();
    let data = &rows[head.row + 1..];
    let find = |f: &dyn Fn(Col) -> bool| head.cols.iter().position(|c| c.is_some_and(f));
    // of several text columns the one whose texts ask for something, else the longest
    let text_col = (0..head.cols.len())
        .filter(|c| matches!(head.cols[*c], Some(Col::Text { .. })))
        .max_by_key(|c| {
            let cells = data.iter().map(|r| at(r, Some(*c)));
            let asked = cells.clone().filter(|t| asks(t)).count();
            (asked, cells.map(|t| t.chars().count()).sum::<usize>())
        });
    let title_col = find(&|c| c == Col::Title);
    let id_col = find(&|c| c == Col::Id { sure: true }).or(find(&|c| matches!(c, Col::Id { .. })));
    let (sec_col, type_col) = (find(&|c| c == Col::Section), find(&|c| c == Col::Type));
    let status_col = find(&|c| c == Col::Status);
    // "Object heading" next to "Object text": the title of a part, not of a requirement
    let parts = title_col.is_some_and(|c| {
        let h = plain(&rows[head.row][c]);
        h.contains("heading") || h.contains("başlı")
    });
    for r in data {
        let filled = r.iter().filter(|c| !c.is_empty()).count();
        if filled == 0 || r == &rows[head.row] {
            continue;
        }
        let (mut text, title) = (at(r, text_col).to_string(), at(r, title_col));
        let (kind, status) = (plain(at(r, type_col)), plain(at(r, status_col)));
        let mut id = Some(at(r, id_col).to_string()).filter(|t| !t.is_empty());
        // a row across the whole table: the title of the rows below it
        let across = filled == 1 && head.cols.iter().flatten().count() > 1;
        if HEADS.is_match(&kind) || (across && !asks(&joined(r)) && id_of(&joined(r)).is_none()) {
            let words: Vec<&str> = [title, &text]
                .into_iter()
                .filter(|t| !t.is_empty())
                .collect();
            let name = if words.is_empty() {
                joined(r)
            } else {
                words.join(" ")
            };
            out.push(Block::Heading(name));
            continue;
        }
        if text.is_empty() && !title.is_empty() {
            if parts {
                out.push(Block::Heading(title.to_string()));
                continue;
            }
            text = title.to_string();
        } else if !title.is_empty() && !parts && !asks(&text) && !text.is_empty() {
            text = format!("{title}: {text}");
        }
        if text.is_empty() {
            out.push(Block::Left(joined(r), Why::Short));
            continue;
        }
        let named = |t: &str| match &id {
            Some(i) => format!("{i} {t}"),
            None => t.to_string(),
        };
        if DELETED.is_match(&status) || DELETED.is_match(&plain(&text)) {
            out.push(Block::Left(named(&text), Why::Deleted));
            continue;
        }
        if INFO.is_match(&kind) {
            out.push(Block::Left(named(&text), Why::Info));
            continue;
        }
        // the id may stand in front of the text
        if id.is_none() {
            if let Some((i, body)) = id_of(&text).filter(|(_, b)| !b.is_empty()) {
                (id, text) = (Some(i), body.to_string());
            }
        }
        if !every && !asks(&text) {
            out.push(Block::Left(joined(r), Why::NoWord));
            continue;
        }
        if id.is_none() && !asks(&text) && text.chars().count() < 12 {
            out.push(Block::Left(text, Why::Short));
            continue;
        }
        out.push(Block::Row {
            id: id.map(|i| squash(&i)),
            section: Some(at(r, sec_col).to_string()).filter(|t| !t.is_empty()),
            text,
        });
    }
    out
}

/// A record per requirement, with the names of the fields in the first column.
fn cards(rows: &Rows) -> Option<Vec<Block>> {
    let label = |r: &Vec<String>| r.first().and_then(|c| column(c));
    let is_id = |c: Option<Col>| matches!(c, Some(Col::Id { .. }));
    let ids = rows.iter().filter(|r| is_id(label(r))).count();
    let text = |r: &&Vec<String>| matches!(label(r), Some(Col::Text { .. }));
    if ids == 0 || rows.iter().filter(text).count() < ids || !(1..=6).contains(&(rows.len() / ids))
    {
        return None;
    }
    let mut out = vec![];
    // id, title, text, type and status
    let mut card: [String; 5] = Default::default();
    let done = |card: &mut [String; 5], out: &mut Vec<Block>| {
        let [id, title, text, kind, status] = std::mem::take(card);
        if id.is_empty() && text.is_empty() {
            return;
        }
        let text = match (title.is_empty(), text.is_empty()) {
            (false, true) => title,
            (false, false) if !asks(&text) => format!("{title}: {text}"),
            _ => text,
        };
        out.push(if DELETED.is_match(&plain(&status)) {
            Block::Left(format!("{id} {text}"), Why::Deleted)
        } else if INFO.is_match(&plain(&kind)) || HEADS.is_match(&plain(&kind)) {
            Block::Left(format!("{id} {text}"), Why::Info)
        } else {
            let id = Some(id).filter(|i| !i.is_empty());
            Block::Row {
                id,
                section: None,
                text,
            }
        });
    };
    for r in rows {
        // "ID | SRS-1 | Priority | High": the other pairs of the line say nothing about the text
        let value = r
            .iter()
            .skip(1)
            .find(|c| !c.is_empty())
            .cloned()
            .unwrap_or_default();
        let place = match label(r) {
            Some(Col::Id { .. }) => {
                done(&mut card, &mut out);
                0
            }
            Some(Col::Title) => 1,
            Some(Col::Text { .. }) => 2,
            Some(Col::Type) => 3,
            Some(Col::Status) => 4,
            _ => continue,
        };
        if card[place].is_empty() {
            card[place] = value;
        } else if place == 2 {
            card[place] = format!("{} {value}", card[place]);
        }
    }
    done(&mut card, &mut out);
    Some(out)
}

/// Whether a column is about something else than what is required: how it is verified, why, by
/// whom. "Test requirement" can be either.
fn beside(cell: &str) -> bool {
    let t = plain(cell);
    H_NOT_TEXT.is_match(&t) && !H_TEXT_SURE.is_match(&t)
}

/// The columns that can hold the requirements, by the header.
fn open_cols(rows: &Rows, head: Option<&Head>) -> Vec<bool> {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let named = |c: usize| head.and_then(|h| rows[h.row].get(c));
    (0..width)
        .map(|c| !named(c).is_some_and(|h| beside(h)))
        .collect()
}

/// Whether a row names columns: its cells ask for nothing, also not "Shall statement".
fn names_columns(r: &[String]) -> bool {
    r.iter().filter(|c| column(c).is_some()).count() >= 2
}

/// The rows that ask for something in one of the columns `cols`.
fn asking(rows: &Rows, cols: &[bool]) -> usize {
    let wants = |r: &&Vec<String>| {
        !names_columns(r) && (0..cols.len()).any(|c| cols[c] && asks(at(r, Some(c))))
    };
    rows.iter().filter(wants).count()
}

/// Read by the words alone, whatever the header says: every row that asks for something is a
/// requirement. The text is in the column that asks most often, `cols` says which can be it.
fn by_words(rows: &Rows, cols: &[bool]) -> Vec<Block> {
    let asked = |c: usize| rows.iter().filter(|r| asks(at(r, Some(c)))).count();
    let main = (0..cols.len()).filter(|c| cols[*c]);
    let Some(main) = main.max_by_key(|c| (asked(*c), std::cmp::Reverse(*c))) else {
        return left(rows);
    };
    let text_of = |r: &Vec<String>| {
        let others = (0..cols.len()).filter(|c| cols[*c]);
        let mut all = std::iter::once(main).chain(others);
        all.find(|c| !names_columns(r) && asks(at(r, Some(*c))))
    };
    let Some(first) = rows.iter().position(|r| text_of(r).is_some()) else {
        return left(rows);
    };
    // the nearest row above that names a column
    let head = |f: &dyn Fn(Col) -> bool| {
        let named = |r: &Vec<String>| r.iter().position(|c| column(c).is_some_and(f));
        rows[..first].iter().rev().find_map(named)
    };
    let is_id = |t: &str| id_of(t).is_some_and(|(_, body)| body.is_empty());
    let ids = |c: &usize| rows.iter().filter(|r| is_id(at(r, Some(*c)))).count();
    let most = (0..cols.len()).max_by_key(|c| (ids(c), std::cmp::Reverse(*c)));
    let id_col = most
        .filter(|c| ids(c) > 0)
        .or_else(|| head(&|c| c == Col::Id { sure: true }))
        .or_else(|| head(&|c| matches!(c, Col::Id { .. })));
    let sec_col = head(&|c| c == Col::Section);
    let above = rows[..first].iter().filter(|r| !names_columns(r));
    let mut out: Vec<Block> = above
        .map(|r| Block::Left(joined(r), Why::OtherTable))
        .collect();
    for r in rows[first..].iter().filter(|r| !names_columns(r)) {
        let Some(c) = text_of(r) else {
            let one = r.iter().filter(|c| !c.is_empty()).count() == 1;
            out.push(match one && id_of(&joined(r)).is_none() {
                true => Block::Heading(joined(r)),
                false => Block::Left(joined(r), Why::NoWord),
            });
            continue;
        };
        let mut text = at(r, Some(c)).to_string();
        // "The door | shall open within 2 s"
        if GOES_ON.is_match(&text) && c > 0 && id_col != Some(c - 1) {
            text = format!("{} {text}", at(r, Some(c - 1))).trim().to_string();
        }
        let mut id = Some(at(r, id_col.filter(|i| *i != c)).to_string()).filter(|t| !t.is_empty());
        if id.is_none() {
            if let Some((i, body)) = id_of(&text).filter(|(_, b)| !b.is_empty()) {
                (id, text) = (Some(i), body.to_string());
            }
        }
        out.push(Block::Row {
            id: id.map(|i| squash(&i)),
            section: Some(at(r, sec_col).to_string()).filter(|t| !t.is_empty()),
            text,
        });
    }
    out
}

/// Whether the blocks have what the rows ask for. A header can be misleading: "No, Description,
/// Version" is a list of revisions or of requirements, and a legend can stand above the table.
fn misread(rows: &Rows, cols: &[bool], blocks: &[Block], sure: Sure) -> bool {
    let asked = asking(rows, cols);
    let count = |f: &dyn Fn(&Block) -> bool| blocks.iter().filter(|b| f(b)).count();
    let taken = count(&|b| match b {
        Block::Row { text, .. } | Block::Para(text) | Block::Heading(text) => asks(text),
        _ => false,
    });
    // the table itself says that these are none
    let said = count(&|b| matches!(b, Block::Left(t, Why::Info | Why::Deleted) if asks(t)));
    match sure {
        Sure::Not => asked >= 3 && asked * 2 >= rows.len(),
        _ if taken == 0 => asked >= 3,
        _ => asked >= 3 && (taken + said) * 2 < asked,
    }
}

/// A table whose header says nothing: the rows that ask for something. `every`: all of them.
fn loose(rows: &Rows, every: bool) -> Vec<Block> {
    let mut out = vec![];
    for r in rows {
        let cells: Vec<&String> = r.iter().filter(|c| !c.is_empty()).collect();
        let id = cells
            .iter()
            .position(|c| id_of(c).is_some_and(|(_, body)| body.is_empty()));
        let others = cells.iter().enumerate().filter(|(i, _)| Some(*i) != id);
        let texts: Vec<&String> = others.map(|(_, c)| *c).collect();
        let asked = texts.iter().position(|c| asks(c));
        let longest = (0..texts.len()).max_by_key(|i| texts[*i].chars().count());
        let Some(best) = asked.or(longest) else {
            out.push(Block::Left(joined(r), Why::OtherTable));
            continue;
        };
        let mut text = texts[best].clone();
        // "The door | shall open within 2 s"
        let part = GOES_ON.is_match(&text) || text.chars().next().is_some_and(char::is_lowercase);
        if part && best > 0 {
            text = format!("{} {text}", texts[best - 1]);
        }
        if let Some(i) = id {
            let id = id_of(cells[i]).map(|x| x.0);
            out.push(Block::Row {
                id,
                section: None,
                text,
            });
        } else if asked.is_some() {
            out.push(Block::Para(text));
        } else if every && text.chars().count() >= 12 {
            out.push(Block::Row {
                id: None,
                section: None,
                text,
            });
        } else {
            out.push(Block::Para(joined(r)));
        }
    }
    out
}

fn filled(rows: &Rows) -> Vec<Vec<String>> {
    let some = |r: &&Vec<String>| r.iter().any(|c| !c.is_empty());
    rows.iter().filter(some).cloned().collect()
}

fn left(rows: &Rows) -> Vec<Block> {
    rows.iter()
        .map(|r| Block::Left(joined(r), Why::OtherTable))
        .collect()
}

/// A table in a page. Its rows are requirements when the header says so, else those that ask for
/// something.
pub fn table_blocks(rows: &[Vec<String>]) -> Vec<Block> {
    let rows = filled(rows);
    let (cards, head) = (cards(&rows), head_of(&rows));
    let cols = open_cols(&rows, head.as_ref());
    let sure = head.as_ref().map_or(Sure::Maybe, |h| h.sure);
    let mut out = match (cards, head) {
        (Some(c), _) => c,
        (None, Some(h)) if h.sure == Sure::Not => left(&rows),
        (None, Some(h)) => below(&rows, &h, h.sure == Sure::Yes),
        (None, None) => loose(&rows, false),
    };
    if misread(&rows, &cols, &out, sure) {
        out = by_words(&rows, &cols);
    }
    // "1, 2, 3" starts again in the next table: no id
    for b in &mut out {
        if let Block::Row { id, .. } = b {
            if id
                .as_ref()
                .is_some_and(|i| i.chars().all(|c| c.is_ascii_digit()))
            {
                *id = None;
            }
        }
    }
    out
}

/// The sheets of a workbook (name and rows): a requirement per row. When one of them is clearly
/// the list of requirements, the others count only where they ask for something.
pub(super) fn sheets(all: Vec<(String, Vec<Vec<String>>)>) -> Vec<Block> {
    let read: Vec<_> = all
        .into_iter()
        .map(|(name, rows)| {
            let rows = filled(&rows);
            let (cards, head) = (cards(&rows), head_of(&rows));
            (name, rows, cards, head)
        })
        .collect();
    let clear = read
        .iter()
        .any(|(_, _, c, h)| c.is_some() || h.as_ref().is_some_and(|h| h.sure == Sure::Yes));
    let title = |name: &str| {
        Block::Heading(if named(name) {
            name.into()
        } else {
            String::new()
        })
    };
    let mut out = vec![];
    // the sheets as they are, for when nothing is found
    let mut whole: Vec<(String, Vec<Vec<String>>)> = vec![];
    for (name, rows, cards, head) in read {
        if rows.is_empty() {
            continue;
        }
        out.push(title(&name));
        let cols = open_cols(&rows, head.as_ref());
        let sure = head.as_ref().map_or(Sure::Maybe, |h| h.sure);
        let blocks = match (cards, head) {
            (Some(c), _) => c,
            (None, Some(h)) if h.sure == Sure::Not => left(&rows),
            (None, Some(h)) => below(&rows, &h, h.sure == Sure::Yes || !clear),
            (None, None) if clear => {
                let asked = |r: &Vec<String>| r.iter().any(|c| asks(c));
                let of = |r: &Vec<String>| match asked(r) {
                    true => loose(std::slice::from_ref(r), false),
                    false => left(std::slice::from_ref(r)),
                };
                rows.iter().flat_map(of).collect()
            }
            (None, None) => loose(&rows, true),
        };
        out.extend(match misread(&rows, &cols, &blocks, sure) {
            true => by_words(&rows, &cols),
            false => blocks,
        });
        whole.push((name, rows));
    }
    // no sheet has a requirement: every row that asks for something is one, unless it is a single
    // one in a list of something else
    let any = |rows: &Rows| vec![true; rows.iter().map(Vec::len).max().unwrap_or(0)];
    let asked: usize = whole.iter().map(|(_, r)| asking(r, &any(r))).sum();
    let lines: usize = whole.iter().map(|(_, r)| r.len()).sum();
    if most_ask(asked, lines) && super::requirements(&out).reqs.is_empty() {
        out.clear();
        for (name, rows) in whole {
            out.push(title(&name));
            out.extend(by_words(&rows, &any(&rows)));
        }
    }
    out
}

/// Whether so many texts ask for something that they are requirements after all.
pub(super) fn most_ask(asked: usize, of: usize) -> bool {
    asked >= 3 || (asked == 2 && of <= 4)
}

/// Sheet names other than the default ones are worth showing as the section.
fn named(name: &str) -> bool {
    let n = plain(name);
    let default = [
        "sheet",
        "sayfa",
        "tablo",
        "table",
        "requirements",
        "gereksinimler",
    ];
    !n.is_empty() && !default.iter().any(|d| n.starts_with(d))
}

/// The rows of a CSV file. The separator is the one its first lines use most.
pub(super) fn csv(text: &str) -> Vec<Vec<String>> {
    let first: Vec<&str> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(5)
        .collect();
    let (said, text) = match first.first().and_then(|l| l.trim().strip_prefix("sep=")) {
        Some(s) => (s.chars().next(), text.split_once('\n').map_or("", |x| x.1)),
        None => (None, text),
    };
    let used = |c: char| first.iter().map(|l| l.matches(c).count()).sum::<usize>();
    let by = said.unwrap_or_else(|| {
        let mut all = [',', '\t', ';'];
        all.sort_by_key(|c| used(*c));
        all[2]
    });
    let (mut rows, mut row, mut cell, mut quoted) = (vec![], vec![], String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if cell.trim().is_empty() => (quoted, cell) = (true, String::new()),
            _ if quoted => cell.push(c),
            '\n' => {
                row.push(squash(&std::mem::take(&mut cell)));
                rows.push(std::mem::take(&mut row));
            }
            _ if c == by => row.push(squash(&std::mem::take(&mut cell))),
            _ => cell.push(c),
        }
    }
    row.push(squash(&cell));
    rows.push(row);
    rows
}
