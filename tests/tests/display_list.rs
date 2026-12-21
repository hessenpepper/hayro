//! The display list (`signalpath` branch): a replay draws exactly what rendering the same
//! region directly draws, pixel for pixel, for a whole page and for an offset tile.

use crate::fonts::interpreter_settings;
use crate::harness::runner::{Outcome, Test};
use crate::render::try_load_pdf;
use hayro::hayro_interpret::util::RectExt;
use hayro::kurbo::{Affine, Rect};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{DisplayList, render_region};
use hayro_syntax::Pdf;
use hayro_syntax::page::Page;
use std::cell::Cell;

/// Committed PDFs covering text (TrueType, Type 1, CFF, CID), stroke styles, clips, an
/// inline image and a drawing. None of them needs a fallback, so the replay is compared, not
/// a direct render with itself (`replay_matches_direct` fails a page that falls back).
const FILES: &[&str] = &[
    "pdfs/custom/font_truetype_1.pdf",
    "pdfs/custom/font_type1_1.pdf",
    "pdfs/custom/font_type1_cff_1.pdf",
    "pdfs/custom/font_cid_1.pdf",
    "pdfs/custom/pdftc_900k_0156_page_2.pdf",
    "pdfs/custom/stroke_properties.pdf",
    "pdfs/custom/clip_path_nested.pdf",
    "pdfs/custom/image_inline_2.pdf",
    "pdfs/custom/integration_diagram.pdf",
];

pub(crate) fn tests() -> Vec<Test> {
    FILES
        .iter()
        .map(|&file| {
            let stem = file
                .rsplit('/')
                .next()
                .and_then(|name| name.strip_suffix(".pdf"))
                .unwrap_or(file);
            Test::new(
                format!("display_list::{stem}"),
                vec![file.to_string()],
                move || match try_load_pdf(file, "") {
                    Ok(pdf) => replay_matches_direct(&pdf, &[]),
                    Err(err) => Outcome::Failed(err),
                },
            )
        })
        .chain([
            Test::new("display_list::dashed_paths", vec![], || {
                generated(dashed_paths(), &[])
            }),
            Test::new("display_list::miter_tip_and_square_cap", vec![], || {
                // Each tile starts just past what a box padded by half the line width
                // reaches, and holds part of the miter's tip or the cap's corner.
                generated(
                    miter_tip_and_square_cap(),
                    &[
                        ("miter tip", (3.0, 444.0, 210.0, 48, 48)),
                        ("square cap corner", (3.0, 765.0, 126.0, 48, 48)),
                    ],
                )
            }),
            Test::new("display_list::hairline_and_skewed_strokes", vec![], || {
                // Each tile starts past what a box or a reach that ignored the named thing
                // would keep.
                generated(
                    hairline_and_skewed_strokes(),
                    &[
                        ("minimum width", (1.0, 143.0, 54.0, 48, 48)),
                        ("skewed cap", (3.0, 502.0, 366.0, 48, 48)),
                        ("skewed minimum width", (1.0, 204.0, 176.0, 48, 48)),
                    ],
                )
            }),
            Test::new(
                "display_list::transparency_groups",
                vec![],
                transparency_groups_match,
            ),
            Test::new("display_list::images", vec![], || generated(images(), &[])),
            Test::new("display_list::stroked_text_and_even_odd", vec![], || {
                generated(stroked_text_and_even_odd(), &[])
            }),
            Test::unit("display_list::fallbacks", fallbacks),
            Test::unit("display_list::canceling", canceling),
            Test::unit("display_list::concurrent_replays", concurrent_replays),
        ])
        .collect()
}

/// A region to compare: the scale from the recording's units to pixels, the region's top
/// left corner in pixels, and its width and height.
type Region = (f64, f64, f64, u16, u16);

fn generated(bytes: Vec<u8>, extra: &[(&str, Region)]) -> Outcome {
    match Pdf::new(bytes) {
        Ok(pdf) => replay_matches_direct(&pdf, extra),
        Err(err) => Outcome::Failed(format!("couldn't load the generated PDF: {err:?}")),
    }
}

