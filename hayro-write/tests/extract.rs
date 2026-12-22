//! Extracting pages with annotations, and references that cannot be copied as they are.

use hayro_syntax::Pdf;
use hayro_syntax::object::dict::keys::{ANNOTS, CONTENTS, DEST, P, PARENT, POPUP, SUBTYPE, TYPE};
use hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Null, Number, ObjRef, Object, ObjectIdentifier, Stream,
};
use hayro_write::{
    ChunkSettings, ExtractionError, ExtractionQuery, Unreadable, UnreadablePart, extract,
};
use pdf_writer::Ref;

/// A PDF of `objects`, numbered from 1 (the catalog), with a correct cross-reference table.
fn pdf(objects: &[&str]) -> Pdf {
    Pdf::new(pdf_text(objects).into_bytes()).unwrap()
}

fn pdf_text(objects: &[&str]) -> String {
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
    out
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

/// What extracting the first page as `query` says of the array it can't copy, or the chunk.
fn refusal(source: &Pdf, query: ExtractionQuery) -> Result<String, Unreadable> {
    let mut next = Ref::new(1);
    match extract(
        source,
        &mut || next.bump(),
        ChunkSettings::default(),
        &[query],
    ) {
        Ok(result) => Ok(String::from_utf8_lossy(result.chunk.as_bytes()).into_owned()),
        Err(ExtractionError::Unreadable(what)) => Err(what),
        Err(e) => panic!("{e}"),
    }
}

/// An array with an item that can't be read fails the extraction, wherever the array is: the
/// caller gets the object's number and no chunk.
#[test]
fn an_array_with_an_unreadable_item_is_refused() {
    let page = ExtractionQuery::Page(0);
    let bad = |object, index| {
        Err(Unreadable {
            object: Some(ObjectIdentifier::new(object, 0)),
            part: UnreadablePart::Item(index),
        })
    };

    // In the page itself, in an object it refers to, and nested in that object.
    let square = "<< /Type /Annot /Subtype /Square /Rect [10 10 50 50] >>";
    let direct = two_pages("[5 0 R --1 5 0 R]", &[square]);
    assert_eq!(refusal(&direct, page), bad(3, 1));
    let indirect = two_pages("5 0 R", &["[6 0 R --1 6 0 R]", square]);
    assert_eq!(refusal(&indirect, page), bad(5, 1));
    let nested = two_pages(
        "[5 0 R]",
        &["<< /Type /Annot /Subtype /Ink /BS << /D [[1 2] [3 --1 4]] >> >>"],
    );
    assert_eq!(refusal(&nested, page), bad(5, 1));

    // A stream's dictionary, and the filters left once the crypt filter is taken off.
    let stream = |entries: &str| {
        two_pages(
            "[5 0 R]",
            &[&format!("<< /Length 1 {entries} >>\nstream\nx\nendstream")],
        )
    };
    assert_eq!(refusal(&stream("/M [1 --1 2]"), page), bad(5, 1));
    assert_eq!(
        refusal(
            &stream("/Filter [/Crypt /ASCIIHexDecode] /DecodeParms [null --1 null]"),
            page
        ),
        bad(5, 1)
    );

    let copied = refusal(&two_pages("[5 0 R -1 5 0 R]", &[square]), page).unwrap();
    assert!(copied.contains("/Rect [10 10 50 50]"), "{copied}");

    assert_eq!(
        bad(3, 1).map_err(|e: Unreadable| ExtractionError::from(e).to_string()),
        Err::<String, _>("item 2 of an array in object 3 0 can't be read".to_string())
    );
}

/// The page's contents, resources and `/Group` are copied by the same rule for both queries.
#[test]
fn an_unreadable_item_in_the_page_is_refused_for_both_queries() {
    for entry in [
        "/Contents [4 0 R --1 4 0 R]",
        "/Resources << /ColorSpace << /C [/Indexed --1 1 <00>] >> >>",
        "/Group << /S /Transparency /CS [/Indexed --1 1 <00>] >>",
    ] {
        let first = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] {entry} >>");
        let source = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            &first,
            "<< /Length 3 >>\nstream\n1 w\nendstream",
        ]);
        for query in [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)] {
            let what = refusal(&source, query).unwrap_err();
            assert_eq!(what.object, Some(ObjectIdentifier::new(3, 0)), "{entry}");
            assert_eq!(what.part, UnreadablePart::Item(1), "{entry}");
        }
    }
}

