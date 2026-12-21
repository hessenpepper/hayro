//! What a device receives where this fork differs from upstream (font descriptor metrics,
//! dashed rectangles), and text that only clips.

use hayro_interpret::font::{DescriptorMetrics, Glyph, GlyphRun};
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use hayro_interpret::{
    ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, TransparencyGroup, interpret_page,
};

/// A call a device received, as far as these tests look at it.
#[derive(Debug, PartialEq)]
enum Call {
    Rect(&'static str),
    Path(&'static str, Vec<PathEl>),
    Glyphs(&'static str, Vec<Option<DescriptorMetrics>>),
    /// The clip's bounding box is what is compared.
    Clip(Rect),
    PopClip,
}

#[derive(Default)]
struct Recorder(Vec<Call>);

fn mode(mode: &DrawMode) -> &'static str {
    match mode {
        DrawMode::Fill(_) => "fill",
        DrawMode::Stroke(_) => "stroke",
        DrawMode::Invisible => "invisible",
    }
}

impl<'a> Device<'a> for Recorder {
    fn draw_path(&mut self, path: &BezPath, _: DrawProps<'a>, m: &DrawMode) {
        self.0.push(Call::Path(mode(m), path.elements().to_vec()));
    }
    fn push_clip_path(&mut self, clip: &ClipPath) {
        self.0.push(Call::Clip(clip.path.bounding_box()));
    }
    fn push_transparency_group(&mut self, _: TransparencyGroup<'a>) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, _: DrawProps<'a>, m: &DrawMode) {
        let metrics = run
            .glyphs()
            .iter()
            .map(|glyph| match &**glyph {
                Glyph::Outline(outline) => Some(outline.descriptor_metrics()),
                Glyph::Type3(_) => None,
            })
            .collect();
        self.0.push(Call::Glyphs(mode(m), metrics));
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {
        self.0.push(Call::PopClip);
    }
    fn pop_transparency_group(&mut self) {}
    fn draw_rect(&mut self, _: &Rect, _: DrawProps<'a>, m: &DrawMode) {
        self.0.push(Call::Rect(mode(m)));
    }
}

/// The calls that a 200 by 100 page makes when it draws `content` with the fonts `fonts` (the
/// entries of its `/Font` dictionary).
fn calls(fonts: &str, content: &str) -> Vec<Call> {
    let file = format!(
        "%PDF-1.7\n\
         1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
         2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
         3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100]\n\
         /Resources << /Font << {fonts} >> >> /Contents 4 0 R >> endobj\n\
         4 0 obj << /Length {} >> stream\n{content}\nendstream endobj\n\
         trailer << /Root 1 0 R >>\n%%EOF",
        content.len()
    );
    let pdf = Pdf::new(file.into_bytes()).unwrap();
    let page = &pdf.pages()[0];
    let cache = InterpreterCache::new();
    let mut context = Context::new(
        Affine::IDENTITY,
        Rect::new(0.0, 0.0, 200.0, 100.0),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut device = Recorder::default();
    interpret_page(page, &mut context, &mut device);
    device.0
}

const HELVETICA: &str = "/F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";

/// The page's own calls, without the clip to the page around them.
fn drawn(fonts: &str, content: &str) -> Vec<Call> {
    let mut calls = calls(fonts, content);
    calls.retain(|call| !matches!(call, Call::Clip(_) | Call::PopClip));
    calls
}

#[test]
fn a_dashed_rectangle_keeps_its_first_point_and_direction() {
    let corners = [(180., 80.), (20., 80.), (20., 20.), (180., 20.)].map(Point::from);
    let from_the_right = vec![
        PathEl::MoveTo(corners[0]),
        PathEl::LineTo(corners[1]),
        PathEl::LineTo(corners[2]),
        PathEl::LineTo(corners[3]),
        PathEl::ClosePath,
    ];
    let path = "180 80 m 20 80 l 20 20 l 180 20 l h";

    assert_eq!(
        drawn("", &format!("[20 10] 0 d {path} S")),
        [Call::Path("stroke", from_the_right.clone())]
    );
    assert_eq!(
        drawn("", &format!("[20 10] 0 d {path} B")),
        [
            Call::Rect("fill"),
            Call::Path("stroke", from_the_right.clone())
        ]
    );
    assert_eq!(
        drawn("", &format!("{path} S")),
        [Call::Rect("stroke")],
        "a solid outline looks the same from any corner"
    );

    let [Call::Path("stroke", re)] = &drawn("", "[20 10] 0 d 20 20 160 60 re S")[..] else {
        panic!("a dashed `re` is stroked as a path");
    };
    assert_eq!(re[0], PathEl::MoveTo(Point::new(20., 20.)));
    assert_eq!(re[1], PathEl::LineTo(Point::new(180., 20.)));
}

#[test]
fn descriptor_metrics_reach_the_device() {
    let fonts = "\
        /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /FontDescriptor\n\
        << /Type /FontDescriptor /FontName /Helvetica /Flags 32\n\
        /Ascent 777 /Descent -333 /CapHeight 555 >> >>\n\
        /F2 << /Type /Font /Subtype /Type0 /BaseFont /Helvetica /Encoding /Identity-H\n\
        /DescendantFonts [ << /Type /Font /Subtype /CIDFontType2 /BaseFont /Helvetica\n\
        /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >>\n\
        /FontDescriptor << /Type /FontDescriptor /FontName /Helvetica /Flags 32\n\
        /Ascent 880 /Descent -120 >> >> ] >>\n\
        /F3 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
    let content = "BT /F1 12 Tf 20 70 Td (Ab) Tj ET \
                   BT /F2 12 Tf 20 45 Td <00240025> Tj ET \
                   BT /F3 12 Tf 20 20 Td (C) Tj ET";

    let simple = DescriptorMetrics {
        ascent: Some(777.0),
        descent: Some(-333.0),
        cap_height: Some(555.0),
    };
    let type0 = DescriptorMetrics {
        ascent: Some(880.0),
        descent: Some(-120.0),
        cap_height: None,
    };
    assert_eq!(
        drawn(fonts, content),
        [
            Call::Glyphs("fill", vec![Some(simple); 2]),
            Call::Glyphs("fill", vec![Some(type0); 2]),
            Call::Glyphs("fill", vec![Some(DescriptorMetrics::default())]),
        ]
    );
}

#[test]
fn text_that_only_clips_is_invisible_and_clips() {
    let text = |mode: u8| {
        calls(
            HELVETICA,
            &format!("BT /F1 50 Tf {mode} Tr 20 30 Td (HI) Tj ET 0 0 200 100 re f"),
        )
    };
    let glyphs = |mode| Call::Glyphs(mode, vec![Some(DescriptorMetrics::default()); 2]);

    let clipping = text(7);
    let at = clipping
        .iter()
        .position(|call| *call == glyphs("invisible"))
        .expect("the glyphs reach the device");
    let Call::Clip(clip) = &clipping[at + 1] else {
        panic!("{:?} is not a clip", clipping[at + 1]);
    };
    assert!(clip.x0 > 20.0 && clip.x1 < 80.0, "{clip:?}");
    assert!(
        clip.y0 >= 29.0 && clip.y1 > 60.0 && clip.y1 < 70.0,
        "{clip:?}"
    );
    assert_eq!(clipping[at + 2], Call::Rect("fill"));

    let invisible = text(3);
    let at = invisible
        .iter()
        .position(|call| *call == glyphs("invisible"))
        .unwrap();
    assert_eq!(
        invisible[at + 1],
        Call::Rect("fill"),
        "mode 3 does not clip"
    );

    let filled = text(4);
    assert!(filled.contains(&glyphs("fill")));
    assert!(!filled.contains(&glyphs("invisible")));
}