/// A one-page PDF of `width` by `height` points drawing `content`.
fn one_page(width: f32, height: f32, content: &[u8]) -> Vec<u8> {
    use pdf_writer::{Finish, Rect, Ref};

    let (catalog, tree, page, contents) = (Ref::new(1), Ref::new(2), Ref::new(3), Ref::new(4));
    let mut pdf = pdf_writer::Pdf::new();
    pdf.catalog(catalog).pages(tree);
    pdf.pages(tree).kids([page]).count(1);
    let mut p = pdf.page(page);
    p.media_box(Rect::new(0.0, 0.0, width, height));
    p.parent(tree);
    p.contents(contents);
    p.finish();
    pdf.stream(contents, content);
    pdf.finish()
}

/// On a 300 × 120 page: a 4-wide closed path with a sharp miter join (limit 10) whose tip
/// reaches 16.8 past the vertex at (140, 42), and a 40-wide square-capped diagonal whose
/// cap corner reaches 28.3 past its end (230, 70) in x, more than its miter limit of 1 gives.
fn miter_tip_and_square_cap() -> Vec<u8> {
    use pdf_writer::Content;
    use pdf_writer::types::{LineCapStyle, LineJoinStyle};

    let mut content = Content::new();
    content.set_stroke_rgb(0.1, 0.1, 0.1);
    content
        .set_line_width(4.0)
        .set_line_cap(LineCapStyle::ButtCap)
        .set_line_join(LineJoinStyle::MiterJoin)
        .set_miter_limit(10.0);
    content
        .move_to(40.0, 30.0)
        .line_to(140.0, 42.0)
        .line_to(40.0, 54.0)
        .close_and_stroke();
    content
        .set_line_width(40.0)
        .set_miter_limit(1.0)
        .set_line_cap(LineCapStyle::ProjectingSquareCap);
    content.move_to(180.0, 20.0).line_to(230.0, 70.0).stroke();
    one_page(300.0, 120.0, &content.finish())
}

/// On a 300 × 220 page, strokes whose reach past the path is not half their width times the
/// longest column of the matrix:
///
/// - a zero-width closed path, drawn one pixel wide, whose miter tip reaches 4.2 pixels past
///   the vertex at (139.9, 142);
/// - under a matrix whose columns both point along x, a 20-wide square-capped line whose cap
///   corner reaches 20 past its end at x = 150, where the longest column is 1.005 long;
/// - under a milder such matrix, a zero-width path with miter limit 100, whose tip reaches
///   about 59 pixels past the vertex at (150, 20).
fn hairline_and_skewed_strokes() -> Vec<u8> {
    one_page(
        300.0,
        220.0,
        b"0.1 G 10 M 0 w 39.9 130 m 139.9 142 l 39.9 154 l s \
          q 1 M 2 J 20 w 1 0.1 1 -0.1 100 80 cm 0 0 m 50 0 l S Q \
          q 100 M 0 w 1 0.5 1 -0.5 150 20 cm \
          0 0 m -71.5 -70 l -70 -71.5 l s Q",
    )
}

/// A page of dashed strokes: a closed rectangle (`re`), a closed four-sided path drawn the
/// other way from another corner, a curve, a sub-pixel dash period and a filled rectangle.
fn dashed_paths() -> Vec<u8> {
    use pdf_writer::Content;

    let mut content = Content::new();
    content.set_stroke_rgb(0.8, 0.1, 0.1).set_line_width(2.0);
    content.set_dash_pattern([6.0, 3.0], 1.0);
    content.rect(20.0, 20.0, 160.0, 70.0).stroke();
    content.set_dash_pattern([9.0, 2.0, 1.0, 2.0], 4.0);
    content
        .move_to(180.0, 110.0)
        .line_to(20.0, 110.0)
        .line_to(20.0, 180.0)
        .line_to(180.0, 180.0)
        .close_and_stroke();
    content.set_dash_pattern([4.0], 0.0);
    content
        .move_to(30.0, 130.0)
        .cubic_to(60.0, 175.0, 140.0, 85.0, 170.0, 130.0)
        .stroke();
    content.set_dash_pattern([0.02, 0.02], 0.0);
    content.move_to(30.0, 100.0).line_to(170.0, 100.0).stroke();
    content.set_fill_rgb(0.1, 0.3, 0.8);
    content.rect(90.0, 40.0, 30.0, 30.0).fill_nonzero();
    one_page(200.0, 200.0, &content.finish())
}

