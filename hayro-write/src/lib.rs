/*!
A crate for converting PDF pages into either `XObjects` or a new page via [`pdf-writer`](https://docs.rs/pdf-writer/).

This is an internal crate and not meant for external use. Therefore, it's not very
well-documented.
*/

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod incremental;
mod primitive;

use crate::primitive::{WriteDirect, write_decrypted_stream, write_filters, write_indirect};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use hayro_syntax::object;
use hayro_syntax::object::dict::keys::{
    ANNOTS, COLORSPACE, CONTENTS, CROP_BOX, EXT_G_STATE, FONT, GROUP, MEDIA_BOX, PAGE, PAGES,
    PATTERN, PROPERTIES, RESOURCES, ROTATE, SHADING, TYPE, XOBJECT,
};
use hayro_syntax::object::stream::DecodeFailure;
use hayro_syntax::object::{MaybeRef, ObjRef, Object, ObjectIdentifier, Stream};
use hayro_syntax::page::{Page, Resources, Rotation};
use pdf_writer::{Chunk, Filter, Finish, Name, Rect, Ref};
use rustc_hash::FxHashMap;
use std::borrow::Cow;
use std::fmt;
use std::iter;
use std::ops::Deref;

pub use hayro_syntax;
use hayro_syntax::Pdf;
pub use pdf_writer;
pub use pdf_writer::Settings as ChunkSettings;

/// Apply the extraction queries to the given PDF and return the results. An array item or a
/// dictionary value that can't be read, or a reference to an object that can't be, in anything
/// the queries copy, fails the whole extraction. A reference to an object the file doesn't have is
/// copied as null.
pub fn extract(
    pdf: &Pdf,
    new_ref: &mut dyn FnMut() -> Ref,
    chunk_settings: ChunkSettings,
    queries: &[ExtractionQuery],
) -> Result<ExtractionResult, ExtractionError> {
    let pages = pdf.pages();
    let mut ctx = ExtractionContext::new(new_ref, pdf);
    let mut chunk = Chunk::with_settings(chunk_settings);

    for query in queries {
        let page_index = query.page_index();
        if let Some(node) = pages.unreadable_node()
            && page_index >= node.pages_before
        {
            return Err(ExtractionError::UnreadablePageTree(node.object));
        }
        let page = pages
            .get(page_index)
            .ok_or(ExtractionError::InvalidPageIndex(page_index))?;

        check_attributes(page, pdf)?;

        let root_ref = ctx.new_ref();

        match query {
            ExtractionQuery::XObject(_) => write_xobject(page, root_ref, &mut chunk, &mut ctx)?,
            ExtractionQuery::Page(_) => {
                write_page(page, root_ref, page_index, &mut chunk, &mut ctx)?;
            }
        }

        ctx.root_refs.push(root_ref);
    }

    write_dependencies(&mut chunk, &mut ctx)?;

    Ok(ExtractionResult {
        chunk,
        root_refs: ctx.root_refs,
        page_tree_parent_ref: ctx.page_tree_parent_ref,
    })
}

/// An extraction query.
#[derive(Copy, Clone, Debug)]
pub enum ExtractionQuery {
    /// Extract the page with the given index as an `XObject`.
    XObject(usize),
    /// Extract the page with the given index as a new page.
    Page(usize),
}

impl ExtractionQuery {
    fn page_index(self) -> usize {
        match self {
            Self::XObject(index) | Self::Page(index) => index,
        }
    }
}

/// The result of an extraction.
#[derive(Debug)]
pub struct ExtractionResult {
    /// The chunk containing all objects as well as their dependencies.
    pub chunk: Chunk,
    /// The root references of the pages/XObject, one for each extraction query.
    pub root_refs: Vec<Ref>,
    /// The reference to the page tree parent that was generated.
    pub page_tree_parent_ref: Ref,
}

/// An error that occurred during page extraction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractionError {
    /// An invalid page index was given.
    InvalidPageIndex(usize),
    /// The page tree can't be read up to the page, so the index may be another page's. The
    /// object that can't be read or, for a direct one, the object it is in.
    UnreadablePageTree(Option<ObjectIdentifier>),
    /// Something to be copied can't be read.
    Unreadable(Unreadable),
}