/// A PDF whose one page (object 3) has `page`, whose page tree root (object 2) has `root`;
/// `rest` follows from object 4.
fn one_page(root: &str, page: &str, rest: &[&str]) -> Pdf {
    let root = format!("<< /Type /Pages /Kids [3 0 R] /Count 1 {root} >>");
    let page = format!("<< /Type /Page /Parent 2 0 R {page} >>");
    let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>", &root, &page];
    objects.extend(rest);
    pdf(&objects)
}

fn unreadable_object(object: u32) -> Unreadable {
    Unreadable {
        object: Some(ObjectIdentifier::new(object, 0)),
        part: UnreadablePart::Whole,
    }
}

fn unreadable_entry(object: u32, key: &str) -> Unreadable {
    Unreadable {
        object: Some(ObjectIdentifier::new(object, 0)),
        part: UnreadablePart::Entry(key.into()),
    }
}

/// A dictionary value that can't be read fails the extraction, wherever the dictionary is.
#[test]
fn a_dictionary_with_an_unreadable_value_is_refused() {
    let page = ExtractionQuery::Page(0);
    let square =
        |entries: &str| two_pages("[5 0 R]", &[&format!("<< /Subtype /Square {entries} >>")]);

    assert_eq!(
        refusal(&square("/F --1 /T (a)"), page),
        Err(unreadable_entry(5, "F"))
    );
    assert_eq!(
        refusal(&square("/BS [<< /W --1 >>]"), page),
        Err(unreadable_entry(5, "W"))
    );
    let stream =
        "<< /Length 1 /Filter [/Crypt /ASCIIHexDecode] /DecodeParms --1 >>\nstream\nx\nendstream";
    assert_eq!(
        refusal(&two_pages("[5 0 R]", &[stream]), page),
        Err(unreadable_entry(5, "DecodeParms"))
    );
    assert_eq!(
        refusal(&two_pages("--1", &[]), page),
        Err(unreadable_entry(3, "Annots"))
    );
    assert_eq!(
        unreadable_entry(5, "F").to_string(),
        "the value of /F in object 5 0 can't be read"
    );

    // `/Metadata` is never copied, so it need not be readable.
    let copied = refusal(&square("/F -1 /Metadata --1"), page).unwrap();
    assert!(copied.contains("/F -1"), "{copied}");
    assert!(!copied.contains("/Metadata"), "{copied}");
}

/// What a page has, or inherits from the page tree, must be readable for both queries. The
/// nearest value counts, so one above it is not looked at.
#[test]
fn a_page_with_an_unreadable_attribute_is_refused_for_both_queries() {
    let queries = [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)];
    for key in ["Resources", "MediaBox", "CropBox", "Rotate"] {
        let bad = format!("/{key} --1");
        for query in queries {
            assert_eq!(
                refusal(&one_page("", &bad, &[]), query),
                Err(unreadable_entry(3, key))
            );
            assert_eq!(
                refusal(&one_page(&bad, "", &[]), query),
                Err(unreadable_entry(2, key))
            );
            assert_eq!(
                refusal(&one_page(&bad, &format!("/{key} null"), &[]), query),
                Err(unreadable_entry(2, key))
            );
        }
    }
    for query in queries {
        for (entry, key) in [
            ("/Group --1", "Group"),
            ("/Contents --1", "Contents"),
            ("/Resources << /Font --1 >>", "Font"),
            ("/Resources << /Font << /F1 --1 >> >>", "F1"),
        ] {
            assert_eq!(
                refusal(&one_page("", entry, &[]), query),
                Err(unreadable_entry(3, key))
            );
        }
        let what = refusal(&one_page("/MediaBox [0 0 --1 100]", "", &[]), query).unwrap_err();
        assert_eq!(what.object, Some(ObjectIdentifier::new(2, 0)));
        assert_eq!(what.part, UnreadablePart::Item(2));

        let own = one_page(
            "/Rotate --1 /MediaBox --1",
            "/Rotate 90 /MediaBox [0 0 9 9]",
            &[],
        );
        assert!(refusal(&own, query).is_ok());
    }
}