/// A one-page PDF of 200 by 200 points drawing `content`, whose page has `resources`.
/// `objects` are numbered from 5, each a whole object (a dictionary, or a stream).
fn page_with(resources: &str, content: &str, objects: &[String]) -> Vec<u8> {
    let mut all = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R \
             /Resources << {resources} >> >>"
        ),
        stream("", content),
    ];
    all.extend_from_slice(objects);

    let mut pdf = "%PDF-1.7\n".to_string();
    let mut offsets = vec![];
    for (index, object) in all.iter().enumerate() {
        offsets.push(pdf.len());
        pdf += &format!("{} 0 obj\n{object}\nendobj\n", index + 1);
    }
    let (xref, size) = (pdf.len(), all.len() + 1);
    pdf += &format!("xref\n0 {size}\n0000000000 65535 f \n");
    for offset in offsets {
        pdf += &format!("{offset:010} 00000 n \n");
    }
    pdf += &format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF");
    pdf.into_bytes()
}

fn stream(entries: &str, data: &str) -> String {
    format!(
        "<< /Length {} {entries} >>\nstream\n{data}\nendstream",
        data.len()
    )
}

/// A form of the page's size that is a transparency group with `flags`.
fn group(flags: &str, resources: &str, content: &str) -> String {
    stream(
        &format!(
            "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << {resources} >> \
             /Group << /S /Transparency /CS /DeviceRGB {flags} >>"
        ),
        content,
    )
}

/// Pages that draw three overlapping rectangles, half transparent and multiplied, in a group
/// that is itself half transparent and multiplied, over a yellow half page: the group with
/// each pair of the isolated and knockout flags, and a group that holds two of those.
fn transparency_groups() -> Vec<Vec<u8>> {
    let state = "/ExtGState << /H 5 0 R >>";
    let drawing = "/H gs 1 0 0 rg 30 30 80 80 re f 0 1 0 rg 60 60 80 80 re f \
                   0 0 1 RG 12 w 90 45 40 110 re S";
    let objects = [
        "<< /Type /ExtGState /ca 0.5 /CA 0.5 /BM /Multiply >>".to_string(),
        group("/I false /K false", state, drawing),
        group("/I true /K false", state, drawing),
        group("/I false /K true", state, drawing),
        group("/I true /K true", state, drawing),
        group(
            "/I true /K true",
            "/ExtGState << /H 5 0 R >> /XObject << /G7 7 0 R /G8 8 0 R >>",
            "/H gs 0.6 0 0 0.6 0 0 cm /G7 Do 1 0 0 1 90 90 cm /G8 Do",
        ),
    ];
    (6..=10)
        .map(|id| {
            page_with(
                &format!("/ExtGState << /H 5 0 R >> /XObject << /G {id} 0 R >>"),
                "1 1 0 rg 0 0 100 200 re f /H gs /G Do",
                &objects,
            )
        })
        .collect()
}

/// A replay draws what a direct render draws with groups of every kind, and the region drawn
/// inside the group is neither the paper nor the yellow, so the group did draw.
fn transparency_groups_match() -> Outcome {
    for (index, bytes) in transparency_groups().into_iter().enumerate() {
        let inside = ("inside the group", (3.0, 200.0, 200.0, 64, 64));
        match generated(bytes, &[inside]) {
            Outcome::Passed => {}
            Outcome::Failed(why) => return Outcome::Failed(format!("group {index}: {why}")),
            other => return other,
        }
    }
    Outcome::Passed
}

/// Hexadecimal samples of an image: `count` bytes that vary along rows and columns.
fn samples(count: usize) -> String {
    (0..count)
        .map(|i| format!("{:02x}", (i * 37 + i / 7 * 11) % 256))
        .collect::<String>()
        + ">"
}

