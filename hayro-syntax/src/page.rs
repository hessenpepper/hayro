//! Reading the pages of a PDF document.

use crate::content::{TypedIter, UntypedIter};
use crate::object::Array;
use crate::object::Dict;
use crate::object::Name;
use crate::object::Rect;
use crate::object::Stream;
use crate::object::array::CheckedArrayIter;
use crate::object::dict::keys::*;
use crate::object::{MaybeRef, Object, ObjectIdentifier};
use crate::reader::ReaderContext;
use crate::sync::{FxHashSet, OnceLock};
use crate::transform::Transform;
use crate::util::FloatExt;
use crate::xref::XRef;
use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Deref;

/// A structure holding the pages of a PDF document.
pub struct Pages<'a> {
    pages: Vec<Page<'a>>,
    unreadable_node: Option<UnreadableNode>,
    xref: &'a XRef,
}

/// A place in the page tree that can't be read, so pages may be missing from it on.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct UnreadableNode {
    /// The object that can't be read or, for a direct one, the object it is in.
    pub object: Option<ObjectIdentifier>,
    /// How many pages come before it. Those have their right index.
    pub pages_before: usize,
}

impl<'a> Pages<'a> {
    /// Return the xref table (of the document the pages belong to).
    pub fn xref(&self) -> &'a XRef {
        self.xref
    }

    fn new(pages_dict: &Dict<'a>, ctx: &ReaderContext<'a>, xref: &'a XRef) -> Option<Self> {
        let (pages, unreadable_node) = resolve_pages(pages_dict, PagesContext::new(), ctx)?;

        Some(Self {
            pages,
            unreadable_node,
            xref,
        })
    }

    /// The first place in the page tree that can't be read. It is the root for pages that were
    /// found without the tree because of that: they have no order and inherit nothing.
    pub fn unreadable_node(&self) -> Option<UnreadableNode> {
        self.unreadable_node
    }

    fn new_brute_force(ctx: &ReaderContext<'a>, xref: &'a XRef) -> Option<Self> {
        let mut pages = vec![];

        for object in xref.objects() {
            if let Some(dict) = object.into_dict()
                && let Some(page) = Page::new(&dict, &PagesContext::new(), ctx, true)
            {
                pages.push(page);
            }
        }

        if pages.is_empty() {
            return None;
        }

        let root = xref.trailer_data().pages_ref;
        let unreadable = xref.is_unreadable(root)
            || xref
                .get::<Dict<'_>>(root)
                .is_some_and(|root| check_kids(&root, xref).is_err());
        let unreadable_node = unreadable.then_some(UnreadableNode {
            object: Some(root),
            pages_before: 0,
        });

        Some(Self {
            pages,
            unreadable_node,
            xref,
        })
    }
}

impl<'a> Deref for Pages<'a> {
    type Target = [Page<'a>];

    fn deref(&self) -> &Self::Target {
        &self.pages
    }
}

const POINTS_PER_INCH: f64 = 72.0;
const POINTS_PER_MM: f64 = 1.0 / (10.0 * 2.54) * POINTS_PER_INCH;

/// The dimension of an A4 page.
pub const A4: Rect = Rect {
    x0: 0.0,
    y0: 0.0,
    x1: 210.0 * POINTS_PER_MM,
    y1: 297.0 * POINTS_PER_MM,
};

/// A PDF page.
pub struct Page<'a> {
    inner: Dict<'a>,
    media_box: Rect,
    crop_box: Rect,
    rotation: Rotation,
    page_streams: OnceLock<Option<Box<[u8]>>>,
    resources: Resources<'a>,
    ancestors: Vec<Dict<'a>>,
    ctx: ReaderContext<'a>,
}

impl<'a> Page<'a> {
    /// Return the decoded content stream of the page.
    pub fn page_stream(&self) -> Option<&[u8]> {
        let convert_single = |s: Stream<'_>| {
            let data = s.decoded_data().ok()?;
            Some(data.into_owned())
        };

