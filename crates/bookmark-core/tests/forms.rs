//! Form filling on a generated AcroForm with every common field type.

use std::path::{Path, PathBuf};

use bookmark_core::{Doc, FieldKind};

/// A registration form: name, email, multi-line comments, an "agree" checkbox,
/// an S/M/L radio group and a colour dropdown. Set `FORM_PDF_OUT` to also
/// write it somewhere (used for screenshots).
pub fn form_pdf(path: &Path) {
    let field = |rect: &str, extra: &str| format!("<< /Type /Annot /Subtype /Widget /F 4 /P 3 0 R /Rect [{rect}] /MK << /BC [0.75 0.75 0.75] /BG [1 1 1] >> {extra} >>");
    let mark = "0.15 0.15 0.18 rg 3 3 10 10 re f";
    let dot = "0.15 0.15 0.18 rg 8 8 m 8 10.8 5.8 13 3 13 c 3 13 3 13 3 13 c 0 13 -2 10.8 -2 8 c -2 5.2 0 3 3 3 c 5.8 3 8 5.2 8 8 c f";
    let stream = |s: &str| format!("<< /Type /XObject /Subtype /Form /BBox [0 0 16 16] /Length {} >>\nstream\n{s}\nendstream", s.len());
    let labels = "BT /F1 20 Tf 72 720 Td (Course registration) Tj ET \
                  BT /F1 11 Tf 72 680 Td (Name) Tj ET BT /F1 11 Tf 72 640 Td (Email) Tj ET \
                  BT /F1 11 Tf 72 600 Td (Comments) Tj ET BT /F1 11 Tf 96 476 Td (I agree to the terms) Tj ET \
                  BT /F1 11 Tf 72 440 Td (T-shirt size) Tj ET BT /F1 11 Tf 196 440 Td (S) Tj ET \
                  BT /F1 11 Tf 246 440 Td (M) Tj ET BT /F1 11 Tf 296 440 Td (L) Tj ET BT /F1 11 Tf 72 400 Td (Colour) Tj ET";
    let objects: Vec<String> = vec![
        /* 1 */ "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R 7 0 R 8 0 R 9 0 R 12 0 R 16 0 R] /DR << /Font << /Helv 5 0 R >> >> /DA (/Helv 0 Tf 0 g) /NeedAppearances true >> >>".into(),
        /* 2 */ "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        /* 3 */ "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Annots [6 0 R 7 0 R 8 0 R 9 0 R 13 0 R 14 0 R 15 0 R 16 0 R] >>".into(),
        /* 4 */ format!("<< /Length {} >>\nstream\n{labels}\nendstream", labels.len()),
        /* 5 */ "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        /* 6 */ field("150 672 420 692", "/FT /Tx /T (name) /TU (Your full name) /DA (/Helv 11 Tf 0 g) /V ()"),
        /* 7 */ field("150 632 420 652", "/FT /Tx /T (email) /DA (/Helv 11 Tf 0 g) /V ()"),
        /* 8 */ field("150 520 420 612", "/FT /Tx /T (comments) /Ff 4096 /DA (/Helv 11 Tf 0 g) /V ()"),
        /* 9 */ field("72 472 88 488", "/FT /Btn /T (agree) /V /Off /AS /Off /AP << /N << /Yes 10 0 R /Off 11 0 R >> >>"),
        /* 10 */ stream(mark),
        /* 11 */ stream(""),
        /* 12 */ "<< /FT /Btn /T (size) /Ff 49152 /V /Off /Kids [13 0 R 14 0 R 15 0 R] >>".into(),
        /* 13 */ field("176 436 192 452", "/Parent 12 0 R /AS /Off /AP << /N << /S 17 0 R /Off 11 0 R >> >>"),
        /* 14 */ field("226 436 242 452", "/Parent 12 0 R /AS /Off /AP << /N << /M 17 0 R /Off 11 0 R >> >>"),
        /* 15 */ field("276 436 292 452", "/Parent 12 0 R /AS /Off /AP << /N << /L 17 0 R /Off 11 0 R >> >>"),
        /* 16 */ field("150 392 300 412", "/FT /Ch /T (colour) /Ff 131072 /Opt [(Red) (Green) (Blue)] /V (Green) /DA (/Helv 11 Tf 0 g)"),
        /* 17 */ stream(&dot.replace("-2", "3").replace("8 8 m", "11 8 m")),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
    std::fs::write(path, &out).unwrap();
    if let Some(dst) = std::env::var_os("FORM_PDF_OUT") {
        std::fs::write(dst, &out).unwrap();
    }
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bookmark-forms-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

fn by_name<'a>(fields: &'a [bookmark_core::Field], name: &str) -> &'a bookmark_core::Field {
    fields.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("no field {name}"))
}

