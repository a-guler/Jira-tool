//! Files with the name of a spreadsheet that are none. Jira's "Excel (HTML)" export is a web page,
//! older tools write the XML of Excel 2003, others plain text with separators; Excel opens them all.
use quick_xml::events::Event;
use quick_xml::Reader;

use super::{decoded, squash, table, word::attr, Block, Sheets};

/// The sheets of such a file; `None` when it is a real spreadsheet or nothing known.
pub(super) fn sheets(bytes: &[u8]) -> Option<Sheets> {
    let marked = encoding_rs::Encoding::for_bom(bytes).is_some();
    let start = &bytes[..bytes.len().min(4096)];
    if bytes.starts_with(b"PK") || !marked && start.contains(&0) {
        return None;
    }
    let text = decoded(bytes);
    let text = text.trim_start();
    let found = if !text.starts_with('<') {
        let rows = table::csv(text);
        vec![(String::new(), rows)]
    } else if text.contains("urn:schemas-microsoft-com:office:spreadsheet")
        && (text.contains("<Workbook") || text.contains(":Workbook"))
    {
        excel_2003(text)
    } else {
        web_page(text)
    };
    // one column is a text, not a table
    let table = |(_, rows): &(String, Vec<Vec<String>>)| rows.iter().any(|r| r.len() > 1);
    found.iter().any(table).then_some(found)
}

/// The tables of a page, each with the heading above it.
fn web_page(text: &str) -> Sheets {
    let (mut out, mut heading) = (vec![], String::new());
    for b in crate::confluence::html_outline(text) {
        match b {
            Block::Level(n, t) if n > 0 => heading = t,
            Block::Table { rows, .. } => out.push((std::mem::take(&mut heading), rows)),
            _ => {}
        }
    }
    out
}

fn excel_2003(xml: &str) -> Sheets {
    let mut reader = Reader::from_str(xml);
    let (mut out, mut in_cell): (Sheets, bool) = (vec![], false);
    // what was read up to a mistake in the file is used
    while let Ok(event) = reader.read_event() {
        let empty = matches!(event, Event::Empty(_));
        match event {
            Event::Eof => break,
            Event::Start(e) | Event::Empty(e) => {
                let rows = out.last_mut().map(|(_, rows)| rows);
                match (e.local_name().as_ref(), rows) {
                    ("Worksheet", _) => out.push((attr(&e, "Name").unwrap_or_default(), vec![])),
                    ("Row", Some(rows)) => rows.push(vec![]),
                    ("Cell", Some(rows)) => {
                        let Some(row) = rows.last_mut() else { continue };
                        // cells without content are left out, the next one tells its column
                        let number = |n| attr(&e, n).and_then(|v| v.parse::<usize>().ok());
                        let at = number("Index").unwrap_or(0).min(1000);
                        row.resize(row.len().max(at.saturating_sub(1)), String::new());
                        row.push(String::new());
                        let across = number("MergeAcross").unwrap_or(0).min(1000);
                        if empty {
                            row.resize(row.len() + across, String::new());
                        }
                        in_cell = !empty;
                    }
                    // the note at a cell is not its text
                    ("Comment", _) if !empty && reader.read_to_end(e.name()).is_err() => break,
                    _ => {}
                }
            }
            Event::End(e) if e.local_name().as_ref() == "Cell" => in_cell = false,
            Event::Text(t) if in_cell => add(&mut out, &t.xml10_content()),
            Event::CData(t) if in_cell => add(&mut out, &t),
            Event::GeneralRef(r) if in_cell => {
                let name: &str = r.as_ref();
                let coded = format!("&{name};");
                add(&mut out, &html_escape::decode_html_entities(&coded));
            }
            _ => {}
        }
    }
    for cell in out.iter_mut().flat_map(|(_, rows)| rows).flatten() {
        *cell = squash(cell);
    }
    out
}

fn add(out: &mut Sheets, t: &str) {
    let row = out.last_mut().and_then(|(_, rows)| rows.last_mut());
    if let Some(cell) = row.and_then(|r| r.last_mut()) {
        cell.push_str(t);
    }
}
