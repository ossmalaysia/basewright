//! One worksheet, inline text, no formulas or external relationships.
//! The archive stores only the five fixed parts below. No user-controlled paths,
//! decompression, ZIP64, timestamps or nondeterministic metadata.
use super::{invalid, xml, ApiErr, Value};

const TYPES: &str = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>
</Types>"#;
const ROOT: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;
const BOOK: &str = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<sheets><sheet name="Export" sheetId="1" r:id="rId1"/></sheets>
</workbook>"#;
const SHEETS: &str = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
</Relationships>"#;

pub(super) const START: &str = r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#;
pub(super) const END: &str = "</sheetData></worksheet>";

pub(super) fn text(out: &mut String, s: &str) -> Result<(), ApiErr> {
    if s.encode_utf16().count() > 32767 {
        return Err(invalid("spreadsheet text exceeds the 32,767 character cell limit"));
    }
    out.push_str(r#"<c t="inlineStr"><is><t xml:space="preserve">"#);
    // In cell text the sequence _xHHHH_ has a reserved meaning in OOXML.
    let mut start = 0;
    for (idx, _) in s.match_indices("_x") {
        let bytes = s.as_bytes();
        if bytes.get(idx + 6) == Some(&b'_') && bytes[idx+2..idx+6].iter().all(u8::is_ascii_hexdigit) {
            xml(out, &s[start..idx])?;
            out.push_str("_x005F_");
            start = idx + 1;
        }
    }
    xml(out, &s[start..])?;
    out.push_str("</t></is></c>");
    Ok(())
}

pub(super) fn cell(out: &mut String, value: &Value, s: &str) -> Result<(), ApiErr> {
    match value {
        Value::Bool(b) => out.push_str(if *b { r#"<c t="b"><v>1</v></c>"# } else { r#"<c t="b"><v>0</v></c>"# }),
        Value::Null => out.push_str("<c/>"),
        // Preserve long numeric values as text instead of losing precision on opening.
        Value::Number(_) if s.bytes().filter(u8::is_ascii_digit).count() <= 15 => {
            out.push_str("<c><v>");
            out.push_str(s);
            out.push_str("</v></c>");
        }
        _ => text(out, s)?,
    }
    Ok(())
}

// IEEE CRC-32 for ZIP file headers.
fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0; 256];
        let mut i = 0;
        while i < 256 {
            let mut n = i as u32;
            let mut j = 0;
            while j < 8 {
                n = if n & 1 == 0 { n >> 1 } else { (n >> 1) ^ 0xedb88320 };
                j += 1;
            }
            table[i] = n;
            i += 1;
        }
        table
    };
    !bytes.iter().fold(u32::MAX, |crc, b| TABLE[(crc as u8 ^ b) as usize] ^ (crc >> 8))
}

pub(super) fn workbook(sheet: &str) -> Vec<u8> {
    let parts = [
        ("[Content_Types].xml", TYPES), ("_rels/.rels", ROOT), ("xl/workbook.xml", BOOK),
        ("xl/_rels/workbook.xml.rels", SHEETS), ("xl/worksheets/sheet1.xml", sheet),
    ];
    let mut out = Vec::with_capacity(sheet.len() + 2500);
    let mut directory = Vec::new();
    for (name, content) in parts {
        let offset = out.len() as u32;
        let size = content.len() as u32;
        // Shared part of the local and central headers. ZIP 1.0, stored, 1980-01-01.
        let mut common = vec![10, 0, 0, 0, 0, 0, 0, 0, 33, 0];
        common.extend(crc32(content.as_bytes()).to_le_bytes());
        common.extend(size.to_le_bytes());
        common.extend(size.to_le_bytes());
        common.extend((name.len() as u16).to_le_bytes());
        common.extend([0, 0]); // no extra fields
        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(name.as_bytes());
        out.extend(content.as_bytes());
        directory.extend(b"PK\x01\x02");
        directory.extend([10, 0]);
        directory.extend(&common);
        directory.extend([0; 10]); // comment length, disk number and attributes
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let offset = out.len() as u32;
    out.extend(&directory);
    out.extend(b"PK\x05\x06");
    out.extend([0; 4]); // single disk
    out.extend((parts.len() as u16).to_le_bytes());
    out.extend((parts.len() as u16).to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(offset.to_le_bytes());
    out.extend([0; 2]);
    out
}

#[test]
fn deterministic_zip_headers() {
    assert_eq!(crc32(b"123456789"), 0xcbf43926);
    let bytes = workbook("sheet");
    let u32_at = |pos| u32::from_le_bytes(bytes[pos..pos+4].try_into().unwrap()) as usize;
    let u16_at = |pos| u16::from_le_bytes(bytes[pos..pos+2].try_into().unwrap()) as usize;
    let end = bytes.len() - 22;
    assert_eq!(&bytes[end..end+4], b"PK\x05\x06");
    let mut pos = u32_at(end+16);
    assert_eq!(u16_at(end+10), 5);
    for _ in 0..5 {
        assert_eq!(&bytes[pos..pos+4], b"PK\x01\x02");
        let local = u32_at(pos+42);
        assert_eq!(&bytes[local..local+4], b"PK\x03\x04");
        let len = u16_at(pos+28);
        let start = local + 30 + len;
        assert_eq!(&bytes[local+30..start], &bytes[pos+46..pos+46+len]);
        assert_eq!(crc32(&bytes[start..start+u32_at(pos+20)]) as usize, u32_at(pos+16));
        pos += 46 + len;
    }
    assert_eq!(pos, end);
}