        self.page_streams
            .get_or_init(|| {
                if let Some(stream) = self.inner.get::<Stream<'_>>(CONTENTS) {
                    convert_single(stream)
                } else if let Some(array) = self.inner.get::<Array<'_>>(CONTENTS) {
                    let streams = array.filter_iter::<Stream<'_>>().flat_map(convert_single);

                    let mut collected = vec![];

                    for stream in streams {
                        collected.extend(stream);
                        // Streams must have at least one whitespace in-between.
                        collected.push(b' ');
                    }

                    Some(collected)
                } else {
                    None
                }
                .map(Vec::into_boxed_slice)
            })
            .as_deref()
    }

    /// The nodes of the page tree above the page, from the root down. The page inherits from
    /// them. Empty for a page found without the page tree.
    pub fn ancestors(&self) -> &[Dict<'a>] {
        &self.ancestors
    }

    /// Get the resources of the page.
    pub fn resources(&self) -> &Resources<'a> {
        &self.resources
    }

    /// Get the media box of the page.
    pub fn media_box(&self) -> Rect {
        self.media_box
    }

    /// Get the rotation of the page.
    pub fn rotation(&self) -> Rotation {
        self.rotation
    }

    /// Get the crop box of the page.
    pub fn crop_box(&self) -> Rect {
        self.crop_box
    }

    /// Return the intersection of crop box and media box.
    pub fn intersected_crop_box(&self) -> Rect {
        self.crop_box().intersect(self.media_box())
    }

    /// Return the dimensions of the intersected crop box, or A4 for zero-area pages.
    pub fn base_dimensions(&self) -> (f32, f32) {
        let crop_box = self.intersected_crop_box();

        if (crop_box.width() as f32).is_nearly_zero() || (crop_box.height() as f32).is_nearly_zero()
        {
            (A4.width() as f32, A4.height() as f32)
        } else {
            (
                crop_box.width().max(1.0) as f32,
                crop_box.height().max(1.0) as f32,
            )
        }
    }

    /// Return the rotated width and height of the page.
    pub fn render_dimensions(&self) -> (f32, f32) {
        let (mut base_width, mut base_height) = self.base_dimensions();

        if matches!(
            self.rotation(),
            Rotation::Horizontal | Rotation::FlippedHorizontal
        ) {
            core::mem::swap(&mut base_width, &mut base_height);
        }

        (base_width, base_height)
    }

    /// Return an untyped iterator over the operators of the page's content stream.
    pub fn operations(&self) -> UntypedIter<'_> {
        self.operations_impl().unwrap_or(UntypedIter::empty())
    }

    /// Get the raw dictionary of the page.
    pub fn raw(&self) -> &Dict<'a> {
        &self.inner
    }

    /// Get the xref table (of the document the page belongs to).
    pub fn xref(&self) -> &'a XRef {
        self.ctx.xref()
    }

    /// Return a typed iterator over the operators of the page's content stream.
    pub fn typed_operations(&self) -> TypedIter<'_> {
        TypedIter::from_untyped(self.operations())
    }

    /// Return the initial transform for rendering the page.
    pub fn initial_transform(&self, invert_y: bool) -> Transform {
        let crop_box = self.intersected_crop_box();
        let (_, base_height) = self.base_dimensions();
        let (width, height) = self.render_dimensions();

        let horizontal_t = Transform::ROTATE_CW_90 * Transform::translate((0.0, -width as f64));
        let flipped_horizontal_t =
            Transform::translate((0.0, height as f64)) * Transform::ROTATE_CCW_90;

        let rotation_transform = match self.rotation() {
            Rotation::None => Transform::IDENTITY,
            Rotation::Horizontal => {
                if invert_y {
                    horizontal_t
                } else {
                    flipped_horizontal_t
                }
            }
            Rotation::Flipped => {
                Transform::scale(-1.0) * Transform::translate((-width as f64, -height as f64))
            }
            Rotation::FlippedHorizontal => {
                if invert_y {
                    flipped_horizontal_t
                } else {
                    horizontal_t
                }
            }
        };

        let inversion_transform = if invert_y {
            Transform::new([1.0, 0.0, 0.0, -1.0, 0.0, base_height as f64])
        } else {
            Transform::IDENTITY
        };

        rotation_transform
            * inversion_transform
            * Transform::translate((-crop_box.x0, -crop_box.y0))
    }

    fn new(
        dict: &Dict<'a>,
        ctx: &PagesContext<'a>,
        reader_ctx: &ReaderContext<'a>,
        brute_force: bool,
    ) -> Option<Self> {
        if brute_force && !dict.contains_key(CONTENTS) {
            return None;
        }

        let media_box = dict.get::<Rect>(MEDIA_BOX).or(ctx.media_box).unwrap_or(A4);

        let crop_box = dict
            .get::<Rect>(CROP_BOX)
            .or(ctx.crop_box)
            .unwrap_or(media_box);

        let rotation = match dict
            .get::<i32>(ROTATE)
            .or(ctx.rotate)
            .unwrap_or(0)
            .rem_euclid(360)
        {
            0 => Rotation::None,
            90 => Rotation::Horizontal,
            180 => Rotation::Flipped,
            270 => Rotation::FlippedHorizontal,
            _ => Rotation::None,
        };

        let resources = Resources::new(
            dict.get::<Dict<'a>>(RESOURCES)
                .unwrap_or_else(|| ctx.resources.clone()),
        );

        Some(Self {
            inner: dict.clone(),
            media_box,
            crop_box,
            rotation,
            page_streams: OnceLock::new(),
            resources,
            ancestors: ctx.ancestors.clone(),
            ctx: reader_ctx.clone(),
        })
    }

    fn operations_impl(&self) -> Option<UntypedIter<'_>> {
        let stream = self.page_stream()?;
        let iter = UntypedIter::new(stream);

        Some(iter)
    }
}