impl fmt::Display for ExtractionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPageIndex(index) => write!(f, "the PDF has no page {}", index + 1),
            Self::UnreadablePageTree(Some(id)) => write!(
                f,
                "the page tree can't be read at object {} {}",
                id.obj_number, id.gen_number
            ),
            Self::UnreadablePageTree(None) => f.write_str("the page tree can't be read"),
            Self::Unreadable(what) => what.fmt(f),
        }
    }
}

impl std::error::Error for ExtractionError {}

impl From<Unreadable> for ExtractionError {
    fn from(what: Unreadable) -> Self {
        Self::Unreadable(what)
    }
}

/// Something in the source that is there but can't be read, such as `--1`. What holds it is
/// refused, since a copy without it could mean something else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    /// The indirect object it is in, if it is in one.
    pub object: Option<ObjectIdentifier>,
    /// What of the object can't be read.
    pub part: UnreadablePart,
}

/// What of an object can't be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnreadablePart {
    /// The item of an array with this index.
    Item(usize),
    /// The value of a dictionary's entry with this key. A page's `/Contents` that is neither a
    /// stream nor an array counts as unreadable, and so does an item of it that is not a stream.
    Entry(String),
    /// This whole number, which reads but can't be written: it needs more than 32 bits.
    Number(String),
    /// The data of a stream: it can't be decrypted or, where it has to be decoded, at most its
    /// start can.
    Stream,
    /// All of it.
    Whole,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.part {
            UnreadablePart::Item(index) => write!(f, "item {} of an array in ", index + 1)?,
            UnreadablePart::Entry(key) => write!(f, "the value of /{key} in ")?,
            UnreadablePart::Number(number) => write!(f, "the number {number} in ")?,
            UnreadablePart::Stream => f.write_str("the stream in ")?,
            UnreadablePart::Whole => {}
        }
        match self.object {
            Some(id) => write!(f, "object {} {}", id.obj_number, id.gen_number)?,
            None => f.write_str("a direct object")?,
        }
        match &self.part {
            UnreadablePart::Number(_) => f.write_str(" can't be written exactly"),
            _ => f.write_str(" can't be read"),
        }
    }
}

impl std::error::Error for Unreadable {}

impl Unreadable {
    /// Names `object` as what this is in, unless it is known already.
    fn inside(mut self, object: Option<ObjectIdentifier>) -> Self {
        self.object = self.object.or(object);
        self
    }
}

/// The items of `array`, for copying it. `raw_iter` would end at an item that can't be read, as
/// if the array did.
fn checked_items<'a>(
    array: &object::Array<'a>,
) -> impl Iterator<Item = Result<MaybeRef<Object<'a>>, Unreadable>> {
    let object = array.obj_id();
    array.checked_iter().enumerate().map(move |(index, item)| {
        item.map_err(|_| Unreadable {
            object,
            part: UnreadablePart::Item(index),
        })
    })
}

/// The entries of `dict`, for copying it. `Dict::entries` would leave out a value that can't be
/// read.
fn checked_entries<'a>(
    dict: &object::Dict<'a>,
) -> impl Iterator<Item = (object::Name<'a>, Result<MaybeRef<Object<'a>>, Unreadable>)> {
    dict.checked_entries().map(|(key, value)| {
        let value = value.map_err(|_| unreadable_entry(dict, &key));
        (key, value)
    })
}

/// The entry of `dict` with this key, as [`checked_entries`] gives it.
fn checked_entry<'a>(
    dict: &object::Dict<'a>,
    key: &[u8],
) -> Result<Option<MaybeRef<Object<'a>>>, Unreadable> {
    dict.checked_entry(key)
        .transpose()
        .map_err(|_| unreadable_entry(dict, key))
}

fn unreadable_entry(dict: &object::Dict<'_>, key: &[u8]) -> Unreadable {
    Unreadable {
        object: dict.obj_id(),
        part: UnreadablePart::Entry(String::from_utf8_lossy(key).into_owned()),
    }
}

