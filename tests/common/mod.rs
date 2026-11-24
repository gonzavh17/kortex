//! Fixtures shared by integration tests.

/// Encode text as Windows-1252 (Latin-1 range plus `€`), for legacy code fixtures.
#[allow(dead_code)]
pub fn cp1252(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c {
            '€' => 0x80,
            c if (c as u32) < 0x80 || (0xA0..=0xFF).contains(&(c as u32)) => c as u8,
            c => panic!("{c:?} is not in the fixture's Windows-1252 subset"),
        })
        .collect()
}

/// Delphi unit in Windows-1252: 20 filler lines and a blank line (one chunk),
/// then lines 22-26 with accents, `€` and `EmitirFactura` (second chunk).
#[allow(dead_code)]
pub fn facturacion_pas() -> Vec<u8> {
    let mut s = String::new();
    for i in 1..=20 {
        s.push_str(&format!("// relleno de compatibilidad {i:02} ------------------------------\r\n"));
    }
    s.push_str("\r\n");
    s.push_str("{ Cálculo de facturación y descripción }\r\n");
    s.push_str("{ Importe en € }\r\n");
    s.push_str("procedure EmitirFactura;\r\n");
    s.push_str("begin\r\n");
    s.push_str("end;\r\n");
    cp1252(&s)
}

/// Build a minimal valid PDF. Each element is one page; `""` is a page
/// with no text. Lines are separated by `\n`.
#[allow(dead_code)]
pub fn pdf_bytes(pages: &[&str]) -> Vec<u8> {
    let mut objs: Vec<String> = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            (0..pages.len()).map(|i| format!("{} 0 R", 4 + 2 * i)).collect::<Vec<_>>().join(" "),
            pages.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ];
    for (i, text) in pages.iter().enumerate() {
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            5 + 2 * i
        ));
        let mut content = String::new();
        if !text.is_empty() {
            content.push_str("BT /F1 12 Tf 14 TL 72 720 Td");
            for line in text.lines() {
                content.push_str(&format!(" ({}) Tj T*", pdf_string(line)));
            }
            content.push_str(" ET");
        }
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (k, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", k + 1));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1));
    for o in offsets {
        out.push_str(&format!("{o:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objs.len() + 1
    ));
    out.into_bytes()
}

/// PDF literal string body; Latin-1 characters become octal escapes (WinAnsi).
#[allow(dead_code)]
fn pdf_string(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '(' | ')' | '\\' => format!("\\{c}"),
            c if c.is_ascii() => c.to_string(),
            c if (c as u32) <= 0xff => format!("\\{:03o}", c as u32),
            _ => "?".into(),
        })
        .collect()
}
