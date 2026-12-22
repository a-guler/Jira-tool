#!/usr/bin/env python3
"""Makes the two editions of the made-up standard used by the demo and the tests, and a third
document for the tests only: one with a marking and a turned page.

    pip install reportlab
    python3 scripts/sample-standard.py

It has what the reader must cope with: a contents page, clauses, tables of codes and fields, a table
of pictures, a table over two pages, limits, a procedure, a figure and an appendix.
"""
import os
import sys

from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.pdfgen.canvas import Canvas
from reportlab.lib.styles import ParagraphStyle
from reportlab.graphics.shapes import Drawing, Circle, Line, Polygon, Rect, String
from reportlab.platypus import BaseDocTemplate, Frame, PageBreak, PageTemplate, Paragraph, Spacer, Table, TableStyle, KeepTogether

BODY = ParagraphStyle("body", fontName="Times-Roman", fontSize=11, leading=14, spaceAfter=8)
HEAD = ParagraphStyle("head", parent=BODY, fontName="Times-Bold", spaceBefore=10)
MID = ParagraphStyle("mid", parent=HEAD, alignment=1)
CELL = ParagraphStyle("cell", parent=BODY, fontSize=9.5, leading=12, spaceAfter=0)
CELL_HEAD = ParagraphStyle("cellhead", parent=CELL, fontName="Times-Bold")

STATES = [
    ("NEW", "New", "The order was received and not checked yet"),
    ("CHK", "Checked", "The order was checked and may be paid"),
    ("PAY", "Paid", "The payment was confirmed"),
    ("PCK", "Packed", "All items are in the parcel"),
    ("SNT", "Sent", "The parcel was given to the carrier"),
    ("DLV", "Delivered", "The customer has received the parcel"),
    ("RTN", "Returned", "The customer has sent the parcel back"),
    ("CNC", "Cancelled", "The order was cancelled before it was sent"),
]
FIELDS = [
    ("Order number", "Numeric", "6-10", "M", "Number of the order in the sending system"),
    ("Status", "Alphabetic", "3", "M", "A code of TABLE I"),
    ("Customer name", "Alphanumeric", "1-60", "M", "Name for the parcel label"),
    ("Remark", "Alphanumeric", "0-200", "O", "Free text shown with the order"),
    ("Items", "Numeric", "1-3", "M", "Number of items in the order"),
]
REASONS = ["Address", "Payment", "Item", "Carrier", "Customer", "System"]
DETAILS = ["is missing", "is not valid", "is not known", "was refused", "was changed", "is late", "is damaged", "is not available", "was entered twice", "cannot be reached"]


def sign(kind, size=34):
    d = Drawing(size + 8, size + 8)
    c, r = (size + 8) / 2, size / 2
    if kind == "circle":
        d.add(Circle(c, c, r, fillColor=colors.HexColor("#80E0FF"), strokeWidth=1.5))
    elif kind == "square":
        d.add(Rect(4, 4, size, size, fillColor=colors.HexColor("#AAFFAA"), strokeWidth=1.5))
    elif kind == "diamond":
        d.add(Polygon([c, 4, size + 4, c, c, size + 4, 4, c], fillColor=colors.HexColor("#FF8080"), strokeWidth=1.5))
    else:
        d.add(Rect(4, 4, size, size, fillColor=colors.HexColor("#FFFF80"), strokeWidth=1.5, strokeDashArray=[4, 2]))
    return d


def layout_figure():
    d = Drawing(300, 130)
    d.add(Rect(10, 20, 280, 100, fillColor=None, strokeWidth=1))
    d.add(Rect(20, 60, 44, 44, fillColor=colors.HexColor("#80E0FF"), strokeWidth=1.2))
    d.add(Line(20, 50, 280, 50))
    for x, y, t in [(80, 90, "Order number"), (80, 70, "Customer name"), (20, 32, "Remark"), (220, 90, "Status")]:
        d.add(String(x, y, t, fontName="Helvetica", fontSize=10))
    return d


