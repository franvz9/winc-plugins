//! A small PDF with an explicit character map, displaced text and two link types.

const MAPPING: &str = "/CIDInit /ProcSet findresource begin
12 dict begin begincmap
/CMapType 2 def
1 begincodespacerange <00> <FF> endcodespacerange
7 beginbfchar
<41> <00660069>
<42> <4E2D>
<43> <6587>
<44> <D83DDE00>
<45> <00650301>
<46> <005A>
<47> <FB01>
endbfchar endcmap CMapName currentdict /CMap defineresource pop end end";

const CONTENT: &str = "BT /F 18 Tf 50 735 Td (ABCDEF) Tj 120 0 Td (G) Tj 0 -36 Td (F) Tj ET
1 0 0 rg 50 500 30 40 re f";

fn stream(data: &str) -> String {
    format!("<< /Length {} >>\nstream\n{data}\nendstream", data.len())
}

pub fn sample() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Count 2 /Kids [3 0 R 9 0 R] >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F 4 0 R >> >> /Contents 5 0 R /Annots [7 0 R 8 0 R 10 0 R] >>".to_owned(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>".to_owned(),
        stream(CONTENT),
        stream(MAPPING),
        "<< /Type /Annot /Subtype /Link /Rect [50 730 122 755] /A << /S /URI /URI (https://example.org/) >> >>".to_owned(),
        "<< /Type /Annot /Subtype /Link /Rect [169 690 200 715] /Dest [9 0 R /XYZ 65 120 0] >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /CropBox [15 20 600 760] /Rotate 90 /Resources << /Font << /F 4 0 R >> >> /Contents 5 0 R >>".to_owned(),
        "<< /Type /Annot /Subtype /Square /Rect [300 500 360 560] /C [0 0 1] /Contents (Foreign) /F 4 >>".to_owned(),
    ];
    let mut result = String::from("%PDF-1.7\n");
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(result.len());
        result += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let start = result.len();
    result += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for offset in offsets {
        result += &format!("{offset:010} 00000 n \n");
    }
    result += &format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
        objects.len() + 1
    );
    result.into_bytes()
}