/// A reference to an object the file has but that can't be read fails the extraction. One to an
/// object the file doesn't have is null, also when it is the same reference.
#[test]
fn a_reference_to_an_unreadable_object_is_refused() {
    let page = ExtractionQuery::Page(0);
    for body in ["[1.2.3 4]", "<< /A 1.2.3 >>", "--1"] {
        assert_eq!(
            refusal(&two_pages("[5 0 R]", &[body]), page),
            Err(unreadable_object(5)),
            "{body}"
        );
        let through = two_pages("[5 0 R]", &["<< /Subtype /Square /AP 6 0 R >>", body]);
        assert_eq!(refusal(&through, page), Err(unreadable_object(6)), "{body}");
    }
    assert_eq!(unreadable_object(5).to_string(), "object 5 0 can't be read");

    // Absent, of another generation, and an object that is null itself or empty.
    let copied = refusal(&two_pages("[99 0 R 5 1 R]", &["1"]), page).unwrap();
    assert!(copied.contains("[null null]"), "{copied}");
    for null in ["null", ""] {
        assert!(refusal(&two_pages("[5 0 R]", &[null]), page).is_ok());
    }
}

#[test]
fn a_page_that_refers_to_an_unreadable_object_is_refused_for_both_queries() {
    for query in [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)] {
        for entry in [
            "/Resources 4 0 R",
            "/Resources << /Font 4 0 R >>",
            "/MediaBox 4 0 R",
            "/MediaBox [0 0 4 0 R 9]",
            "/CropBox 4 0 R",
            "/Rotate 4 0 R",
            "/Group 4 0 R",
            "/Contents 4 0 R",
        ] {
            assert_eq!(
                refusal(&one_page("", entry, &["[1.2.3 4]"]), query),
                Err(unreadable_object(4)),
                "{entry}"
            );
            assert!(
                refusal(&one_page("", entry, &["null"]), query).is_ok(),
                "{entry}"
            );
        }
    }
}

/// Every content stream of the page must be a stream that decodes; a null one draws nothing.
#[test]
fn a_page_with_unreadable_contents_is_refused_for_both_queries() {
    let good = "<< /Length 3 >>\nstream\n1 w\nendstream";
    let bad = "<< /Length 3 /Filter /ASCIIHexDecode >>\nstream\n1 w\nendstream";
    let image = "<< /Length 3 /Filter /DCTDecode >>\nstream\n1 w\nendstream";
    let stream = |object| Unreadable {
        object: Some(ObjectIdentifier::new(object, 0)),
        part: UnreadablePart::Stream,
    };
    let item = |object, index| Unreadable {
        object: Some(ObjectIdentifier::new(object, 0)),
        part: UnreadablePart::Item(index),
    };
    for query in [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)] {
        for (contents, second, refused) in [
            ("5 0 R", bad, stream(5)),
            ("5 0 R", image, stream(5)),
            ("[4 0 R 5 0 R]", bad, stream(5)),
            ("[4 0 R 7]", good, item(3, 1)),
            ("[4 0 R 5 0 R]", "<< /A 1 >>", item(3, 1)),
            ("5 0 R", "[4 0 R 7]", item(5, 1)),
            ("5 0 R", "<< /A 1 >>", unreadable_entry(3, "Contents")),
        ] {
            let source = one_page("", &format!("/Contents {contents}"), &[good, second]);
            assert_eq!(refusal(&source, query), Err(refused), "{contents} {second}");
        }
        for contents in [
            "",
            "/Contents null",
            "/Contents 99 0 R",
            "/Contents [4 0 R null 99 0 R]",
        ] {
            assert!(
                refusal(&one_page("", contents, &[good]), query).is_ok(),
                "{contents}"
            );
        }
    }
    assert_eq!(
        stream(5).to_string(),
        "the stream in object 5 0 can't be read"
    );

    let source = one_page("", "/Contents [4 0 R null 5 0 R]", &[good, good]);
    let out = extracted(&source, &[ExtractionQuery::Page(0)]);
    assert_eq!(out.pages()[0].page_stream(), Some(b"1 w 1 w ".as_slice()));
}