class Doc(BaseDocTemplate):
    def __init__(self, path, name):
        super().__init__(path, pagesize=A4, title=f"{name} Order Status Display and Exchange", author="Example", invariant=1)
        frame = Frame(72, 72, A4[0] - 144, A4[1] - 144, id="f")

        def page(c, d):
            c.setFont("Times-Roman", 10)
            c.drawCentredString(A4[0] / 2, A4[1] - 50, name)
            c.drawCentredString(A4[0] / 2, 44, str(d.page))

        self.addPageTemplates([PageTemplate(id="p", frames=[frame], onPage=page)])
        self.places = {}

    def afterFlowable(self, f):
        if getattr(f, "entry", None):
            self.places[f.entry] = self.page


def table(rows, widths, head=1):
    cells = [[c if not isinstance(c, str) else Paragraph(c, CELL_HEAD if n < head else CELL) for c in r] for n, r in enumerate(rows)]
    t = Table(cells, colWidths=widths, repeatRows=head)
    t.setStyle(TableStyle([
        ("GRID", (0, 0), (-1, -1), 0.7, colors.black),
        ("BACKGROUND", (0, 0), (-1, head - 1), colors.HexColor("#D9D9D9")),
        ("VALIGN", (0, 0), (-1, -1), "MIDDLE"),
    ]))
    return t


def content(edition, places):
    b = edition == "B"
    name = f"XS-4100{edition}"
    out, toc = [], []

    def heading(number, title, level=1, style=HEAD):
        text = f"{number}  {title}" if number else title
        p = Paragraph(text, style)
        p.entry = text
        toc.append((number, title, level, text))
        return p

    def clause(number, title, *texts, level=2):
        out.append(heading(number, title, level))
        out.extend(Paragraph(t, BODY) for t in texts)

    def caption(t):
        return Paragraph(t, MID)

    out.append(PageBreak())
    clause("1.", "SCOPE", "This standard describes how systems of the example trade association show and exchange the status of an order. It is made up: it serves as an example for Jira Test Assistant.", level=1)
    clause("2.", "APPLICABLE DOCUMENTS", "No other documents apply.", level=1)
    clause("3.", "DEFINITIONS", level=1)
    clause("3.1", "Order", "A request of a customer to deliver one or more items.")
    clause("3.2", "Carrier", "A company that takes a parcel to the customer.")
    clause("4.", "GENERAL REQUIREMENTS", level=1)
    clause("4.1", "Display", "A system that shows orders shall show the status sign and the order number of each order together. The text of the status should be shown next to the sign.")
    clause("4.2", "Language", "The text of a status may be translated. The code of a status shall not be translated.")
    out.append(PageBreak())
    clause("5.", "DETAILED REQUIREMENTS", level=1)
    states = STATES + ([("LST", "Lost", "The carrier cannot find the parcel")] if b else [])
    clause("5.1", "Status codes", "The status of an order shall be one of the codes in TABLE I. If a system receives an order without a status, it shall show the order as new.")
    out.append(KeepTogether([caption("TABLE I. Status codes"), table([("CODE", "NAME", "DESCRIPTION"), *states], [60, 90, 290])]))
    clause("5.2", "Status signs", "The sign of an order shall have the form and the colour given in TABLE II.")
    signs = [("Open", sign("circle"), "Orders that are new or checked"), ("Active", sign("square"), "Orders that are paid, packed or sent"), ("Closed", sign("dashed"), "Orders that are delivered or cancelled"), ("Problem", sign("diamond"), "Orders that are returned")]
    out.append(KeepTogether([caption("TABLE II. Status signs"), table([("SIGN", "SYMBOL", "USED FOR"), *signs], [90, 90, 260])]))
    out.append(PageBreak())
    clause("5.3", "Order message", "An order message shall contain the fields of TABLE III in the order given there.")
    fields = FIELDS + ([("Carrier", "Alphanumeric", "2-20", "O", "Company that delivers the parcel")] if b else [])
    out.append(KeepTogether([caption("TABLE III. Fields of the order message"), table([("FIELD", "TYPE", "LENGTH", "M/O", "DESCRIPTION"), *fields], [90, 80, 55, 35, 180])]))
    clause("5.4", "Times", f"A change of the status shall be shown within {3 if b else 5} seconds after the message was received. The list of orders shall show at least 20 orders on one page.")
    clause("5.5", "Sending an order", "The systems shall carry out these steps in this order:")
    out.extend(Paragraph(t, ParagraphStyle("step", parent=BODY, leftIndent=18, spaceAfter=4)) for t in [
        "a. The sending system connects to the receiving system.",
        "b. The sending system sends the order message.",
        "c. The receiving system checks the message against TABLE III.",
        "d. The receiving system confirms the message or sends a reason code of TABLE A-I.",
    ])
    if not b:
        clause("5.6", "Printing", "A printed list of orders should show the status signs in colour.")
    out.append(KeepTogether([heading("5.6" if b else "5.7", "Layout", 2), Paragraph("The parts of an order shall be placed as shown in FIGURE 1.", BODY), layout_figure(), caption("FIGURE 1. Parts of an order")]))
    clause("6.", "NOTES", "This section contains information that is not mandatory.", level=1)
    out.append(PageBreak())
    out.append(heading("", "APPENDIX A", 1, MID))
    out.append(Paragraph("REASON CODES", MID))
    clause("A.1", "General", "This appendix is a mandatory part of the standard. A message that is refused shall be answered with one of the reason codes in TABLE A-I.")
    rows = [(f"{r[0]}{n:02d}", f"{r} {d}") for r in REASONS[: 6] for n, d in enumerate(DETAILS, 1)]
    rows = [(("U" if t.startswith("Customer") else c[0]) + c[1:], t) for c, t in rows]
    if b:
        rows = [r for r in rows if r[0] != "S10"] + [("S11", "System is being updated")]
    out.append(caption("TABLE A-I. Reason codes"))
    out.append(table([("REASON", "MEANING"), *rows], [90, 300]))

    front = [Spacer(1, 90), Paragraph(name, ParagraphStyle("n", parent=MID, fontSize=16)), Paragraph("1 March 2026" if b else "1 June 2024", MID), Spacer(1, 60),
             Paragraph("EXAMPLE STANDARD", MID), Spacer(1, 20), Paragraph("ORDER STATUS DISPLAY AND EXCHANGE", ParagraphStyle("t", parent=MID, fontSize=18, leading=24)), PageBreak(), Paragraph("CONTENTS", MID)]
    for number, title, level, text in toc:
        dots = "." * (92 - int(len(text) * 1.5) - 4 * level)
        front.append(Paragraph(f"{number} {title} {dots} {places.get(text, 0)}", ParagraphStyle("c", parent=BODY, leftIndent=12 * (level - 1), spaceAfter=1)))
    return name, front + out


