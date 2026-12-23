use std::io::Write;

use super::*;

fn read(name: &str, bytes: &[u8]) -> Reading {
    requirements(&extract(name, bytes).unwrap())
}
fn text(t: &str) -> Reading {
    read("a.txt", t.as_bytes())
}
/// "id | section | text"
fn rows(r: &Reading) -> Vec<String> {
    let one = |r: &Req| format!("{} | {} | {}", r.id, r.section, r.text);
    r.reqs.iter().map(one).collect()
}
fn whys(r: &Reading) -> Vec<(Why, &str)> {
    r.left.iter().map(|l| (l.why, l.text.as_str())).collect()
}

fn zipped(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
    for (name, body) in parts {
        z.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(body.as_bytes()).unwrap();
    }
    z.finish().unwrap().into_inner()
}
fn docx(body: &str) -> Vec<u8> {
    let styles = r#"<w:styles><w:style w:styleId="Balk1"><w:name w:val="heading 1"/></w:style>
        <w:style w:styleId="Mine"><w:name w:val="My chapter"/><w:basedOn w:val="Balk1"/></w:style>
        <w:style w:styleId="T1"><w:name w:val="toc 1"/></w:style>
        <w:style w:styleId="Dot"><w:name w:val="List Bullet"/><w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr></w:style></w:styles>"#;
    let lists = r#"<w:numbering>
        <w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/></w:lvl></w:abstractNum>
        <w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="7"/><w:numFmt w:val="decimalZero"/><w:lvlText w:val="ACU-REQ-%1"/></w:lvl></w:abstractNum>
        <w:abstractNum w:abstractNumId="2"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1"/></w:lvl>
          <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1.%2"/></w:lvl></w:abstractNum>
        <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num><w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num>
        <w:num w:numId="3"><w:abstractNumId w:val="2"/></w:num></w:numbering>"#;
    zipped(&[
        (
            "_rels/.rels",
            r#"<Relationships><Relationship Id="r1" Type="http://x/officeDocument" Target="word/document2.xml"/></Relationships>"#,
        ),
        (
            "word/document2.xml",
            &format!("<w:document><w:body>{body}</w:body></w:document>"),
        ),
        ("word/styles.xml", styles),
        ("word/numbering.xml", lists),
    ])
}
fn p(style: &str, list: &str, t: &str) -> String {
    let list = match list.split_once(':') {
        Some((n, l)) => {
            format!(r#"<w:numPr><w:ilvl w:val="{l}"/><w:numId w:val="{n}"/></w:numPr>"#)
        }
        None => String::new(),
    };
    format!(
        r#"<w:p><w:pPr><w:pStyle w:val="{style}"/>{list}</w:pPr><w:r><w:t xml:space="preserve">{t}</w:t></w:r></w:p>"#
    )
}
fn row(cells: &[&str]) -> String {
    let cell = |c: &&str| format!("<w:tc>{}</w:tc>", p("", "", c));
    format!(
        "<w:tr>{}</w:tr>",
        cells.iter().map(cell).collect::<String>()
    )
}

#[test]
fn ids_are_known_in_the_ways_documents_write_them() {
    let r = text(
        "1 Interfaces\nSRS-010 Password rules\nThe system shall require 12 characters.\n\
         FR1: The user shall export a report.\nFR-2.1 The user shall print a report.\n\
         SYS.REQ.7 The system shall start in 5 seconds.\nREQ 12 The system shall stop on command.\n\
         req-13 The system shall restart on command.\n(UR-4) The user can cancel an export at any time.\n\
         [SRS_AUTH_0012] Every action shall be logged.\n[SRS_DATA_0044] Every action shall be logged.\n\
         LOG-5 Max. 60 dB\nUTF-8 shall be used for all texts.\nISO 27001 shall be applied.\n\
         The value shall be kept for at least\n44 days in the memory.\nThe unit supports 20 users.",
    );
    let ids: Vec<&str> = r.reqs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "SRS-010",
            "FR1",
            "FR-2.1",
            "SYS.REQ.7",
            "REQ 12",
            "req-13",
            "UR-4",
            "SRS_AUTH_0012",
            "SRS_DATA_0044",
            "LOG-5",
            "R-001",
            "R-002",
            "R-003"
        ]
    );
    assert_eq!(
        r.reqs[0].text,
        "Password rules: The system shall require 12 characters."
    );
    assert_eq!(r.reqs[9].text, "Max. 60 dB");
    assert_eq!(
        r.reqs[12].text,
        "The value shall be kept for at least 44 days in the memory."
    );
    assert_eq!(whys(&r), [(Why::NoWord, "The unit supports 20 users.")]);
}