/// Images the list decodes: enlarged and reduced ones, in color and in gray, interpolated,
/// with an alpha channel of their own size and of another, and a stencil painted half
/// transparent and multiplied.
fn images() -> Vec<u8> {
    let image = |entries: &str, count| {
        stream(
            &format!("/Type /XObject /Subtype /Image /Filter /ASCIIHexDecode {entries}"),
            &samples(count),
        )
    };
    page_with(
        "/ExtGState << /H 5 0 R >> /XObject << /Small 6 0 R /Large 7 0 R /Masked 8 0 R \
         /Uneven 9 0 R /Stencil 12 0 R >>",
        "q 80 0 0 80 10 10 cm /Small Do Q q 30 0 0 30 110 10 cm /Large Do Q \
         q 0.8 0.9 1 rg 0 100 200 100 re f Q \
         q 24 0 0 24 10 120 cm /Masked Do Q q 60 0 0 50 60 120 cm /Uneven Do Q \
         q /H gs 1 0 0 rg 60 0 0 60 130 110 cm /Stencil Do Q",
        &[
            "<< /Type /ExtGState /ca 0.5 /BM /Multiply >>".to_string(),
            image(
                "/Width 5 /Height 4 /BitsPerComponent 8 /ColorSpace /DeviceRGB",
                60,
            ),
            image(
                "/Width 90 /Height 70 /BitsPerComponent 8 /ColorSpace /DeviceGray \
                 /Interpolate true",
                6300,
            ),
            image(
                "/Width 60 /Height 60 /BitsPerComponent 8 /ColorSpace /DeviceRGB \
                 /SMask 10 0 R",
                10800,
            ),
            image(
                "/Width 20 /Height 10 /BitsPerComponent 8 /ColorSpace /DeviceRGB \
                 /SMask 11 0 R",
                600,
            ),
            image(
                "/Width 60 /Height 60 /BitsPerComponent 8 /ColorSpace /DeviceGray",
                3600,
            ),
            image(
                "/Width 7 /Height 9 /BitsPerComponent 8 /ColorSpace /DeviceGray",
                63,
            ),
            image(
                "/Width 24 /Height 16 /BitsPerComponent 1 /ImageMask true",
                48,
            ),
        ],
    )
}

/// Text stroked, and filled then stroked, with a line thinner than the least width text is
/// stroked at and with a thick one; and stars whose middles the even-odd rule leaves empty
/// and the non-zero rule doesn't, filled, filled and stroked, and as a clip.
fn stroked_text_and_even_odd() -> Vec<u8> {
    let star = |x: i32, y: i32| {
        let points = [(30, 60), (48, 5), (1, 39), (59, 39), (12, 5)];
        let [first, rest @ ..] = points.map(|(px, py)| format!("{} {}", x + px, y + py));
        format!("{first} m {} l h", rest.join(" l "))
    };
    page_with(
        "/Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>",
        &format!(
            "0.1 0.2 0.7 RG 0.9 0.6 0.1 rg BT /F 40 Tf \
             1 Tr 0.05 w 5 160 Td (Rag) Tj 3 w 95 0 Td (Rag) Tj \
             2 Tr 0.05 w -95 -45 Td (Bow) Tj 3 w 95 0 Td (Bow) Tj ET \
             1 w {} f* {} B* q {} W* n 0 0.5 0.3 rg 130 0 70 80 re f Q",
            star(5, 10),
            star(68, 10),
            star(135, 10)
        ),
        &[],
    )
}

/// The page's list, and the transform from the page to the list's space: un-rotated points,
/// y down from the top of the crop box, as Signal Path records.
fn recorded(page: &Page<'_>) -> (DisplayList, Affine) {
    let crop = page.intersected_crop_box().to_kurbo();
    let to_space = Affine::new([1.0, 0.0, 0.0, -1.0, -crop.x0, crop.y1]);
    let bounds = Rect::new(0.0, 0.0, crop.width(), crop.height());
    let list = DisplayList::record(page, &interpreter_settings(), to_space, bounds);
    (list, to_space)
}