/// Checks the attributes `page` may inherit: the first value from the page up the page tree must
/// be readable, and an array's items too, and the resources and each category of them must be a
/// dictionary. `Page` itself reads past one that isn't, to the next node or the default.
fn check_attributes(page: &Page<'_>, pdf: &Pdf) -> Result<(), Unreadable> {
    for key in [RESOURCES, MEDIA_BOX, CROP_BOX, ROTATE] {
        for node in iter::once(page.raw()).chain(page.ancestors().iter().rev()) {
            let Some(value) = resolved_entry(node, key, pdf)? else {
                continue;
            };
            match value {
                Object::Array(array) => {
                    for item in checked_items(&array) {
                        resolve(item?, pdf)?;
                    }
                }
                Object::Dict(resources) if key == RESOURCES => {
                    for (category, _) in RESOURCE_CATEGORIES {
                        if resolved_entry(&resources, category, pdf)?.is_some()
                            && resources.get::<object::Dict<'_>>(category).is_none()
                        {
                            return Err(unreadable_entry(&resources, category));
                        }
                    }
                }
                _ if key == RESOURCES => return Err(unreadable_entry(node, key)),
                _ => {}
            }
            break;
        }
    }
    Ok(())
}

/// The object `dict`'s entry with this key is or refers to, `None` if that is null.
fn resolved_entry<'a>(
    dict: &object::Dict<'a>,
    key: &[u8],
    pdf: &'a Pdf,
) -> Result<Option<Object<'a>>, Unreadable> {
    match checked_entry(dict, key)? {
        Some(value) => resolve(value, pdf),
        None => Ok(None),
    }
}

/// The object `value` is or refers to, `None` if that is null.
fn resolve<'a>(
    value: MaybeRef<Object<'a>>,
    pdf: &'a Pdf,
) -> Result<Option<Object<'a>>, Unreadable> {
    let object = match value {
        MaybeRef::Ref(r) => referenced(r, pdf)?,
        MaybeRef::NotRef(object) => Some(object),
    };
    Ok(object.filter(|object| !matches!(object, Object::Null(_))))
}

/// The object `ref_` refers to, `None` if the file doesn't have it.
fn referenced(ref_: ObjRef, pdf: &Pdf) -> Result<Option<Object<'_>>, Unreadable> {
    let id = ref_.into();
    let object = pdf.xref().get(id);
    if object.is_none() && pdf.xref().is_unreadable(id) {
        return Err(Unreadable {
            object: Some(id),
            part: UnreadablePart::Whole,
        });
    }
    Ok(object)
}

struct ExtractionContext<'a> {
    to_visit_refs: Vec<ObjRef>,
    root_refs: Vec<Ref>,
    pdf: &'a Pdf,
    new_ref: &'a mut dyn FnMut() -> Ref,
    ref_map: FxHashMap<ObjRef, Option<Ref>>,
    cached_content_streams: FxHashMap<usize, Ref>,
    page_tree_parent_ref: Ref,
}

impl<'a> ExtractionContext<'a> {
    /// The new reference for `ref_`, `None` if it is to be null.
    fn map_ref(&mut self, ref_: ObjRef) -> Result<Option<Ref>, Unreadable> {
        if let Some(mapped) = self.ref_map.get(&ref_) {
            return Ok(*mapped);
        }

        // Pages are written anew, so copying an original page (an annotation's `/P`, a link's
        // target) would pull the whole original page tree into the output.
        let copied = match referenced(ref_, self.pdf)? {
            Some(Object::Dict(dict)) => !matches!(
                dict.get::<object::Name<'_>>(TYPE).as_deref(),
                Some(PAGE | PAGES)
            ),
            object => object.is_some(),
        };
        let mapped = copied.then(|| self.new_ref());
        self.ref_map.insert(ref_, mapped);

        if mapped.is_some() {
            self.to_visit_refs.push(ref_);
        }

        Ok(mapped)
    }