/// A page tree that can't be read refuses the pages from there on: they may be missing, or have
/// another page's index. Those before it are extracted.
#[test]
fn a_page_after_an_unreadable_page_tree_node_is_refused() {
    let page = "<< /Type /Page /MediaBox [0 0 9 9] /Contents 9 0 R >>";
    // Kids of the root, the nodes from object 5, the pages before the bad node and its object.
    for (kids, nodes, before, object) in [
        ("[3 0 R --1 4 0 R]", vec![], 1, 2),
        ("[3 0 R 5 0 R 4 0 R]", vec!["[1.2.3 4]"], 1, 5),
        ("5 0 R", vec!["[3 0 R --1 4 0 R]"], 1, 5),
        (
            "[5 0 R 4 0 R]",
            vec!["<< /Type /Pages /Kids [3 0 R --1] >>"],
            1,
            5,
        ),
        (
            "[3 0 R 5 0 R 4 0 R]",
            vec!["<< /Type /Pages /Kids --1 >>"],
            1,
            5,
        ),
        (
            "[3 0 R 5 0 R 4 0 R]",
            vec!["<< /Type /Pages /Kids 6 0 R >>", "[1.2.3 4]"],
            1,
            6,
        ),
        // Without the root's kids the pages are found by looking at every object.
        ("--1", vec![], 0, 2),
        ("5 0 R", vec!["[1.2.3 4]"], 0, 2),
        // The same, all readable: two pages.
        ("[3 0 R 5 0 R 4 0 R]", vec!["<< /Type /Pages >>"], 2, 0),
        (
            "[3 0 R null 98 0 R 5 0 R 4 0 R]",
            vec!["<< /Type /Pages /Kids [] >>"],
            2,
            0,
        ),
    ] {
        let root = format!("<< /Type /Pages /Count 2 /Kids {kids} >>");
        let mut objects = vec!["<< /Type /Catalog /Pages 2 0 R >>", &root, page, page];
        objects.extend(&nodes);
        let source = pdf(&objects);
        for index in 0..3 {
            for query in [
                ExtractionQuery::Page(index),
                ExtractionQuery::XObject(index),
            ] {
                let mut next = Ref::new(1);
                let result = extract(
                    &source,
                    &mut || next.bump(),
                    ChunkSettings::default(),
                    &[query],
                );
                let expected = if index < before {
                    None
                } else if object == 0 {
                    Some(ExtractionError::InvalidPageIndex(index))
                } else {
                    Some(ExtractionError::UnreadablePageTree(Some(
                        ObjectIdentifier::new(object, 0),
                    )))
                };
                assert_eq!(result.err(), expected, "{kids} {nodes:?} {index}");
            }
        }
    }

    let unreadable_root = pdf(&["<< /Type /Catalog /Pages 2 0 R >>", "[1.2.3 4]", page]);
    let mut next = Ref::new(1);
    let error = extract(
        &unreadable_root,
        &mut || next.bump(),
        ChunkSettings::default(),
        &[ExtractionQuery::Page(0)],
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "the page tree can't be read at object 2 0"
    );
}

/// The file doesn't have object 5, though its table lists it, at object 7. A reference to it is
/// null, as one to an object that isn't listed either.
#[test]
fn a_reference_to_a_listed_object_that_is_not_in_the_file_is_null() {
    let text = pdf_text(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 9 9] /Annots [5 0 R 4 0 R] /Group 5 0 R >>",
        "<< /Subtype /Square /AP 5 0 R >>",
        "<< /Lost true >>",
    ]);
    let source = Pdf::new(text.replace("\n5 0 obj", "\n7 0 obj").into_bytes()).unwrap();

    let copied = refusal(&source, ExtractionQuery::Page(0)).unwrap();
    assert!(copied.contains("/Annots [null 4 0 R]"), "{copied}");
    assert!(copied.contains("/AP null"), "{copied}");
    assert!(refusal(&source, ExtractionQuery::XObject(0)).is_ok());
}

