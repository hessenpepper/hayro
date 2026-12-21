//! Extracting pages with annotations, and references that cannot be copied as they are.

use hayro_syntax::Pdf;
use hayro_syntax::object::dict::keys::{ANNOTS, DEST, P, PARENT, POPUP, SUBTYPE, TYPE};
use hayro_syntax::object::{Array, Dict, MaybeRef, Name, Null, ObjRef, Object};
use hayro_write::{ChunkSettings, ExtractionQuery, extract};
use pdf_writer::Ref;

/// A PDF of `objects`, numbered from 1 (the catalog), with a correct cross-reference table.
fn pdf(objects: &[&str]) -> Pdf {
    let mut out = String::from("%PDF-1.7\n");
    let mut entries = String::new();
    for (i, body) in objects.iter().enumerate() {
        entries += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let (xref, size) = (out.len(), objects.len() + 1);
    out += &format!(
        "xref\n0 {size}\n0000000000 65535 f \n{entries}\
         trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    );
    Pdf::new(out.into_bytes()).unwrap()
}

/// Two pages (objects 3 and 4) whose first has `annots` as its `/Annots`; `rest` follows
/// from object 5.
fn two_pages(annots: &str, rest: &[&str]) -> Pdf {
    let first = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Annots {annots} >>");
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
        &first,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 100] >>",
    ];
    objects.extend(rest);
    pdf(&objects)
}

/// The queried pages of `source` as a PDF of their own.
fn extracted(source: &Pdf, queries: &[ExtractionQuery]) -> Pdf {
    let mut next = Ref::new(1);
    let catalog = next.bump();
    let result = extract(
        source,
        &mut || next.bump(),
        ChunkSettings::default(),
        queries,
    )
    .unwrap();

    let mut out = pdf_writer::Pdf::new();
    out.catalog(catalog).pages(result.page_tree_parent_ref);
    out.pages(result.page_tree_parent_ref)
        .count(result.root_refs.len() as i32)
        .kids(result.root_refs);
    out.extend(&result.chunk);
    Pdf::new(out.finish()).unwrap()
}

/// How many objects of `/Type` `name` the file has.
fn count(pdf: &Pdf, name: &[u8]) -> usize {
    pdf.objects()
        .into_iter()
        .filter(|object| match object {
            Object::Dict(dict) => dict.get::<Name<'_>>(TYPE).as_deref() == Some(name),
            _ => false,
        })
        .count()
}

fn annotations(pdf: &Pdf, page: usize) -> Array<'_> {
    pdf.pages()[page].raw().get::<Array<'_>>(ANNOTS).unwrap()
}

#[test]
fn an_annotation_does_not_pull_in_the_original_pages() {
    let source = two_pages(
        "[5 0 R 6 0 R 7 0 R]",
        &[
            "<< /Type /Annot /Subtype /Square /Rect [10 10 50 50] /P 3 0 R >>",
            "<< /Type /Annot /Subtype /Link /Rect [60 10 90 50] /Dest [4 0 R /Fit] >>",
            "<< /Type /Annot /Subtype /Widget /Rect [0 0 9 9] /Parent 2 0 R >>",
        ],
    );
    let out = extracted(&source, &[ExtractionQuery::Page(0)]);

    assert_eq!(count(&out, b"Page"), 1);
    assert_eq!(count(&out, b"Pages"), 1);

    let annots: Vec<_> = annotations(&out, 0).iter::<Dict<'_>>().collect();
    let subtypes: Vec<_> = annots
        .iter()
        .map(|a| a.get::<Name<'_>>(SUBTYPE).unwrap().as_str().to_string())
        .collect();
    assert_eq!(subtypes, ["Square", "Link", "Widget"]);
    assert!(annots[0].get::<Null>(P).is_some());
    assert!(annots[2].get::<Null>(PARENT).is_some());

    let dest: Vec<_> = annots[1]
        .get::<Array<'_>>(DEST)
        .unwrap()
        .iter::<Object<'_>>()
        .collect();
    assert!(matches!(&dest[0], Object::Null(_)));
    assert!(matches!(&dest[1], Object::Name(n) if n.as_str() == "Fit"));
}

#[test]
fn a_missing_annotation_is_null_and_the_rest_are_copied() {
    let source = two_pages(
        "[99 0 R 5 0 R]",
        &["<< /Type /Annot /Subtype /Square /Rect [10 10 50 50] /Popup 98 0 R >>"],
    );
    let out = extracted(&source, &[ExtractionQuery::Page(0)]);

    let annots: Vec<_> = annotations(&out, 0).raw_iter().collect();
    assert_eq!(annots.len(), 2);
    assert!(matches!(&annots[0], MaybeRef::NotRef(Object::Null(_))));
    let square = annotations(&out, 0)
        .filter_iter::<Dict<'_>>()
        .next()
        .unwrap();
    assert!(square.get::<Null>(POPUP).is_some());
    assert!(square.get_ref(POPUP).is_none());
}

#[test]
fn annotations_that_refer_to_each_other_are_copied_once() {
    let source = two_pages(
        "5 0 R",
        &[
            "[6 0 R 7 0 R]",
            "<< /Type /Annot /Subtype /Text /Rect [10 10 50 50] /Popup 7 0 R /IRT 6 0 R >>",
            "<< /Type /Annot /Subtype /Popup /Rect [60 10 90 50] /Parent 6 0 R >>",
        ],
    );
    let out = extracted(
        &source,
        &[ExtractionQuery::Page(0), ExtractionQuery::Page(0)],
    );

    assert_eq!(count(&out, b"Annot"), 2);
    assert_eq!(count(&out, b"Page"), 2);
    for page in 0..2 {
        let refs: Vec<_> = annotations(&out, page)
            .raw_iter()
            .map(|item| match item {
                MaybeRef::Ref(r) => r,
                MaybeRef::NotRef(o) => panic!("{o:?} is not a reference"),
            })
            .collect::<Vec<ObjRef>>();
        let annots: Vec<_> = annotations(&out, page).iter::<Dict<'_>>().collect();
        assert_eq!(annots[0].get_ref(POPUP), Some(refs[1]));
        assert_eq!(annots[0].get_ref(b"IRT".as_slice()), Some(refs[0]));
        assert_eq!(annots[1].get_ref(PARENT), Some(refs[0]));
    }
}

#[test]
fn an_xobject_has_no_annotations() {
    let source = two_pages(
        "[5 0 R]",
        &["<< /Type /Annot /Subtype /Square /Rect [10 10 50 50] /P 3 0 R >>"],
    );
    let mut next = Ref::new(1);
    let result = extract(
        &source,
        &mut || next.bump(),
        ChunkSettings::default(),
        &[ExtractionQuery::XObject(0)],
    )
    .unwrap();
    let written = String::from_utf8_lossy(result.chunk.as_bytes());
    assert!(written.contains("/Form"));
    assert!(!written.contains("/Annot"));
}