#[test]
fn list_fill_undo_save_reset() {
    let path = temp("form.pdf");
    form_pdf(&path);
    let mut doc = Doc::open(&path).unwrap();
    let fields = doc.page_info().unwrap().fields;
    assert_eq!(fields.len(), 8, "{:#?}", fields.iter().map(|f| &f.name).collect::<Vec<_>>());

    let name = by_name(&fields, "name");
    assert_eq!(name.kind, FieldKind::Text { multiline: false, password: false });
    assert_eq!(name.label, "Your full name");
    assert_eq!(name.font_size, 11.0);
    assert_eq!(by_name(&fields, "comments").kind, FieldKind::Text { multiline: true, password: false });
    let agree = by_name(&fields, "agree");
    assert_eq!((agree.kind.clone(), agree.on_state.as_deref(), agree.is_on()), (FieldKind::Checkbox, Some("Yes"), false));
    let radios: Vec<_> = fields.iter().filter(|f| f.kind == FieldKind::Radio).collect();
    assert_eq!(radios.iter().map(|f| f.on_state.clone().unwrap()).collect::<Vec<_>>(), ["S", "M", "L"]);
    let colour = by_name(&fields, "colour");
    assert_eq!(colour.kind, FieldKind::Choice { options: vec!["Red".into(), "Green".into(), "Blue".into()], combo: true });
    assert_eq!(colour.value, "Green");

    // Fill everything in.
    doc.set_field(0, name.id, "Ada Lovelace").unwrap();
    doc.set_field(0, agree.id, "Yes").unwrap();
    doc.set_field(0, radios[1].id, "M").unwrap();
    doc.set_field(0, colour.id, "Blue").unwrap();
    let f = doc.fields(0).unwrap();
    assert_eq!(by_name(&f, "name").value, "Ada Lovelace");
    assert!(by_name(&f, "agree").is_on());
    let on: Vec<_> = f.iter().filter(|x| x.kind == FieldKind::Radio && x.is_on()).map(|x| x.on_state.clone().unwrap()).collect();
    assert_eq!(on, ["M"], "exactly the middle radio is on");
    assert_eq!(by_name(&f, "colour").value, "Blue");
    assert!(doc.is_dirty());
    doc.render(0, 1.0).unwrap(); // appearances regenerate and draw

    // Undo the last change, then pick another radio: the previous one turns off.
    assert!(doc.undo());
    assert_eq!(by_name(&doc.fields(0).unwrap(), "colour").value, "Green");
    doc.set_field(0, radios[2].id, "L").unwrap();
    let on: Vec<_> = doc.fields(0).unwrap().into_iter().filter(|x| x.kind == FieldKind::Radio && x.is_on()).map(|x| x.on_state.unwrap()).collect();
    assert_eq!(on, ["L"]);

    // Values survive save + reopen.
    doc.save().unwrap();
    let mut reopened = Doc::open(&path).unwrap();
    let f = reopened.fields(0).unwrap();
    assert_eq!(by_name(&f, "name").value, "Ada Lovelace");
    assert!(by_name(&f, "agree").is_on());

    // Reset clears them.
    assert_eq!(reopened.reset_form().unwrap(), vec![0]);
    let f = reopened.fields(0).unwrap();
    assert_eq!(by_name(&f, "name").value, "");
    assert!(!by_name(&f, "agree").is_on());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