/// A whole number is copied exactly, or refused if `pdf-writer` can't write it.
#[test]
fn whole_numbers_are_copied_exactly_or_refused() {
    let page = ExtractionQuery::Page(0);
    let ink = |number: &str| two_pages("[5 0 R]", &[&format!("<< /A [{number}] >>")]);

    for number in [
        "2147483647",
        "-2147483647",
        "-7",
        "3000000000",
        "-3000000000",
        "1099511600000",
    ] {
        let out = extracted(&ink(number), &[page]);
        let annot = annotations(&out, 0).iter::<Dict<'_>>().next().unwrap();
        let copied = annot
            .get::<Array<'_>>(b"A")
            .unwrap()
            .iter::<Number>()
            .next()
            .unwrap();
        assert_eq!(copied.as_i64().to_string(), number);
    }

    let refused = |object, number: &str| {
        Err(Unreadable {
            object: Some(ObjectIdentifier::new(object, 0)),
            part: UnreadablePart::Number(number.into()),
        })
    };
    for number in [
        "4294967295",
        "-4294967296",
        "2147483648",
        "9007199254740992",
    ] {
        assert_eq!(refusal(&ink(number), page), refused(5, number));
        // An object of its own, and a direct value in the page.
        assert_eq!(
            refusal(&two_pages("[5 0 R]", &[number]), page),
            refused(5, number)
        );
        assert_eq!(
            refusal(&two_pages(&format!("[{number}]"), &[]), page),
            refused(3, number)
        );
        let resources = one_page(
            "",
            &format!("/Resources << /Font << /F {number} >> >>"),
            &[],
        );
        assert_eq!(refusal(&resources, page), refused(3, number));
    }
    assert!(refusal(&ink("123456789012345678901234567890"), page).is_err());
    assert_eq!(
        refusal(&ink("4294967295"), page).unwrap_err().to_string(),
        "the number 4294967295 in object 5 0 can't be written exactly"
    );
}

/// Flate data as hexadecimal text: `1 w ` in a block, then a last block for `2 w ` that is cut
/// off after two bytes.
const CUT_OFF: &str = "000400fbff31207720010400fbff3220";

/// The same with the second block's length damaged.
const DAMAGED: &str = "000400fbff31207720010400000032207720";

fn hex_flate(data: &str) -> String {
    format!(
        "<< /Length {} /Filter [/ASCIIHexDecode /FlateDecode] /DecodeParms [null null] /Key 7 >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// Damaged Flate data decodes to its start only, so it is copied as it is. A page's streams that
/// have to be joined are decoded for that, so there it is refused.
#[test]
fn damaged_flate_data_is_copied_unchanged_or_refused() {
    let good = "<< /Length 3 >>\nstream\n3 w\nendstream";
    for data in [CUT_OFF, DAMAGED] {
        let bad = hex_flate(data);
        for contents in ["5 0 R", "[5 0 R]", "[null 5 0 R 99 0 R]"] {
            let source = one_page("", &format!("/Contents {contents}"), &[good, &bad]);
            assert!(
                source.pages()[0]
                    .page_stream()
                    .unwrap()
                    .starts_with(b"1 w ")
            );

            let out = extracted(&source, &[ExtractionQuery::Page(0)]);
            let copy = out.pages()[0].raw().get::<Stream<'_>>(CONTENTS).unwrap();
            assert_eq!(copy.raw_data().as_ref(), data.as_bytes(), "{contents}");
            assert_eq!(copy.dict().get::<Number>(b"Key").unwrap().as_i64(), 7);

            let form = refusal(&source, ExtractionQuery::XObject(0)).unwrap();
            assert!(
                form.contains(&format!("stream\n{data}\nendstream")),
                "{form}"
            );
            assert!(
                form.contains("/Filter [/ASCIIHexDecode /FlateDecode]"),
                "{form}"
            );
            assert!(form.contains("/DecodeParms [null null]"), "{form}");
        }

        let joined = one_page("", "/Contents [4 0 R 5 0 R]", &[good, &bad]);
        for query in [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)] {
            let what = refusal(&joined, query).unwrap_err();
            assert_eq!(what.object, Some(ObjectIdentifier::new(5, 0)));
            assert_eq!(what.part, UnreadablePart::Stream);
        }

        let appearance = two_pages("[5 0 R]", &["<< /AP << /N 6 0 R >> >>", &bad]);
        let copied = refusal(&appearance, ExtractionQuery::Page(0)).unwrap();
        assert!(
            copied.contains(&format!("stream\n{data}\nendstream")),
            "{copied}"
        );
    }
}

/// A content stream whose filters or decode parameters can't be read or aren't known reads as
/// not encoded. It is refused, not copied as if what it holds were the page's operators.
#[test]
fn content_with_filters_that_cannot_be_applied_is_refused() {
    let good = "<< /Length 3 >>\nstream\n3 w\nendstream";
    let source = |entries: &str, contents: &str| {
        let middle = format!("<< /Length 7 {entries} >>\nstream\n342077>\nendstream");
        one_page("", &format!("/Contents {contents}"), &[good, &middle, good])
    };
    let queries = [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)];

    for entries in [
        "/Filter --1",
        "/Filter /NoSuchDecode",
        "/Filter 7",
        "/Filter 99 0 R",
        "/Filter [/ASCIIHexDecode /NoSuchDecode]",
        "/Filter [--1 /ASCIIHexDecode]",
        "/Filter [/ASCIIHexDecode null]",
        "/Filter /ASCIIHexDecode /DecodeParms --1",
        "/Filter [/ASCIIHexDecode] /DecodeParms [--1]",
    ] {
        for contents in ["5 0 R", "[4 0 R 5 0 R 6 0 R]"] {
            for query in queries {
                let refused = refusal(&source(entries, contents), query)
                    .expect_err(&format!("{entries} {contents}"));
                assert_eq!(refused.object, Some(ObjectIdentifier::new(5, 0)));
                assert_eq!(refused.part, UnreadablePart::Stream);
            }
        }
    }

    for (entries, content) in [
        ("", "3 w 342077> 3 w "),
        ("/Filter null /DecodeParms null", "3 w 342077> 3 w "),
        ("/Filter []", "3 w 342077> 3 w "),
        ("/Filter /ASCIIHexDecode", "3 w 4 w 3 w "),
        ("/Filter [/AHx] /DecodeParms [null]", "3 w 4 w 3 w "),
    ] {
        let source = source(entries, "[4 0 R 5 0 R 6 0 R]");
        let out = extracted(&source, &queries[..1]);
        let copied = out.pages()[0].page_stream().unwrap().to_vec();
        assert_eq!(String::from_utf8(copied).unwrap(), content, "{entries}");
        assert!(refusal(&source, queries[1]).is_ok(), "{entries}");
    }
}