/// What a list can't hold makes it fall back, for the reason named, and its replay is then a
/// direct render.
fn fallbacks() {
    let mask = "<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G 6 0 R >> >>";
    let gray = group("", "", "0.5 g 20 20 160 160 re f");
    let shading = "<< /Type /Pattern /PatternType 2 /Shading << /ShadingType 2 \
                   /ColorSpace /DeviceRGB /Coords [0 0 200 0] /Function << /FunctionType 2 \
                   /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >> >>";
    let stencil = stream(
        "/Type /XObject /Subtype /Image /Width 8 /Height 2 /BitsPerComponent 1 \
         /ImageMask true /Filter /ASCIIHexDecode",
        "a55a>",
    );
    let square = stream("", "1000 0 0 0 1000 1000 d1 0 0 800 800 re f");
    let type3 = "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] \
                 /FontMatrix [0.001 0 0 0.001 0 0] /CharProcs << /a 6 0 R >> \
                 /Encoding << /Type /Encoding /Differences [97 /a] >> /FirstChar 97 \
                 /LastChar 97 /Widths [1000] >>";
    let state = "/ExtGState << /M 5 0 R >>";
    let form = "/ExtGState << /M 5 0 R >> /XObject << /X 7 0 R >>";
    let solid = || group("", "", "1 0 0 rg 10 10 150 150 re f");
    let image = || {
        stream(
            "/Type /XObject /Subtype /Image /Width 2 /Height 1 /BitsPerComponent 8 \
             /ColorSpace /DeviceGray /Filter /ASCIIHexDecode",
            "2080>",
        )
    };

    let cases = [
        (
            "a pattern paint",
            page_with(
                "/Pattern << /P 5 0 R >>",
                "/Pattern cs /P scn 10 10 150 150 re f",
                &[shading.to_string()],
            ),
        ),
        (
            "a soft mask",
            page_with(
                state,
                "/M gs 1 0 0 rg 10 10 150 150 re f",
                &[mask.to_string(), gray.clone()],
            ),
        ),
        (
            "a group with a soft mask",
            page_with(
                form,
                "/M gs /X Do",
                &[mask.to_string(), gray.clone(), solid()],
            ),
        ),
        // The interpreter draws an image in a group, which carries the mask.
        (
            "a group with a soft mask",
            page_with(
                form,
                "/M gs 150 0 0 150 10 10 cm /X Do",
                &[mask.to_string(), gray, image()],
            ),
        ),
        (
            "a stencil image painted with a pattern",
            page_with(
                "/Pattern << /P 5 0 R >> /XObject << /X 6 0 R >>",
                "/Pattern cs /P scn 150 0 0 150 10 10 cm /X Do",
                &[shading.to_string(), stencil],
            ),
        ),
        (
            "a Type 3 glyph",
            page_with(
                "/Font << /F 5 0 R >>",
                "BT /F 100 Tf 10 10 Td (a) Tj ET",
                &[type3.to_string(), square],
            ),
        ),
    ];
    let settings = interpreter_settings();
    for (reason, bytes) in cases {
        let pdf = Pdf::new(bytes).unwrap();
        let page = &pdf.pages()[0];
        let (list, to_space) = recorded(page);
        assert_eq!(list.fallback(), Some(reason));
        assert!(list.is_empty(), "{reason}: the list holds nothing");

        let transform = Affine::translate((-30.0, -140.0)) * Affine::scale(1.5);
        let replayed = list
            .replay(page, &settings, transform, 160, 160, WHITE, &|| false)
            .unwrap();
        let direct = render_region(
            page,
            &settings,
            transform * to_space,
            160,
            160,
            WHITE,
            &|| false,
        )
        .unwrap();
        assert_eq!(replayed.data_as_u8_slice(), direct.data_as_u8_slice());
        assert!(
            direct.data_as_u8_slice().chunks(4).any(|p| p != [255; 4]),
            "{reason}: renders blank"
        );
        assert!(
            list.replay(page, &settings, transform, 160, 160, WHITE, &|| true)
                .is_none(),
            "{reason}: canceled"
        );
    }
}

/// 3,000 squares, more than a replay draws between two questions whether to stop.
fn many_squares() -> Vec<u8> {
    let mut content = String::new();
    for i in 0..3000 {
        content += &format!(
            "0.{} 0.2 0.6 rg {} {} 2 2 re f ",
            i % 10,
            i % 60 * 3 + 5,
            i / 60 * 3 + 5
        );
    }
    page_with("", &content, &[])
}