/// The rotation of the page.
#[derive(Debug, Copy, Clone)]
pub enum Rotation {
    /// No rotation.
    None,
    /// A rotation of 90 degrees.
    Horizontal,
    /// A rotation of 180 degrees.
    Flipped,
    /// A rotation of 270 degrees.
    FlippedHorizontal,
}

impl Rotation {
    /// The rotation in degrees clockwise, as the page's `/Rotate` gives it: 0, 90, 180 or 270.
    pub fn degrees(self) -> u16 {
        match self {
            Self::None => 0,
            Self::Horizontal => 90,
            Self::Flipped => 180,
            Self::FlippedHorizontal => 270,
        }
    }
}

/// A structure keeping track of the resources of a page.
#[derive(Clone, Debug)]
pub struct Resources<'a> {
    /// The raw dictionary of external graphics states.
    pub ext_g_states: Dict<'a>,
    /// The raw dictionary of fonts.
    pub fonts: Dict<'a>,
    /// The raw dictionary of properties.
    pub properties: Dict<'a>,
    /// The raw dictionary of color spaces.
    pub color_spaces: Dict<'a>,
    /// The raw dictionary of x objects.
    pub x_objects: Dict<'a>,
    /// The raw dictionary of patterns.
    pub patterns: Dict<'a>,
    /// The raw dictionary of shadings.
    pub shadings: Dict<'a>,
}

impl<'a> Resources<'a> {
    /// Create a new `Resources` object.
    pub fn new(resources: Dict<'a>) -> Self {
        let ext_g_states = resources.get::<Dict<'_>>(EXT_G_STATE).unwrap_or_default();
        let fonts = resources.get::<Dict<'_>>(FONT).unwrap_or_default();
        let color_spaces = resources.get::<Dict<'_>>(COLORSPACE).unwrap_or_default();
        let x_objects = resources.get::<Dict<'_>>(XOBJECT).unwrap_or_default();
        let patterns = resources.get::<Dict<'_>>(PATTERN).unwrap_or_default();
        let shadings = resources.get::<Dict<'_>>(SHADING).unwrap_or_default();
        let properties = resources.get::<Dict<'_>>(PROPERTIES).unwrap_or_default();

        Self {
            ext_g_states,
            fonts,
            color_spaces,
            properties,
            x_objects,
            patterns,
            shadings,
        }
    }