/// A damaged stream is copied with the filters and parameters it is read with, under whichever
/// keys the source has them, so the copy shows the same start of it.
#[test]
fn a_damaged_stream_is_copied_with_the_filters_it_is_read_with() {
    // `1 w ` and a cut-off block, and `1 w ` as LZW data without its end mark.
    let flate = ("[/ASCIIHexDecode /FlateDecode]", CUT_OFF, "[null null]");
    let lzw = (
        "[/AHx /LZW]",
        "800C44077100>",
        "[null << /EarlyChange 0 >>]",
    );
    for (filters, data, params) in [flate, lzw] {
        for (filter_key, params_key) in
            [("Filter", "DecodeParms"), ("F", "DP"), ("F", "DecodeParms")]
        {
            let stream = format!(
                "<< /Length {} /{filter_key} {filters} /{params_key} {params} >>\nstream\n{data}\nendstream",
                data.len()
            );
            let source = one_page("", "/Contents 4 0 R", &[&stream]);
            let start = source.pages()[0].page_stream().unwrap().to_vec();
            assert!(start.starts_with(b"1 w"), "{start:?}");

            let page = extracted(&source, &[ExtractionQuery::Page(0)]);
            assert_eq!(page.pages()[0].page_stream().unwrap(), start);
            for query in [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)] {
                let copied = refusal(&source, query).unwrap();
                let names = filters
                    .replace("AHx", "ASCIIHexDecode")
                    .replace("LZW]", "LZWDecode]");
                assert!(copied.contains(&format!("/Filter {names}")), "{copied}");
                assert!(
                    copied.contains(&format!("stream\n{data}\nendstream")),
                    "{copied}"
                );
                assert_eq!(copied.contains("/EarlyChange 0"), params.contains("Early"));
                assert_eq!(copied.matches("/DecodeParms").count(), 1, "{copied}");
                assert!(
                    !copied.contains("/F [") && !copied.contains("/DP"),
                    "{copied}"
                );
            }
        }
    }
}

