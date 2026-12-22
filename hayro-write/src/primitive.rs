use crate::{
    ExtractionContext, Unreadable, UnreadablePart, checked_entries, checked_items, raw_data,
    resolved_entry, unreadable_stream,
};
use hayro_syntax::Filter;
use hayro_syntax::Pdf;
use hayro_syntax::object;
use hayro_syntax::object::dict::keys::{
    AF, DECODE_PARMS, DP, F, FILTER, LAST_MODIFIED, LENGTH, METADATA, OC, OPI, PIECE_INFO, PT_DATA,
    REF, STRUCT_PARENT, STRUCT_PARENTS,
};
use hayro_syntax::object::{MaybeRef, Null, Number, Stream};
use hayro_syntax::object::{Object, dict};
use pdf_writer::{Chunk, Dict, Obj, Ref};
use std::ops::Deref;

pub(crate) trait WriteDirect {
    /// Writes `self` to `obj`, or stops at something that can't be read. What was written
    /// by then is incomplete and must not be used.
    fn write_direct(&self, obj: Obj<'_>, _: &mut ExtractionContext<'_>) -> Result<(), Unreadable>;
}

impl WriteDirect for object::ObjRef {
    fn write_direct(
        &self,
        obj: Obj<'_>,
        ctx: &mut ExtractionContext<'_>,
    ) -> Result<(), Unreadable> {
        // A ref to a missing object would dangle in the output chunk, so write null instead.
        match ctx.map_ref(*self)? {
            Some(mapped_ref) => obj.primitive(mapped_ref),
            None => obj.primitive(pdf_writer::Null),
        }
        Ok(())
    }
}

impl WriteDirect for Number {
    fn write_direct(&self, obj: Obj<'_>, _: &mut ExtractionContext<'_>) -> Result<(), Unreadable> {
        let value = self.as_f64();
        if value.fract() != 0.0 {
            obj.primitive(value as f32);
            return Ok(());
        }

        // `pdf-writer` has 32-bit numbers only, and overflows on the lowest integer. Beyond the
        // integers it writes a real, in the shortest form that is that `f32`, which may be
        // another whole number.
        let whole = self.as_i64();
        let real = whole as f32;
        if let Ok(int) = i32::try_from(whole)
            && int != i32::MIN
        {
            obj.primitive(int);
        } else if real.to_string().parse() == Ok(whole) {
            obj.primitive(real);
        } else {
            return Err(Unreadable {
                object: None,
                part: UnreadablePart::Number(value.to_string()),
            });
        }
        Ok(())
    }
}

impl WriteDirect for bool {
    fn write_direct(&self, obj: Obj<'_>, _: &mut ExtractionContext<'_>) -> Result<(), Unreadable> {
        obj.primitive(self);
        Ok(())
    }
}

impl WriteDirect for Null {
    fn write_direct(&self, obj: Obj<'_>, _: &mut ExtractionContext<'_>) -> Result<(), Unreadable> {
        obj.primitive(pdf_writer::Null);
        Ok(())
    }
}

impl WriteDirect for object::String<'_> {
    fn write_direct(&self, obj: Obj<'_>, _: &mut ExtractionContext<'_>) -> Result<(), Unreadable> {
        obj.primitive(pdf_writer::Str(self.as_ref()));
        Ok(())
    }
}

impl WriteDirect for object::Name<'_> {
    fn write_direct(&self, obj: Obj<'_>, _: &mut ExtractionContext<'_>) -> Result<(), Unreadable> {
        obj.primitive(pdf_writer::Name(self.deref()));
        Ok(())
    }
}

impl WriteDirect for object::Array<'_> {
    fn write_direct(
        &self,
        obj: Obj<'_>,
        ctx: &mut ExtractionContext<'_>,
    ) -> Result<(), Unreadable> {
        let mut arr = obj.array();
        for item in checked_items(self) {
            item?
                .write_direct(arr.push(), ctx)
                .map_err(|e| e.inside(self.obj_id()))?;
        }
        Ok(())
    }
}

impl<T: WriteDirect> WriteDirect for MaybeRef<T> {
    fn write_direct(
        &self,
        obj: Obj<'_>,
        ctx: &mut ExtractionContext<'_>,
    ) -> Result<(), Unreadable> {
        match self {
            Self::Ref(r) => r.write_direct(obj, ctx),
            Self::NotRef(o) => o.write_direct(obj, ctx),
        }
    }
}

impl WriteDirect for object::Dict<'_> {
    fn write_direct(
        &self,
        obj: Obj<'_>,
        ctx: &mut ExtractionContext<'_>,
    ) -> Result<(), Unreadable> {
        let mut dict = obj.dict();

        write_dict(self, &mut dict, ctx, &[])
    }
}