    /// Get an external graphics state by name.
    pub fn get_ext_g_state(&self, name: &Name<'_>) -> Option<Dict<'a>> {
        self.ext_g_states.get(name)
    }

    /// Get a color space by name.
    pub fn get_color_space(&self, name: &Name<'_>) -> Option<Object<'a>> {
        self.color_spaces.get(name)
    }

    /// Get a font by name.
    pub fn get_font(&self, name: &Name<'_>) -> Option<Dict<'a>> {
        self.fonts.get(name)
    }

    /// Get a pattern by name.
    pub fn get_pattern(&self, name: &Name<'_>) -> Option<Object<'a>> {
        self.patterns.get(name)
    }

    /// Get an x object by name.
    pub fn get_x_object(&self, name: &Name<'_>) -> Option<Stream<'a>> {
        self.x_objects.get(name)
    }

    /// Get a shading by name.
    pub fn get_shading(&self, name: &Name<'_>) -> Option<Object<'a>> {
        self.shadings.get(name)
    }
}

pub(crate) mod cached {
    use crate::page::Pages;
    use crate::reader::ReaderContext;
    use crate::xref::XRef;
    use core::ops::Deref;

    // Keep in sync with the `sync` module.
    #[cfg(feature = "std")]
    use std::sync::Arc;

    #[cfg(not(feature = "std"))]
    use alloc::rc::Rc as Arc;

    pub(crate) struct CachedPages {
        pages: Pages<'static>,
        // Must come after `pages`, which borrows from it.
        _xref: Arc<XRef>,
    }

    impl CachedPages {
        pub(crate) fn new(xref: Arc<XRef>) -> Option<Self> {
            // SAFETY:
            // - The XRef's location is stable in memory:
            //   - We wrapped it in a `Arc` (or `Rc` in `no_std`), which implements `StableDeref`.
            //   - The struct owns the `Arc`, ensuring that the inner value is not dropped during the whole
            //     duration.
            // - The internal 'static lifetime is not leaked because its rewritten
            //   to the self-lifetime in `pages()`.
            let xref_reference: &'static XRef = unsafe { core::mem::transmute(xref.deref()) };

            let ctx = ReaderContext::new(xref_reference, false);
            let pages = xref_reference
                .get_with(xref.trailer_data().pages_ref, &ctx)
                .and_then(|p| Pages::new(&p, &ctx, xref_reference))
                .or_else(|| Pages::new_brute_force(&ctx, xref_reference))?;

            Some(Self { pages, _xref: xref })
        }

        pub(crate) fn get(&self) -> &Pages<'_> {
            &self.pages
        }
    }
}

#[derive(Debug, Clone)]
struct PagesContext<'a> {
    media_box: Option<Rect>,
    crop_box: Option<Rect>,
    rotate: Option<i32>,
    resources: Dict<'a>,
    ancestors: Vec<Dict<'a>>,
}

impl PagesContext<'_> {
    fn new() -> Self {
        Self {
            media_box: None,
            crop_box: None,
            rotate: None,
            resources: Dict::empty(),
            ancestors: Vec::new(),
        }
    }
}

fn resolve_pages<'a>(
    pages_dict: &Dict<'a>,
    ctx: PagesContext<'a>,
    reader_ctx: &ReaderContext<'a>,
) -> Option<(Vec<Page<'a>>, Option<UnreadableNode>)> {
    let mut entries = vec![];
    let mut unreadable_node = None;
    let mut visited = FxHashSet::default();

    if let Some(id) = pages_dict.obj_id() {
        visited.insert(id);
    }

    let mut stack = vec![PageTreeFrame::new(pages_dict, ctx)?];

    while let Some(frame) = stack.last_mut() {
        let mut unreadable = |object, pages_before| {
            unreadable_node.get_or_insert(UnreadableNode {
                object,
                pages_before,
            });
        };

        let Some(kid) = frame.kids.next() else {
            stack.pop();

            continue;
        };
        let Ok(kid) = kid else {
            unreadable(frame.object, entries.len());
            stack.pop();

            continue;
        };

        let dict = match kid {
            MaybeRef::Ref(id) => {
                if !visited.insert(id.into()) {
                    continue;
                }

                let dict = reader_ctx
                    .xref()
                    .get_with::<Dict<'a>>(id.into(), reader_ctx);
                if dict.is_none() && reader_ctx.xref().is_unreadable(id.into()) {
                    unreadable(Some(id.into()), entries.len());
                }
                dict
            }
            MaybeRef::NotRef(object) => object.into_dict(),
        };

        let Some(dict) = dict else {
            continue;
        };

        match dict.get::<Name<'_>>(TYPE).as_deref() {
            Some(PAGES) => {
                if let Some(child) = PageTreeFrame::new(&dict, frame.ctx.clone()) {
                    stack.push(child);
                } else if let Err(object) = check_kids(&dict, reader_ctx.xref()) {
                    unreadable(object, entries.len());
                }
            }
            // Lenient: treat a missing or unknown `Type` as a page (corpus 0083781).
            _ => {
                if let Some(page) = Page::new(&dict, &frame.ctx, reader_ctx, false) {
                    entries.push(page);
                }
            }
        }
    }

    Some((entries, unreadable_node))
}

/// Fails if a node's `/Kids` can't be read, with the object that can't be or that it is in.
fn check_kids(node: &Dict<'_>, xref: &XRef) -> Result<(), Option<ObjectIdentifier>> {
    match node.checked_entry(KIDS) {
        Some(Err(_)) => Err(node.obj_id()),
        Some(Ok(MaybeRef::Ref(r))) if xref.is_unreadable(r.into()) => Err(Some(r.into())),
        _ => Ok(()),
    }
}

struct PageTreeFrame<'a> {
    kids: CheckedArrayIter<'a>,
    /// The object `/Kids` is, or is part of.
    object: Option<ObjectIdentifier>,
    ctx: PagesContext<'a>,
}