/// Decode parameters a decoder would take the default for, or pass over, are not read in full:
/// the operators that come out are not the page's.
#[test]
fn content_with_decode_parameters_that_cannot_be_read_is_refused() {
    let good = "<< /Length 3 >>\nstream\n3 w\nendstream";
    // `4 w ` as a row of the PNG predictor `Up`, and with a row type there is not.
    let row = "010500faff0234207720>";
    let unknown_row = "010500faff0934207720>";
    let source = |entries: &str, data: &str| {
        let middle = format!(
            "<< /Length {} {entries} >>\nstream\n{data}\nendstream",
            data.len()
        );
        one_page("", "/Contents [4 0 R 5 0 R 6 0 R]", &[good, &middle, good])
    };
    let queries = [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)];
    let filters = "/Filter [/ASCIIHexDecode /FlateDecode]";
    let up = "<< /Predictor 12 /Columns 4 >>";

    let read = source(&format!("{filters} /DecodeParms [null {up}]"), row);
    let out = extracted(&read, &queries[..1]);
    assert_eq!(out.pages()[0].page_stream().unwrap(), b"3 w 4 w  3 w ");
    assert!(refusal(&read, queries[1]).is_ok());

    let all = |params: &str| (format!("{filters} /DecodeParms {params}"), row);
    let one = |params: &str| all(&format!("[null << {params} >>]"));
    for (entries, data) in [
        one("/Predictor --1"),
        one("/Predictor /Up"),
        one("/Predictor 99 0 R"),
        one("/Predictor 12 /Columns --1"),
        one("/Predictor 12 /Columns 4 /Colors (1)"),
        one("/Predictor 12 /Columns 4 /BitsPerComponent --1"),
        one("/Predictor 12 /Columns 4 /EarlyChange --1"),
        one("/Predictor 12 /Columns 4 /EarlyChange /No"),
        one("/Predictor 12 /Columns 4 /Unknown --1"),
        all("[null 12]"),
        // Not one for each filter.
        all(up),
        all(&format!("[null null {up}]")),
        (format!("/Filter /ASCIIHexDecode /DecodeParms [{up}]"), row),
        // Two keys for the same.
        (
            format!("{filters} /DP [null null] /DecodeParms [null {up}]"),
            row,
        ),
        (format!("{filters} /F /ASCIIHexDecode"), row),
        (
            "/Filter [/Crypt /ASCIIHexDecode] /DecodeParms [<< /Name --1 >> null]".into(),
            row,
        ),
        (
            "/Filter [/Crypt /ASCIIHexDecode] /DecodeParms [<< /Name 7 >> null]".into(),
            row,
        ),
        (format!("{filters} /DecodeParms [null {up}]"), unknown_row),
    ] {
        for query in queries {
            let refused = refusal(&source(&entries, data), query).expect_err(&entries);
            assert_eq!(refused.object, Some(ObjectIdentifier::new(5, 0)));
            assert_eq!(refused.part, UnreadablePart::Stream);
        }
    }
}

/// Data that ends before its end mark may lack its last part, whatever the filter. On its own it
/// is copied as it is; to be joined with other streams it would have to be all there.
#[test]
fn content_that_ends_before_its_end_mark_is_copied_unchanged_or_refused() {
    let good = "<< /Length 3 >>\nstream\n3 w\nendstream";
    for (filter, whole, cut_off) in [
        ("[/AHx /LZW]", "800C4407710404>", "800C44077100>"),
        ("[/AHx /RL]", "0331207720033220772080>", "0331207720033220>"),
        ("[/AHx /Fl]", "010400fbff31207720>", "000400fbff31207720>"),
        ("/A85", "0d(Z_~>", "0d(Z_"),
        ("/AHx", "31207720>", "31207720"),
    ] {
        let page = |data: &str, contents: &str| {
            let stream = format!(
                "<< /Length {} /Filter {filter} >>\nstream\n{data}\nendstream",
                data.len()
            );
            one_page("", &format!("/Contents {contents}"), &[good, &stream, good])
        };
        for query in [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)] {
            for contents in ["5 0 R", "[4 0 R 5 0 R 6 0 R]"] {
                let copied = refusal(&page(whole, contents), query);
                assert!(copied.unwrap().contains("/Filter /FlateDecode"), "{filter}");
            }

            let source = page(cut_off, "5 0 R");
            assert!(source.pages()[0].page_stream().unwrap().starts_with(b"1 w"));
            let copied = refusal(&source, query).unwrap();
            assert!(
                copied.contains(&format!("stream\n{cut_off}\nendstream")),
                "{copied}"
            );

            let refused = refusal(&page(cut_off, "[4 0 R 5 0 R 6 0 R]"), query).expect_err(filter);
            assert_eq!(refused.object, Some(ObjectIdentifier::new(5, 0)));
            assert_eq!(refused.part, UnreadablePart::Stream);
        }
    }
}