#[test]
fn turkish_requirements_also_in_the_old_code_page() {
    let t = "1 Giriş\nSistem şifreyi 90 günde bir değiştirmelidir.\nOturum 15 dakika sonra kapatılacaktır.\n\
             Parola en az 12 karakter olmak zorundadır.\nSistem 100 kullanıcıyı destekleyecektir.\nİşlem kaydı tutulur.";
    let r = text(t);
    assert_eq!(r.reqs.len(), 4, "{:?}", rows(&r));
    let (old, _, _) = encoding_rs::WINDOWS_1254.encode(t);
    assert_eq!(rows(&read("a.txt", &old)), rows(&r));
    assert_eq!(r.reqs[0].section, "1 Giriş");
}

#[test]
fn a_word_document_with_lists_and_automatic_numbers() {
    let body = [
        p("T1", "", "Security 3"),
        p("Mine", "3:0", "Security"),
        p("", "2:0", "The system shall lock the account."),
        p("", "2:0", "The system shall show the last login."),
        p("", "3:1", "The admin shall unlock an account."),
        p("", "", "The system shall end a session when:"),
        p("Dot", "", "the user logs out"),
        p("Dot", "", "15 minutes pass"),
        r#"<w:p><w:r><w:t>The alarm shall </w:t></w:r><w:del><w:r><w:delText>not </w:delText></w:r></w:del><w:r><w:t>sound at R&amp;D.</w:t></w:r></w:p>"#.into(),
    ]
    .concat();
    let r = read("a.docx", &docx(&body));
    assert_eq!(
        rows(&r),
        [
            "ACU-REQ-07 | 1 Security | The system shall lock the account.",
            "ACU-REQ-08 | 1 Security | The system shall show the last login.",
            "1.1 | 1 Security | The admin shall unlock an account.",
            "R-001 | 1 Security | The system shall end a session when: the user logs out; 15 minutes pass",
            "R-002 | 1 Security | The alarm shall sound at R&D.",
        ]
    );
    assert_eq!(whys(&r), [(Why::Contents, "1 line")]);
}

#[test]
fn word_tables_rows_and_cards() {
    let table = format!(
        "<w:p/><w:p w:rsidR=\"1\"/><w:tbl>{}{}{}</w:tbl>",
        row(&["Req ID", "Requirement", "Rationale", "Verification"]),
        row(&[
            "VLV-1",
            "The valve shall close within 2 s.",
            "The customer asked for it.",
            "Test"
        ]),
        row(&["VLV-2", "Max. 60 dB", "", "Test"]),
    );
    let card = format!(
        "<w:tbl>{}{}{}</w:tbl>",
        row(&["Requirement ID", "CRD-1"]),
        row(&["Description", "The reader shall answer within 1 s."]),
        row(&["Priority", "High"]),
    );
    let frame = format!(
        "<w:tbl>{}</w:tbl>",
        row(&["The door shall open by itself."])
    );
    let r = read(
        "a.docx",
        &docx(&(p("Balk1", "", "Valve") + &table + &card + &frame)),
    );
    assert_eq!(
        rows(&r),
        [
            "VLV-1 | Valve | The valve shall close within 2 s.",
            "VLV-2 | Valve | Max. 60 dB",
            "CRD-1 | Valve | The reader shall answer within 1 s.",
            "R-001 | Valve | The door shall open by itself.",
        ]
    );
}

#[test]
fn a_file_that_is_no_word_document() {
    let e = extract("a.docx", b"PK nothing").unwrap_err().to_string();
    assert_eq!(e, "this is not a Word (.docx) file");
    assert!(extract("a.pages", b"x")
        .unwrap_err()
        .to_string()
        .starts_with("use a PDF"));
}

fn grid(rows: &[&[&str]]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.iter().map(|c| c.to_string()).collect())
        .collect()
}