impl WriteDirect for Object<'_> {
    fn write_direct(
        &self,
        obj: Obj<'_>,
        ctx: &mut ExtractionContext<'_>,
    ) -> Result<(), Unreadable> {
        match self {
            Object::Null(n) => n.write_direct(obj, ctx),
            Object::Boolean(b) => b.write_direct(obj, ctx),
            Object::Number(n) => n.write_direct(obj, ctx),
            Object::String(s) => s.write_direct(obj, ctx),
            Object::Name(n) => n.write_direct(obj, ctx),
            Object::Dict(d) => d.write_direct(obj, ctx),
            Object::Array(a) => a.write_direct(obj, ctx),
            Object::Stream(_) => unreachable!(),
        }
    }
}

pub(crate) fn write_indirect(
    object: &Object<'_>,
    chunk: &mut Chunk,
    id: Ref,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    match object {
        Object::Stream(stream) => write_stream(stream, chunk, id, ctx),
        other => other.write_direct(chunk.indirect(id), ctx),
    }
}

pub(crate) fn write_stream(
    stream: &Stream<'_>,
    chunk: &mut Chunk,
    id: Ref,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    if stream.filters().first() == Some(&Filter::Crypt) {
        return write_decrypted_stream(stream, chunk, id, ctx);
    }

    let data = raw_data(stream)?;
    write_dict(stream.dict(), &mut chunk.stream(id, &data), ctx, &[LENGTH])
}

/// Writes a stream whose filters have to be read: they are written anew.
pub(crate) fn write_decrypted_stream(
    stream: &Stream<'_>,
    chunk: &mut Chunk,
    id: Ref,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    let data = raw_data(stream)?;
    let mut obj = chunk.stream(id, &data);
    write_dict(
        stream.dict(),
        &mut obj,
        ctx,
        &[LENGTH, F, FILTER, DECODE_PARMS, DP],
    )?;
    write_filters(stream, &mut obj, ctx)
}

/// Writes how `stream`'s raw data is encoded to the dictionary of its copy: the filters its data
/// is decoded with, whichever keys they are under in the source. The raw data is decrypted, so a
/// crypt filter is left out.
pub(crate) fn write_filters(
    stream: &Stream<'_>,
    out: &mut Dict<'_>,
    ctx: &mut ExtractionContext<'_>,
) -> Result<(), Unreadable> {
    let mut filters = stream
        .checked_filters()
        .map_err(|_| unreadable_filters(stream, ctx.pdf))?;
    if filters.first().is_some_and(|(f, _)| *f == Filter::Crypt) {
        filters.remove(0);
    }
    if filters.is_empty() {
        return Ok(());
    }

    out.insert(pdf_writer::Name(FILTER))
        .array()
        .items(filters.iter().map(|(f, _)| pdf_writer::Name(f.name())));
    let mut all = out.insert(pdf_writer::Name(DECODE_PARMS)).array();
    for (_, params) in &filters {
        if params.is_empty() {
            all.item(pdf_writer::Null);
        } else {
            params.write_direct(all.push(), ctx)?;
        }
    }
    Ok(())
}

/// What of `stream`'s filters can't be read: the entry or item, if it is one, else the stream.
fn unreadable_filters(stream: &Stream<'_>, pdf: &Pdf) -> Unreadable {
    let check = |key| match resolved_entry(stream.dict(), key, pdf)? {
        Some(Object::Array(items)) => checked_items(&items).try_for_each(|item| item.map(drop)),
        _ => Ok(()),
    };
    [F, FILTER, DP, DECODE_PARMS]
        .into_iter()
        .find_map(|key| check(key).err())
        .unwrap_or_else(|| unreadable_stream(stream))
}

const IGNORE_KEYS: &[&[u8]] = &[
    METADATA,
    STRUCT_PARENT,
    OC,
    AF,
    PT_DATA,
    REF,
    LAST_MODIFIED,
    PIECE_INFO,
    STRUCT_PARENTS,
    OPI,
];

fn write_dict(
    hayro_dict: &dict::Dict<'_>,
    pdf_dict: &mut Dict<'_>,
    ctx: &mut ExtractionContext<'_>,
    skip: &[&[u8]],
) -> Result<(), Unreadable> {
    for (name, val) in checked_entries(hayro_dict) {
        if skip.contains(&name.deref()) {
            continue;
        }

        if !IGNORE_KEYS.contains(&name.deref()) {
            val?.write_direct(pdf_dict.insert(pdf_writer::Name(name.deref())), ctx)
                .map_err(|e| e.inside(hayro_dict.obj_id()))?;
        }
    }
    Ok(())
}