/// A resource category that is there but can't be read as a dictionary would be left out, with
/// what the page draws by it.
#[test]
fn a_page_with_an_unreadable_resource_category_is_refused_for_both_queries() {
    let content = "<< /Length 8 >>\nstream\n/Logo Do\nendstream";
    let resources = "<< /XObject --1 >>";
    let queries = [ExtractionQuery::Page(0), ExtractionQuery::XObject(0)];
    for query in queries {
        for category in [
            "ExtGState",
            "Shading",
            "Pattern",
            "XObject",
            "ColorSpace",
            "Font",
            "Properties",
        ] {
            for value in ["--1", "7", "[/Logo 4 0 R]"] {
                let entries = format!("/Contents 4 0 R /Resources << /{category} {value} >>");
                assert_eq!(
                    refusal(&one_page("", &entries, &[content]), query),
                    Err(unreadable_entry(3, category)),
                    "{value}"
                );
            }
        }
        let inherited = one_page("/Resources << /XObject 7 >>", "/Contents 4 0 R", &[content]);
        assert_eq!(
            refusal(&inherited, query),
            Err(unreadable_entry(2, "XObject"))
        );
        let referred = one_page(
            "",
            "/Contents 4 0 R /Resources 5 0 R",
            &[content, resources],
        );
        assert_eq!(
            refusal(&referred, query),
            Err(unreadable_entry(5, "XObject"))
        );
        let not_a_dictionary = one_page("", "/Contents 4 0 R /Resources 7", &[content]);
        assert_eq!(
            refusal(&not_a_dictionary, query),
            Err(unreadable_entry(3, "Resources"))
        );

        // Null is as good as absent, and a category that isn't copied can't be missed.
        for readable in [
            "<< /XObject null >>",
            "<< /Font << >> /ProcSet --1 >>",
            "null",
        ] {
            let entries = format!("/Contents 4 0 R /Resources {readable}");
            assert!(
                refusal(&one_page("", &entries, &[content]), query).is_ok(),
                "{readable}"
            );
        }
    }
}

/// A stream that can't be decrypted is refused, not copied as an empty one. One that is empty in
/// the source is copied as that.
#[test]
fn a_stream_that_cannot_be_decrypted_is_refused() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../tests/pdfs/custom/encrypted_aes_128.pdf"
    );
    let encrypted = std::fs::read(path).unwrap();
    // The page's content, object 3. The table's offsets no longer hold after an edit, so it is
    // rebuilt.
    let find = |needle: &[u8]| {
        encrypted
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap()
    };
    let start = find(b"<</Length 160>>stream");
    let end = find(b"endstream");
    let edited = |stream: &[u8], entry: &[u8]| {
        let mut pdf = [&encrypted[..start], stream, &encrypted[end..]].concat();
        let old = b"/Contents 3 0 R";
        let at = pdf.windows(old.len()).position(|w| w == old).unwrap();
        pdf.splice(at..at + old.len(), entry.iter().copied());
        Pdf::new(pdf).unwrap()
    };
    let unknown_filter =
        b"<</Length 32/Filter /Crypt/DecodeParms <</Name /None>>>>stream\r\n0123456789abcdef0123456789abcdef\r\n";
    let too_short = b"<</Length 8>>stream\r\n01234567\r\n";
    let empty = b"<</Length 0>>stream\r\n\r\n";
    let whole = &encrypted[start..end];

    for (query, entry) in [
        (ExtractionQuery::Page(0), b"/Contents 3 0 R".as_slice()),
        (ExtractionQuery::XObject(0), b"/Contents 3 0 R"),
        (ExtractionQuery::Page(0), b"/Contents [3 0 R]"),
        (ExtractionQuery::Page(0), b"/Annots [3 0 R]"),
    ] {
        for stream in [unknown_filter.as_slice(), too_short] {
            let refused = refusal(&edited(stream, entry), query).unwrap_err();
            assert_eq!(refused.object, Some(ObjectIdentifier::new(3, 0)));
            assert_eq!(refused.part, UnreadablePart::Stream);
        }
        for stream in [whole, empty] {
            assert!(refusal(&edited(stream, entry), query).is_ok());
        }
    }

    let out = extracted(
        &edited(whole, b"/Contents 3 0 R"),
        &[ExtractionQuery::Page(0)],
    );
    assert!(
        out.pages()[0]
            .page_stream()
            .unwrap()
            .windows(2)
            .any(|w| w == b"BT")
    );
}