#[test]
fn an_export_with_a_title_above_the_header() {
    let r = requirements(&table_blocks(&grid(&[
        &["Pump control specification", "", "", ""],
        &["Export of 2026-12-01", "", "", ""],
        &["ID", "Object Type", "Object Text", "Status"],
        &["", "Heading", "1 General", ""],
        &[
            "PC_2",
            "Requirement",
            "The pump shall start within 3 s.",
            "Approved",
        ],
        &[
            "PC_3",
            "Information",
            "The following section lists limits.",
            "Approved",
        ],
        &[
            "PC_4",
            "Requirement",
            "The pump shall stop above 8 bar.",
            "Deleted",
        ],
        &["PC_5", "Requirement", "Max. 60 dB", "Approved"],
    ])));
    let ids: Vec<&str> = r.reqs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["PC_2", "PC_5"]);
    let whys: Vec<Why> = r.left.iter().map(|l| l.why).collect();
    assert!(
        whys.contains(&Why::Info) && whys.contains(&Why::Deleted),
        "{whys:?}"
    );
    // a list of revisions is no requirement
    let r = requirements(&table_blocks(&grid(&[
        &["Rev", "Date", "Description"],
        &["B", "2026-05-01", "Pressure limits must be updated"],
    ])));
    assert!(r.reqs.is_empty(), "{:?}", rows(&r));
}

#[test]
fn a_csv_file_with_either_separator() {
    let want = [
        "A-1 |  | The system shall export a report.",
        "A-2 |  | The system shall import a list, with \"names\".",
    ];
    for t in [
        "ID;Requirement\nA-1;The system shall export a report.\nA-2;\"The system shall import a list, with \"\"names\"\".\"\n",
        "ID,Requirement\r\nA-1,The system shall export a report.\r\nA-2,\"The system shall import a list, with \"\"names\"\".\"\r\n",
        "ID\tRequirement\nA-1\tThe system shall export a report.\nA-2\tThe system shall import a list, with \"names\".\n",
    ] {
        assert_eq!(rows(&read("a.csv", t.as_bytes())), want);
    }
}

/// A sheet with this header, and rows made from sentences that ask for something.
fn sheet(head: &str, row: impl Fn(usize, &str) -> String) -> Reading {
    let asks = [
        "The system shall start within 5 seconds.",
        "The operator shall be able to stop the pump.",
        "The display shall show the pressure in bar.",
        "The unit shall log every alarm with its time.",
    ];
    let rows: Vec<String> = asks.iter().enumerate().map(|(i, t)| row(i, t)).collect();
    read(
        "a.csv",
        format!("sep=;\n{head}\n{}", rows.join("\n")).as_bytes(),
    )
}

#[test]
fn rows_that_ask_for_something_are_found_whatever_the_columns_say() {
    type Row = fn(usize, &str) -> String;
    let sheets: [(&str, Row); 14] = [
        // looks like a list of revisions or of terms
        ("No;Description;Version", |i, t| format!("{i};{t};1.0")),
        ("Description;Author;Date", |_, t| {
            format!("{t};A. B.;2024-01-01")
        }),
        ("Item;Text;Rev", |i, t| format!("{i};{t};A")),
        ("No;Description;Issue", |i, t| format!("{i};{t};2")),
        ("Term;Definition", |i, t| format!("Part {i};{t}")),
        // a type or a status that says the same of every row
        ("ID;Type;Requirement", |i, t| format!("REQ-{i};Text;{t}")),
        ("ID;Type;Description", |i, t| {
            format!("REQ-{i};Description;{t}")
        }),
        ("ID;Requirement;Status", |i, t| format!("REQ-{i};{t};N/A")),
        // the text is in another column than the header suggests
        ("Req ID;Description;Shall statement", |i, t| {
            format!("REQ-{i};;{t}")
        }),
        ("Req ID;Description;Requested behaviour", |i, t| {
            format!("REQ-{i};Pump;{t}")
        }),
        ("Req ID;Definition;Test requirement", |i, t| {
            format!("REQ-{i};;{t}")
        }),
        ("ID;Name;Verification requirement", |i, t| {
            format!("REQ-{i};Pump {i};{t}")
        }),
        ("Customer requirement;Response", |_, t| format!("Pump;{t}")),
        // a legend above the table
        (
            "Requirement ID;Description;;\nunique number;what it is;;\nNo;;Requirement ID;Requirement",
            |i, t| format!("{i};;REQ-{i};{t}"),
        ),
    ];
    for (head, row) in sheets {
        let r = sheet(head, row);
        let texts: Vec<&str> = r.reqs.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts.len(), 4, "{head}: {texts:?}");
        assert!(texts.iter().all(|t| asks(t)), "{head}: {texts:?}");
        if row(0, "").contains("REQ-0") {
            assert_eq!(r.reqs[0].id, "REQ-0", "{head}");
        }
    }
}