    fn new(new_ref: &'a mut dyn FnMut() -> Ref, pdf: &'a Pdf) -> Self {
        let page_tree_parent_ref = new_ref();
        Self {
            to_visit_refs: Vec::new(),
            pdf,
            new_ref,
            ref_map: FxHashMap::default(),
            cached_content_streams: FxHashMap::default(),
            root_refs: Vec::new(),
            page_tree_parent_ref,
        }
    }

    fn new_ref(&mut self) -> Ref {
        (self.new_ref)()
    }
}

fn write_xobject(
    page: &Page<'_>,
    xobj_ref: Ref,
    chunk: &mut Chunk,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    let content = page_content(page, ctx.pdf)?;
    let encoded_stream = match &content {
        Content::Encoded(content) => Cow::Borrowed(content.as_slice()),
        Content::Damaged(stream) => raw_data(stream)?,
    };
    let mut x_object = chunk.form_xobject(xobj_ref, &encoded_stream);
    match &content {
        Content::Encoded(_) => {
            x_object.filter(Filter::FlateDecode);
        }
        Content::Damaged(stream) => write_filters(stream, &mut x_object, ctx)?,
    }
    x_object.bbox(convert_rect(&page.crop_box()));
    x_object.matrix(
        page.initial_transform(false)
            .as_coeffs()
            .map(|coeff| coeff as f32),
    );

    serialize_resources(page.resources(), ctx, x_object.resources())?;

    let raw_dict = page.raw();

    if let Some(group) = checked_entry(raw_dict, GROUP)? {
        group.write_direct(x_object.insert(Name(GROUP)), ctx)?;
    }

    x_object.finish();
    Ok(())
}

fn write_page(
    page: &Page<'_>,
    page_ref: Ref,
    page_idx: usize,
    chunk: &mut Chunk,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    // Only content streams are shared: Acrobat rejects duplicate page references in the page tree.
    let stream_ref = if let Some(cached) = ctx.cached_content_streams.get(&page_idx) {
        *cached
    } else {
        let stream_ref = ctx.new_ref();

        match page_content(page, ctx.pdf)? {
            Content::Encoded(content) => {
                chunk
                    .stream(stream_ref, &content)
                    .filter(Filter::FlateDecode);
            }
            Content::Damaged(stream) => {
                write_decrypted_stream(&stream, chunk, stream_ref, ctx)?;
            }
        }
        ctx.cached_content_streams.insert(page_idx, stream_ref);

        stream_ref
    };

    let mut pdf_page = chunk.page(page_ref);

    pdf_page
        .media_box(convert_rect(&page.media_box()))
        .crop_box(convert_rect(&page.crop_box()))
        .rotate(match page.rotation() {
            Rotation::None => 0,
            Rotation::Horizontal => 90,
            Rotation::Flipped => 180,
            Rotation::FlippedHorizontal => 270,
        })
        .parent(ctx.page_tree_parent_ref)
        .contents(stream_ref);

    let raw_dict = page.raw();

    if let Some(group) = checked_entry(raw_dict, GROUP)? {
        group.write_direct(pdf_page.insert(Name(GROUP)), ctx)?;
    }

    if let Some(annots) = checked_entry(raw_dict, ANNOTS)? {
        annots.write_direct(pdf_page.insert(Name(ANNOTS)), ctx)?;
    }

    serialize_resources(page.resources(), ctx, pdf_page.resources())?;

    pdf_page.finish();
    Ok(())
}

fn write_dependencies(
    chunk: &mut Chunk,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    while let Some(ref_) = ctx.to_visit_refs.pop() {
        if let Some(object) = referenced(ref_, ctx.pdf)?
            && let Some(new_ref) = ctx.map_ref(ref_)?
        {
            write_indirect(&object, chunk, new_ref, ctx)
                .map_err(|e| e.inside(Some(ref_.into())))?;
        }
    }
    Ok(())
}

/// What a page draws, for copying it.
enum Content<'a> {
    /// The page's content streams as one, compressed.
    Encoded(Vec<u8>),
    /// The page's only content stream, which is damaged. It is copied as it is, since the data
    /// that can be decoded is not all of it.
    Damaged(Stream<'a>),
}

