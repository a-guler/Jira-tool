//! The page as a Word document: a small zip with the XML that Word reads, so that it can be
//! edited before it is sent.
use std::fmt::Write as _;
use std::io::{Cursor, Write as _};

use anyhow::Result;

use super::pdf::{columns, fitted};
use super::{Cell, Figure, Page, Section, Tone, FIGURES_IN_A_ROW};
use crate::signoff::Lang;

/// A twentieth of a point, the unit of Word.
const TWIP: f32 = 20.0;
const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const LINE: &str = "D6DBE3";

fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("{r:02X}{g:02X}{b:02X}")
}

/// Text for XML, without the characters it does not allow.
fn safe(text: &str) -> String {
    let ok = |c: &char| !c.is_control() && !matches!(c, '\u{fffe}' | '\u{ffff}');
    let text: String = text.chars().filter(ok).collect();
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('>', "&gt;").replace('"', "&quot;")
}

/// `half`: the size in half points.
fn run(text: &str, half: u32, bold: bool, tone: Tone) -> String {
    let b = if bold { "<w:b/>" } else { "" };
    let color = hex(tone.rgb());
    format!(
        "<w:r><w:rPr>{b}<w:color w:val=\"{color}\"/><w:sz w:val=\"{half}\"/><w:szCs w:val=\"{half}\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r>",
        safe(text)
    )
}

/// A paragraph with the space before and after it, in twips; `more`: other properties.
fn para(runs: &str, before: u32, after: u32, more: &str) -> String {
    format!("<w:p><w:pPr>{more}<w:spacing w:before=\"{before}\" w:after=\"{after}\"/></w:pPr>{runs}</w:p>")
}

/// A cell of a table: its width in twips, what is around it and in it.
fn cell(wide: f32, more: &str, inner: &str) -> String {
    format!(
        "<w:tc><w:tcPr><w:tcW w:w=\"{:.0}\" w:type=\"dxa\"/>{more}</w:tcPr>{inner}</w:tc>",
        wide * TWIP
    )
}

fn table(widths: &[f32], margins: (u32, u32), rows: &str) -> String {
    let (across, down) = margins;
    let all: f32 = widths.iter().sum();
    let mut out = format!(
        "<w:tbl><w:tblPr><w:tblW w:w=\"{:.0}\" w:type=\"dxa\"/><w:tblInd w:w=\"0\" w:type=\"dxa\"/><w:tblLayout w:type=\"fixed\"/><w:tblCellMar><w:top w:w=\"{down}\" w:type=\"dxa\"/><w:left w:w=\"{across}\" w:type=\"dxa\"/><w:bottom w:w=\"{down}\" w:type=\"dxa\"/><w:right w:w=\"{across}\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>",
        all * TWIP
    );
    for w in widths {
        let _ = write!(out, "<w:gridCol w:w=\"{:.0}\"/>", w * TWIP);
    }
    let _ = write!(out, "</w:tblGrid>{rows}</w:tbl>");
    out
}

fn border(side: &str, size: u32, color: &str) -> String {
    format!("<w:{side} w:val=\"single\" w:sz=\"{size}\" w:space=\"0\" w:color=\"{color}\"/>")
}

fn verdict(p: &Page, wide: f32) -> String {
    let tone = hex(p.tone.rgb());
    let more = format!(
        "<w:tcBorders>{}</w:tcBorders><w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{}\"/>",
        border("left", 24, &tone),
        hex(p.tone.soft())
    );
    let inner = para(&run(&p.verdict, 26, true, p.tone), 60, 20, "<w:keepNext/>")
        + &para(&run(&p.why, 19, false, Tone::Plain), 0, 60, "");
    let row = format!("<w:tr>{}</w:tr>", cell(wide, &more, &inner));
    table(&[wide], (200, 0), &row)
}

fn figures(all: &[Figure], wide: f32) -> String {
    let each = wide / FIGURES_IN_A_ROW as f32;
    let around: String = ["top", "left", "bottom", "right"]
        .iter()
        .map(|s| border(s, 4, LINE))
        .collect();
    let around = format!("<w:tcBorders>{around}</w:tcBorders>");
    let one = |f: Option<&Figure>| match f {
        None => cell(each, "", &para("", 0, 0, "")),
        Some(f) => {
            let mut value = run(&f.value, 30, true, f.tone);
            if !f.note.is_empty() {
                value += &run(&format!("  {}", f.note), 16, false, f.tone);
            }
            let label = run(&f.label, 16, false, Tone::Muted);
            let inner = para(&value, 20, 0, "") + &para(&label, 0, 30, "");
            cell(each, &around, &inner)
        }
    };
    let rows: String = all
        .chunks(FIGURES_IN_A_ROW)
        .map(|row| {
            let cells: String = (0..FIGURES_IN_A_ROW).map(|i| one(row.get(i))).collect();
            format!("<w:tr><w:trPr><w:cantSplit/></w:trPr>{cells}</w:tr>")
        })
        .collect();
    table(&[each; FIGURES_IN_A_ROW], (120, 0), &rows)
}