impl<'a> PageTreeFrame<'a> {
    fn new(dict: &Dict<'a>, mut ctx: PagesContext<'a>) -> Option<Self> {
        ctx.media_box = dict.get::<Rect>(MEDIA_BOX).or(ctx.media_box);
        ctx.crop_box = dict.get::<Rect>(CROP_BOX).or(ctx.crop_box);
        ctx.rotate = dict.get::<i32>(ROTATE).or(ctx.rotate);
        if let Some(resources) = dict.get::<Dict<'a>>(RESOURCES) {
            ctx.resources = resources;
        }
        ctx.ancestors.push(dict.clone());

        let kids = dict.get::<Array<'a>>(KIDS)?;
        Some(Self {
            kids: kids.checked_iter(),
            object: kids.obj_id(),
            ctx,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Page, Rotation};
    use crate::Pdf;
    use crate::object::dict::keys::CONTENTS;
    use crate::object::{Array, MaybeRef, Object, UnreadableObject};
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    /// A one-page PDF whose page has `/Rotate rotate` (none when `None`), with a correct xref table.
    fn one_page(rotate: Option<i32>) -> Vec<u8> {
        let rotate = rotate.map(|r| format!("/Rotate {r}")).unwrap_or_default();
        page_with(&rotate, &[])
    }

    /// A one-page PDF whose page has `entries`, with `objects` numbered from 4 and a correct
    /// xref table.
    fn page_with(entries: &str, objects: &[&str]) -> Vec<u8> {
        let page = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] {entries} >>");
        let mut all = Vec::from([
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            &page,
        ]);
        all.extend(objects);
        let objects = all;
        let mut out = String::from("%PDF-1.7\n");
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{body}\nendobj\n", i + 1));
        }
        let xref = out.len();
        out.push_str(&format!(
            "xref\n0 {}\n0000000000 65535 f \n",
            objects.len() + 1
        ));
        for o in offsets {
            out.push_str(&format!("{o:010} 00000 n \n"));
        }
        out.push_str(&format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        ));
        out.into_bytes()
    }

    #[test]
    fn rotation_degrees() {
        assert_eq!(Rotation::None.degrees(), 0);
        assert_eq!(Rotation::Horizontal.degrees(), 90);
        assert_eq!(Rotation::Flipped.degrees(), 180);
        assert_eq!(Rotation::FlippedHorizontal.degrees(), 270);
    }

    /// A page's `/Rotate` comes back as its degrees, normalized to 0..360; an absent one is 0.
    #[test]
    fn page_rotation_degrees_from_rotate() {
        for (rotate, degrees) in [
            (None, 0),
            (Some(0), 0),
            (Some(90), 90),
            (Some(180), 180),
            (Some(270), 270),
            (Some(-90), 270),
            (Some(450), 90),
        ] {
            let pdf = Pdf::new(one_page(rotate)).unwrap();
            let page = &pdf.pages()[0];
            assert_eq!(page.rotation().degrees(), degrees, "/Rotate {rotate:?}");
        }
    }

    /// `checked_iter` lets a caller refuse a page whose `/Contents` array has an item that is
    /// unreadable or not a stream. The page's own reading of it stops at the first kind and
    /// passes over the second, and in both cases says nothing.
    #[test]
    fn unreadable_contents_items_can_be_told_from_the_end() {
        let first = "<< /Length 3 >>\nstream\n1 w\nendstream";
        let second = "<< /Length 3 >>\nstream\n2 w\nendstream";
        for (contents, readable, read) in [
            ("[4 0 R 5 0 R]", Ok(true), "1 w 2 w "),
            ("[4 0 R --1 5 0 R]", Err(UnreadableObject), "1 w "),
            ("[4 0 R 7 5 0 R]", Ok(false), "1 w 2 w "),
        ] {
            let pdf = Pdf::new(page_with(
                &format!("/Contents {contents}"),
                &[first, second],
            ))
            .unwrap();
            let page = &pdf.pages()[0];
            let items = page.raw().get::<Array<'_>>(CONTENTS).unwrap();

            let all_streams = items
                .checked_iter()
                .map(|item| Ok(matches!(resolve(page, item?), Some(Object::Stream(_)))))
                .collect::<Result<Vec<_>, _>>()
                .map(|streams| streams.into_iter().all(|is_stream| is_stream));
            assert_eq!(all_streams, readable, "{contents}");
            assert_eq!(page.page_stream(), Some(read.as_bytes()), "{contents}");
        }
    }

    fn resolve<'a>(page: &Page<'a>, item: MaybeRef<Object<'a>>) -> Option<Object<'a>> {
        match item {
            MaybeRef::Ref(r) => page.xref().get(r.into()),
            MaybeRef::NotRef(object) => Some(object),
        }
    }
}