/// The page's content. `Page::page_stream` leaves out what is not a stream or doesn't decode, so
/// this reads the streams itself.
fn page_content<'a>(page: &Page<'a>, pdf: &'a Pdf) -> Result<Content<'a>, Unreadable> {
    let array = match resolved_entry(page.raw(), CONTENTS, pdf)? {
        None => return Ok(Content::Encoded(deflate_encode(b""))),
        Some(Object::Stream(stream)) => {
            return Ok(match decoded_content(&stream)? {
                Some(content) => Content::Encoded(deflate_encode(&content)),
                None => Content::Damaged(stream),
            });
        }
        Some(Object::Array(array)) => array,
        Some(_) => return Err(unreadable_entry(page.raw(), CONTENTS)),
    };

    let mut streams = Vec::new();
    for (index, item) in checked_items(&array).enumerate() {
        match resolve(item?, pdf)? {
            None => {}
            Some(Object::Stream(stream)) => streams.push(stream),
            Some(_) => {
                return Err(Unreadable {
                    object: array.obj_id(),
                    part: UnreadablePart::Item(index),
                });
            }
        }
    }

    let mut joined = Vec::new();
    for stream in &streams {
        match decoded_content(stream)? {
            Some(content) => joined.extend_from_slice(&content),
            None if streams.len() == 1 => return Ok(Content::Damaged(stream.clone())),
            None => return Err(unreadable_stream(stream)),
        }
        // Streams must have at least one whitespace in-between.
        joined.push(b' ');
    }
    Ok(Content::Encoded(deflate_encode(&joined)))
}

/// The decoded data of a content stream, `None` if only its start decodes.
fn decoded_content<'a>(stream: &Stream<'a>) -> Result<Option<Cow<'a, [u8]>>, Unreadable> {
    match stream.decoded_in_full() {
        Ok(content) => Ok(Some(content)),
        Err(DecodeFailure::Incomplete) => Ok(None),
        Err(_) => Err(unreadable_stream(stream)),
    }
}

/// The stream's data as it is encoded in the copy, which is not encrypted.
fn raw_data<'a>(stream: &Stream<'a>) -> Result<Cow<'a, [u8]>, Unreadable> {
    stream
        .checked_raw_data()
        .map_err(|_| unreadable_stream(stream))
}

fn unreadable_stream(stream: &Stream<'_>) -> Unreadable {
    Unreadable {
        object: Some(stream.obj_id()),
        part: UnreadablePart::Stream,
    }
}

fn deflate_encode(data: &[u8]) -> Vec<u8> {
    use std::io::Write;

    let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// The resource categories that are copied, and where [`Resources`] has each.
const RESOURCE_CATEGORIES: [(&[u8], ResourceCategory); 7] = [
    (EXT_G_STATE, |r| &r.ext_g_states),
    (SHADING, |r| &r.shadings),
    (PATTERN, |r| &r.patterns),
    (XOBJECT, |r| &r.x_objects),
    (COLORSPACE, |r| &r.color_spaces),
    (FONT, |r| &r.fonts),
    (PROPERTIES, |r| &r.properties),
];

type ResourceCategory = for<'r, 'a> fn(&'r Resources<'a>) -> &'r object::Dict<'a>;

// Written even when empty: /Resources is required and nothing can be inherited.
fn serialize_resources(
    resources: &Resources<'_>,
    ctx: &mut ExtractionContext<'_>,
    mut output: pdf_writer::writers::Resources<'_>,
) -> Result<(), Unreadable> {
    for (key, category) in RESOURCE_CATEGORIES {
        let dict = category(resources);
        if !dict.is_empty() {
            let mut output = output.insert(Name(key)).dict();

            for (name, obj) in checked_entries(dict) {
                obj?.write_direct(output.insert(Name(name.deref())), ctx)
                    .map_err(|e| e.inside(dict.obj_id()))?;
            }
        }
    }
    Ok(())
}

fn convert_rect(hy_rect: &object::Rect) -> Rect {
    Rect::new(
        hy_rect.x0 as f32,
        hy_rect.y0 as f32,
        hy_rect.x1 as f32,
        hy_rect.y1 as f32,
    )
}