fn section(s: &Section) -> String {
    let heading = run(&s.title, 22, true, Tone::Plain);
    let style = "<w:pStyle w:val=\"Heading2\"/><w:keepNext/>";
    let mut out = para(&heading, 180, 60, style);
    let wide = columns(s);
    let under = |size: u32| {
        format!(
            "<w:tcBorders>{}</w:tcBorders>",
            border("bottom", size, LINE)
        )
    };
    if !s.rows.is_empty() {
        let head = s.heads.iter().zip(&wide).map(|(h, w)| {
            let text = run(h, 16, false, Tone::Muted);
            cell(*w, &under(6), &para(&text, 0, 20, "<w:keepNext/>"))
        });
        let head: String = head.collect();
        let mut rows = format!("<w:tr><w:trPr><w:cantSplit/><w:tblHeader/></w:trPr>{head}</w:tr>");
        for r in &s.rows {
            let of = |(c, w): (&Cell, &f32)| {
                let text = run(&c.text, 17, false, c.tone);
                cell(*w, &under(4), &para(&text, 24, 24, ""))
            };
            let cells: String = r.iter().zip(&wide).map(of).collect();
            let _ = write!(rows, "<w:tr><w:trPr><w:cantSplit/></w:trPr>{cells}</w:tr>");
        }
        out += &table(&wide, (100, 0), &rows);
    }
    if !s.note.is_empty() {
        out += &para(&run(&s.note, 16, false, Tone::Muted), 40, 0, "");
    }
    out
}

fn body(p: &Page) -> String {
    let wide = super::pdf::INNER;
    // two tables need a paragraph between them
    let gap = "<w:p><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"120\" w:lineRule=\"exact\"/></w:pPr></w:p>";
    let mut out = para(&run(&p.kind, 18, false, Tone::Muted), 0, 0, "");
    out += &para(
        &run(&p.title, 36, true, Tone::Plain),
        0,
        20,
        "<w:pStyle w:val=\"Title\"/>",
    );
    out += &para(&run(&p.line, 18, false, Tone::Muted), 0, 120, "");
    out += &verdict(p, wide);
    out += gap;
    out += &figures(&p.figures, wide);
    for s in &p.sections {
        out += &section(s);
    }
    // the last thing of a document is a paragraph, not a table
    out + gap
}

fn xml(root: String) -> String {
    format!("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n{root}")
}

pub(super) fn write(p: &Page) -> Result<Vec<u8>> {
    let p = fitted(p)?;
    let lang = match p.lang {
        Lang::Tr => "tr-TR",
        Lang::En => "en-US",
    };
    let edge = 800;
    let document = xml(format!(
        "<w:document xmlns:w=\"{NS}\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"><w:body>{}<w:sectPr><w:footerReference w:type=\"default\" r:id=\"rId2\"/><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"{edge}\" w:right=\"{edge}\" w:bottom=\"700\" w:left=\"{edge}\" w:header=\"400\" w:footer=\"400\" w:gutter=\"0\"/></w:sectPr></w:body></w:document>",
        body(&p)
    ));
    let footer = xml(format!(
        "<w:ftr xmlns:w=\"{NS}\">{}</w:ftr>",
        para(&run(&p.foot, 15, false, Tone::Muted), 0, 0, "")
    ));
    let named = |id: &str, name: &str| {
        format!("<w:style w:type=\"paragraph\" w:styleId=\"{id}\"><w:name w:val=\"{name}\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/></w:style>")
    };
    let styles = xml(format!(
        "<w:styles xmlns:w=\"{NS}\"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Calibri\" w:cs=\"Calibri\"/><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/><w:lang w:val=\"{lang}\"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults><w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style>{}{}</w:styles>",
        named("Title", "Title"),
        named("Heading2", "heading 2")
    ));
    // as a document of today, not of an old version of Word
    let settings = xml(format!(
        "<w:settings xmlns:w=\"{NS}\"><w:compat><w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/></w:compat></w:settings>"
    ));
    let core = xml(format!(
        "<cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:title>{}</dc:title><dc:creator>Jira Test Assistant</dc:creator><dc:language>{lang}</dc:language></cp:coreProperties>",
        safe(&format!("{} – {}", p.title, p.kind))
    ));
    let doc = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let rels = |l: &[(&str, &str, &str)]| {
        let each = l.iter().enumerate();
        let each = each.map(|(i, (kind, at, base))| {
            format!(
                "<Relationship Id=\"rId{}\" Type=\"{base}/{kind}\" Target=\"{at}\"/>",
                i + 1
            )
        });
        xml(format!(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">{}</Relationships>",
            each.collect::<String>()
        ))
    };
    let kind = |part: &str, name: &str| {
        format!("<Override PartName=\"{part}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.{name}+xml\"/>")
    };
    let types = xml(format!(
        "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/>{}{}{}{}<Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/></Types>",
        kind("/word/document.xml", "document.main"),
        kind("/word/styles.xml", "styles"),
        kind("/word/footer1.xml", "footer"),
        kind("/word/settings.xml", "settings")
    ));
    let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
    let meta = "http://schemas.openxmlformats.org/package/2006/relationships/metadata";
    for (name, text) in [
        ("[Content_Types].xml", types),
        (
            "_rels/.rels",
            rels(&[
                ("officeDocument", "word/document.xml", doc),
                ("core-properties", "docProps/core.xml", meta),
            ]),
        ),
        ("word/document.xml", document),
        ("word/styles.xml", styles),
        ("word/footer1.xml", footer),
        ("word/settings.xml", settings),
        (
            "word/_rels/document.xml.rels",
            rels(&[
                ("styles", "styles.xml", doc),
                ("footer", "footer1.xml", doc),
                ("settings", "settings.xml", doc),
            ]),
        ),
        ("docProps/core.xml", core),
    ] {
        z.start_file(name, zip::write::SimpleFileOptions::default())?;
        z.write_all(text.as_bytes())?;
    }
    Ok(z.finish()?.into_inner())
}