#[test]
fn what_a_table_says_about_its_rows_still_counts() {
    // information between requirements
    let r = sheet("ID;Type;Text", |i, t| {
        format!(
            "REQ-{i};{};{t}",
            if i < 2 { "Requirement" } else { "Information" }
        )
    });
    assert_eq!(r.reqs.len(), 2);
    // how a requirement is verified is not the requirement
    let r = sheet("ID;Requirement;Verification method", |i, t| {
        format!("REQ-{i};Max. {i}0 dB;{t}")
    });
    let texts: Vec<&str> = r.reqs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(
        texts,
        ["Max. 00 dB", "Max. 10 dB", "Max. 20 dB", "Max. 30 dB"]
    );
    // a list of revisions next to the requirements
    let r = requirements(&table::sheets(vec![
        (
            "History".into(),
            vec![
                vec!["Rev".into(), "Date".into(), "Description".into()],
                vec!["A".into(), "2024".into(), "First issue".into()],
                vec![
                    "B".into(),
                    "2025".into(),
                    "Chapter 3 shall be read again".into(),
                ],
            ],
        ),
        (
            "Pump".into(),
            vec![
                vec!["ID".into(), "Requirement".into()],
                vec!["P-1".into(), "The pump shall stop.".into()],
            ],
        ),
    ]));
    assert_eq!(rows(&r), ["P-1 | Pump | The pump shall stop."]);
}

#[test]
fn files_that_only_have_the_name_of_a_spreadsheet_are_read_as_what_they_are() {
    // Jira: Export → Excel (HTML)
    let html = r#"<html><head><meta charset="utf-8"><title>Issues</title></head><body>
        <table><tr><td><h3>Web Shop</h3></td></tr></table>
        <table id="issuetable"><thead><tr><th>Key</th><th>Summary</th><th>Requirement</th></tr></thead>
        <tr><td><a href="x">SHOP-1</a></td><td>Giriş</td><td><p>The system shall log in &amp; out.</p></td></tr></table></body></html>"#;
    for name in ["jira.xls", "jira.xlsx"] {
        let r = read(name, html.as_bytes());
        assert_eq!(r.reqs.len(), 1);
        assert_eq!(r.reqs[0].id, "SHOP-1");
        assert!(r.reqs[0].text.contains("The system shall log in & out."));
    }
    // the XML of Excel 2003; column 2 is left out in the second row
    let xml = r#"<?xml version="1.0"?><?mso-application progid="Excel.Sheet"?>
        <Workbook xmlns="urn:schemas-microsoft-com:office:spreadsheet" xmlns:ss="urn:schemas-microsoft-com:office:spreadsheet">
        <Worksheet ss:Name="Pump"><Table>
        <Row><Cell><Data ss:Type="String">ID</Data></Cell><Cell><Data ss:Type="String">Owner</Data></Cell><Cell><Data ss:Type="String">Requirement</Data></Cell></Row>
        <Row><Cell><Data ss:Type="String">P-1</Data><Comment><ss:Data>a note</ss:Data></Comment></Cell>
        <Cell ss:Index="3"><Data ss:Type="String">The pump shall stop at 5 &lt; bar.</Data></Cell></Row></Table></Worksheet></Workbook>"#;
    let sheets = rows_of("old.xls", xml.as_bytes()).unwrap();
    assert_eq!(sheets[0].0, "Pump");
    assert_eq!(
        sheets[0].1[1],
        ["P-1", "", "The pump shall stop at 5 < bar."]
    );
    assert_eq!(read("old.xls", xml.as_bytes()).reqs.len(), 1);
    // text with separators, also as Excel's "Unicode text"
    let tabs = "ID\tRequirement\r\nP-2\tSistem şifreyi doğrulamalıdır.\r\n";
    let utf16: Vec<u8> = "\u{feff}"
        .encode_utf16()
        .chain(tabs.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    for bytes in [tabs.as_bytes(), &utf16] {
        let r = read("list.xls", bytes);
        assert_eq!(rows(&r).len(), 1, "{:?}", rows(&r));
        assert_eq!(r.reqs[0].id, "P-2");
    }
    // anything else is still refused
    for bytes in [&b"hello"[..], b"<p>no table</p>", b"", b"PK\x03\x04"] {
        assert!(extract("a.xls", bytes).is_err());
    }
}

#[test]
fn an_encrypted_file_is_named_as_such() {
    let mut bytes = vec![0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
    bytes.extend("EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes));
    let e = extract("a.xlsx", &bytes).unwrap_err().to_string();
    assert!(e.contains("encrypted"), "{e}");
}

#[test]
fn the_same_text_twice_is_named_and_not_lost_silently() {
    let r = text("The door shall close.\nThe door shall close.\nA-1 The door shall close.\nA-2 The door shall close.");
    let ids: Vec<&str> = r.reqs.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["R-001", "A-1", "A-2"]);
    assert_eq!(whys(&r), [(Why::Repeated, "The door shall close.")]);
}

/// Texts at places, and ruled lines.
type Sheet<'a> = (Vec<(f64, f64, &'a str)>, Vec<[f64; 4]>);