/// A replay and a direct render give nothing when canceled before they start or on the way,
/// and the same list and page then draw in full, as an uncanceled render of a fresh one does.
fn canceling() {
    let settings = interpreter_settings();
    let bytes = many_squares();
    let fresh = Pdf::new(bytes.clone()).unwrap();
    let pdf = Pdf::new(bytes).unwrap();
    let page = &pdf.pages()[0];
    let (list, to_space) = recorded(page);
    let replay = |cancelled: &dyn Fn() -> bool| {
        list.replay(
            page,
            &settings,
            Affine::IDENTITY,
            200,
            200,
            WHITE,
            cancelled,
        )
    };
    let direct = |page, cancelled: &dyn Fn() -> bool| {
        render_region(page, &settings, to_space, 200, 200, WHITE, cancelled)
    };

    // The first question comes before anything is drawn; `true` is given to question `at`.
    let asked = Cell::new(0);
    let cancel_at = |at| {
        asked.set(0);
        let asked = &asked;
        move || {
            asked.set(asked.get() + 1);
            asked.get() == at
        }
    };
    for at in [1, 3] {
        assert!(replay(&cancel_at(at)).is_none(), "replay, question {at}");
        assert_eq!(asked.get(), at, "the replay stopped where it was told to");
    }
    for at in [1, 1500] {
        assert!(direct(page, &cancel_at(at)).is_none(), "direct, call {at}");
        assert_eq!(asked.get(), at, "the direct render drew nothing more");
    }

    let whole = direct(&fresh.pages()[0], &|| false).unwrap();
    assert!(whole.data_as_u8_slice().chunks(4).any(|p| p != [255; 4]));
    for (name, again) in [
        ("replay", replay(&cancel_at(0))),
        ("direct", direct(page, &cancel_at(0))),
    ] {
        assert!(
            again.unwrap().data_as_u8_slice() == whole.data_as_u8_slice(),
            "{name} after canceling"
        );
    }
}

/// Eight threads replay one list at once, each its own offset region, as an application's
/// tiles do. Each gets what a direct render of its region gives, however they interleave.
fn concurrent_replays() {
    let settings = interpreter_settings();
    let bytes = images();
    let pdf = Pdf::new(bytes).unwrap();
    let page = &pdf.pages()[0];
    let (list, to_space) = recorded(page);
    let start = std::sync::Barrier::new(8);

    std::thread::scope(|scope| {
        for i in 0..8 {
            let (list, settings, start) = (&list, &settings, &start);
            scope.spawn(move || {
                let transform = Affine::translate((-60.5 * f64::from(i), -31.25 * f64::from(i)))
                    * Affine::scale(3.0);
                let direct = render_region(
                    page,
                    settings,
                    transform * to_space,
                    128,
                    128,
                    WHITE,
                    &|| false,
                )
                .unwrap();
                start.wait();
                for _ in 0..4 {
                    let replayed = list
                        .replay(page, settings, transform, 128, 128, WHITE, &|| false)
                        .unwrap();
                    assert!(
                        replayed.data_as_u8_slice() == direct.data_as_u8_slice(),
                        "region {i} differs"
                    );
                }
            });
        }
    });
}

/// Replays every page for the whole page, an offset tile and the `extra` regions, and
/// compares each with `render_region`, byte for byte. Fails a page that falls back, a whole
/// page that renders blank, and an extra region the direct render leaves blank (it would
/// prove nothing).
fn replay_matches_direct(pdf: &Pdf, extra: &[(&str, Region)]) -> Outcome {
    let settings = interpreter_settings();
    let never = || false;

    for (index, page) in pdf.pages().iter().enumerate() {
        let crop = page.intersected_crop_box().to_kurbo();
        let (list, to_space) = recorded(page);
        if let Some(why) = list.fallback() {
            return Outcome::Failed(format!("page {index} falls back: {why}"));
        }

        let whole = (
            1.5,
            0.0,
            0.0,
            (crop.width() * 1.5).ceil() as u16,
            (crop.height() * 1.5).ceil() as u16,
        );
        let tile = (3.0, 37.25, 53.5, 128, 96);
        let regions = [("whole page", whole), ("tile", tile)];
        for (i, &(name, (scale, x, y, width, height))) in regions.iter().chain(extra).enumerate() {
            let transform = Affine::translate((-x, -y)) * Affine::scale(scale);
            let replayed = list
                .replay(page, &settings, transform, width, height, WHITE, &never)
                .expect("not canceled");
            let direct = render_region(
                page,
                &settings,
                transform * to_space,
                width,
                height,
                WHITE,
                &never,
            )
            .expect("not canceled");
            let (a, b) = (replayed.data_as_u8_slice(), direct.data_as_u8_slice());
            if a != b {
                let differing = a.chunks(4).zip(b.chunks(4)).filter(|(p, q)| p != q).count();
                return Outcome::Failed(format!(
                    "page {index}, {name}: {differing} pixels differ between the replay and \
                     the direct render"
                ));
            }
            // Every region but the offset tile (index 1) must show something.
            if i != 1 && b.chunks(4).all(|p| p == [255, 255, 255, 255]) {
                return Outcome::Failed(format!("page {index}, {name}: renders blank"));
            }
        }
    }

    Outcome::Passed
}