def marked(path):
    """Two pages with a marking at the top; the second one is turned, as pages with wide tables are."""
    c = Canvas(path, pagesize=A4, invariant=1)
    w, h = A4

    def page(width, height, lines):
        c.setFont("Times-Bold", 11)
        c.drawCentredString(width / 2, height - 36, "RESTRICTED")
        for n, (x, t) in enumerate(lines):
            c.setFont("Times-Roman" if t.endswith(".") else "Times-Bold", 11)
            c.drawString(x, height - 90 - 22 * n, t)

    page(w, h, [(72, "XS-7700"), (72, "5.  DETAILED REQUIREMENTS"), (72, "5.1  Alarm"), (72, "The product shall show an alarm within 10 seconds.")])
    c.showPage()
    c.setPageRotation(90)
    c.translate(w, 0)
    c.rotate(90)
    page(h, w, [(72, "5.2  Colours"), (72, "The colour of an alarm shall be one of the colours in TABLE I."), (330, "TABLE I. Colours")])
    rows = [("CODE", "COLOUR", "USED FOR"), ("RD", "Red", "Danger"), ("YL", "Yellow", "Warning"), ("GR", "Green", "All clear")]
    c.setFont("Times-Roman", 11)
    for n, r in enumerate(rows):
        y = w - 180 - 24 * n
        for x, t in zip((150, 270, 420), r):
            c.drawString(x + 6, y + 7, t)
    c.grid([150, 270, 420, 650], [w - 180 - 24 * n for n in range(-1, 4)])
    c.save()


def main():
    to = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(__file__), "..", "static", "demo")
    for edition in "AB":
        places = {}
        for _ in range(2):
            name, story = content(edition, places)
            path = os.path.join(to, f"{name}.pdf")
            doc = Doc(path, name)
            doc.build(story)
            places = doc.places
        print(path, os.path.getsize(path))
    if len(sys.argv) < 2:
        path = os.path.join(os.path.dirname(__file__), "..", "tests", "files", "XS-7700.pdf")
        os.makedirs(os.path.dirname(path), exist_ok=True)
        marked(path)
        print(path, os.path.getsize(path))


main()