fn pdf(pages: &[Sheet]) -> Vec<u8> {
    let mut objects = vec![String::new(); 3];
    let mut kids = vec![];
    for (texts, lines) in pages {
        let mut c = String::from("0.5 w\n");
        for [x0, y0, x1, y1] in lines {
            c.push_str(&format!("{x0} {y0} m {x1} {y1} l S\n"));
        }
        for (x, y, t) in texts {
            c.push_str(&format!("BT /F1 10 Tf 1 0 0 1 {x} {y} Tm ({t}) Tj ET\n"));
        }
        objects.push(format!("<< /Length {} >>\nstream\n{c}endstream", c.len()));
        let content = objects.len();
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {content} 0 R >>"
        ));
        kids.push(format!("{} 0 R", objects.len()));
    }
    objects[0] = "<< /Type /Catalog /Pages 2 0 R >>".into();
    objects[1] = format!(
        "<< /Type /Pages /Kids [{}] /Count {} >>",
        kids.join(" "),
        kids.len()
    );
    let widths = vec!["500"; 224].join(" ");
    objects[2] = format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 255 /Widths [{widths}] >>");
    let (mut out, mut at) = (String::from("%PDF-1.4\n"), vec![]);
    for (i, o) in objects.iter().enumerate() {
        at.push(out.len());
        out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
    }
    let xref = out.len();
    out.push_str(&format!(
        "xref\n0 {}\n0000000000 65535 f \n",
        objects.len() + 1
    ));
    for a in &at {
        out.push_str(&format!("{a:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

#[test]
fn a_pdf_text_that_goes_on_over_the_page() {
    let head = |n| {
        (
            72.0,
            800.0,
            [
                "Pump specification Page 1 of 2",
                "Pump specification Page 2 of 2",
            ][n],
        )
    };
    let r = read(
        "a.pdf",
        &pdf(&[
            (
                vec![
                    head(0),
                    (72.0, 700.0, "P-1 The pump shall start within 3 s."),
                    (
                        72.0,
                        676.0,
                        "P-2 The pump shall send the value to the control",
                    ),
                    (72.0, 664.0, "room when the connection is"),
                ],
                vec![],
            ),
            (
                vec![
                    head(1),
                    (72.0, 700.0, "available again."),
                    (72.0, 676.0, "P-3 The pump shall stop."),
                ],
                vec![],
            ),
        ]),
    );
    assert_eq!(
        rows(&r),
        ["P-1 |  | The pump shall start within 3 s.", "P-2 |  | The pump shall send the value to the control room when the connection is available again.", "P-3 |  | The pump shall stop."]
    );
    assert_eq!(
        whys(&r),
        [(Why::PageEdge, "Pump specification Page 1 of 2")]
    );
}

#[test]
fn pdf_tables_with_wrapped_cells() {
    let texts = vec![
        (76.0, 700.0, "ID"),
        (156.0, 700.0, "Requirement"),
        (406.0, 700.0, "Method"),
        (76.0, 680.0, "T-1"),
        (156.0, 680.0, "The controller shall close the"),
        (406.0, 680.0, "Test on"),
        (156.0, 668.0, "valve within 2 s."),
        (406.0, 668.0, "site"),
        (76.0, 648.0, "T-2"),
        (156.0, 648.0, "The controller shall log it."),
        (406.0, 648.0, "Review"),
    ];
    let want = [
        "T-1 |  | The controller shall close the valve within 2 s.",
        "T-2 |  | The controller shall log it.",
    ];
    let mut lines: Vec<[f64; 4]> = [712.0, 692.0, 660.0, 640.0]
        .iter()
        .map(|y| [70.0, *y, 500.0, *y])
        .collect();
    lines.extend(
        [70.0, 150.0, 400.0, 500.0]
            .iter()
            .map(|x| [*x, 640.0, *x, 712.0]),
    );
    for lines in [vec![], lines] {
        assert_eq!(rows(&read("a.pdf", &pdf(&[(texts.clone(), lines)]))), want);
    }
}

#[test]
fn a_pdf_without_text() {
    let e = extract("a.pdf", &pdf(&[(vec![], vec![])]))
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("this PDF has no text"), "{e}");
    assert!(extract("a.pdf", b"nothing").is_err());
}
