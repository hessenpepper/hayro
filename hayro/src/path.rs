use crate::{Renderer, convert_fill_rule, max_scale};
use hayro_interpret::{DrawMode, DrawProps, FillRule, StrokeProps};
use kurbo::{Affine, BezPath, Rect, Shape};
use std::f64::consts::SQRT_2;
use vello_cpu::RenderContext;

const MIN_DASH_PERIOD: f32 = 0.1;

impl Renderer<'_> {
    pub(super) fn set_stroke_properties(&mut self, stroke_props: &StrokeProps, is_text: bool) {
        let threshold = if is_text { 0.25 } else { 1.0 };

        // Text gets a lower minimum width, since 1.0 makes it look bold at low resolutions.
        let min_factor = max_scale(self.ctx.transform()) as f32;
        let mut line_width = stroke_props.line_width.max(0.01 / min_factor);
        let transformed_width = line_width * min_factor;

        if transformed_width < threshold && !self.inside_pattern {
            line_width /= transformed_width;
            line_width *= threshold;
        }

        // At most one pixel wide, round caps/joins look like square/bevel and are cheaper.
        let is_thin = transformed_width <= 1.0;
        let cap = match stroke_props.line_cap {
            kurbo::Cap::Round if is_thin => kurbo::Cap::Square,
            cap => cap,
        };
        let join = match stroke_props.line_join {
            kurbo::Join::Round if is_thin => kurbo::Join::Bevel,
            join => join,
        };

        let dash_period: f32 = stroke_props.dash_array.iter().sum();
        let dash_pattern = if dash_period * min_factor >= MIN_DASH_PERIOD {
            stroke_props.dash_array.iter().map(|n| *n as f64).collect()
        } else {
            kurbo::Dashes::new()
        };

        // TODO: Degenerate subpaths shouldn't be painted with square caps (ISO 32000-2 8.5.3.2).
        let stroke = kurbo::Stroke {
            width: line_width as f64,
            join,
            miter_limit: stroke_props.miter_limit as f64,
            start_cap: cap,
            end_cap: cap,
            dash_pattern,
            dash_offset: stroke_props.dash_offset as f64,
        };

        self.ctx.set_stroke(stroke);
    }

    pub(super) fn stroke_path(
        &mut self,
        path: &BezPath,
        props: DrawProps<'_>,
        stroke_props: &StrokeProps,
        is_text: bool,
    ) {
        self.apply_draw_props(&props);
        self.set_stroke_properties(stroke_props, is_text);

        let stroke = self.ctx.stroke();
        let extent = stroke_extent(stroke.width, stroke.miter_limit);
        let bbox = path.control_box().inflate(extent, extent);
        if self.misses_target(props.transform.transform_rect_bbox(bbox)) {
            return;
        }

        let bbox = || path.bounding_box();
        self.with_paint(&props.paint, bbox, true, |r| {
            if let Some(outline) = single_segment_outline(path, r.ctx.stroke()) {
                r.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
                r.ctx.fill_path(&outline);
            } else {
                r.ctx.stroke_path(path);
            }
        });
    }

    pub(super) fn fill_path(&mut self, path: &BezPath, props: DrawProps<'_>, fill_rule: FillRule) {
        let bbox = || path.bounding_box();
        self.fill(&props, fill_rule, bbox, |ctx| ctx.fill_path(path));
    }

    fn fill(
        &mut self,
        props: &DrawProps<'_>,
        fill_rule: FillRule,
        bbox: impl Fn() -> Rect,
        draw: impl FnOnce(&mut RenderContext),
    ) {
        self.apply_draw_props(props);
        self.with_paint(&props.paint, bbox, false, |r| {
            r.ctx.set_fill_rule(convert_fill_rule(fill_rule));
            draw(r.ctx);
        });
    }

    pub(super) fn draw_path<'a>(
        &mut self,
        path: &BezPath,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        match draw_mode {
            DrawMode::Fill(f) => {
                Self::fill_path(self, path, props, *f);
            }
            DrawMode::Stroke(s) => {
                Self::stroke_path(self, path, props, s, false);
            }
            DrawMode::Invisible => {}
        }
    }

    pub(super) fn draw_rect<'a>(
        &mut self,
        rect: &Rect,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        match draw_mode {
            DrawMode::Fill(fill_rule) => {
                self.fill(&props, *fill_rule, || *rect, |ctx| ctx.fill_rect(rect));
            }
            DrawMode::Stroke(s) => {
                let path = rect.to_path(0.1);
                Self::stroke_path(self, &path, props, s, false);
            }
            DrawMode::Invisible => {}
        }
    }
}

/// How far a stroke `width` wide can reach past its path, in the same units: half the width
/// times the miter limit (a miter join's tip) or times √2 (a square cap's corner), whichever
/// is more. The one rule for the renderer's culling (`stroke_path`) and the display list's
/// stroke boxes; `display_list::miter_tip_and_square_cap` in `hayro-tests` fails if a
/// recorded box falls short of what the renderer draws.
pub(crate) fn stroke_extent(width: f64, miter_limit: f64) -> f64 {
    width / 2.0 * miter_limit.max(SQRT_2)
}

// Display-list replay: `draw_path` and `draw_rect` above, for a plain colour.
impl Renderer<'_> {
    fn fill_path_rgba(
        &mut self,
        path: &BezPath,
        transform: Affine,
        rgba: [u8; 4],
        blend: hayro_interpret::BlendMode,
        fill_rule: FillRule,
    ) {
        self.ctx.set_fill_rule(convert_fill_rule(fill_rule));
        self.apply_plain(transform, blend);
        self.set_plain_color(rgba);
        self.ctx.fill_path(path);
    }

    fn stroke_path_rgba(
        &mut self,
        path: &BezPath,
        transform: Affine,
        rgba: [u8; 4],
        blend: hayro_interpret::BlendMode,
        stroke_props: &StrokeProps,
    ) {
        self.apply_plain(transform, blend);
        self.set_stroke_properties(stroke_props, false);
        self.set_plain_color(rgba);
        if let Some(outline) = single_segment_outline(path, self.ctx.stroke()) {
            self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
            self.ctx.fill_path(&outline);
        } else {
            self.ctx.stroke_path(path);
        }
    }

    pub(crate) fn draw_path_rgba(
        &mut self,
        path: &BezPath,
        transform: Affine,
        rgba: [u8; 4],
        blend: hayro_interpret::BlendMode,
        draw_mode: &DrawMode,
    ) {
        match draw_mode {
            DrawMode::Fill(f) => self.fill_path_rgba(path, transform, rgba, blend, *f),
            DrawMode::Stroke(s) => self.stroke_path_rgba(path, transform, rgba, blend, s),
            DrawMode::FillAndStroke(f, s) => {
                self.fill_path_rgba(path, transform, rgba, blend, *f);
                self.stroke_path_rgba(path, transform, rgba, blend, s);
            }
            DrawMode::Invisible => {}
        }
    }

    pub(crate) fn draw_rect_rgba(
        &mut self,
        rect: &Rect,
        transform: Affine,
        rgba: [u8; 4],
        blend: hayro_interpret::BlendMode,
        draw_mode: &DrawMode,
    ) {
        match draw_mode {
            DrawMode::Fill(fill_rule) => {
                self.ctx.set_fill_rule(convert_fill_rule(*fill_rule));
                self.apply_plain(transform, blend);
                self.set_plain_color(rgba);
                self.ctx.fill_rect(rect);
            }
            DrawMode::Stroke(s) => {
                let path = rect.to_path(0.1);
                self.stroke_path_rgba(&path, transform, rgba, blend, s);
            }
            DrawMode::FillAndStroke(fill_rule, s) => {
                self.draw_rect_rgba(rect, transform, rgba, blend, &DrawMode::Fill(*fill_rule));
                let path = rect.to_path(0.1);
                self.stroke_path_rgba(&path, transform, rgba, blend, s);
            }
            DrawMode::Invisible => {}
        }
    }
}

fn single_segment_outline(path: &BezPath, stroke: &kurbo::Stroke) -> Option<BezPath> {
    use kurbo::{Cap, PathEl};

    if !stroke.dash_pattern.is_empty() || stroke.start_cap != stroke.end_cap {
        return None;
    }

    let (p0, p1) = match path.elements() {
        [PathEl::MoveTo(p0), PathEl::LineTo(p1)] => (*p0, *p1),
        _ => return None,
    };

    let d = p1 - p0;
    let len = d.hypot();
    if len <= 0.0 || !len.is_finite() {
        return None;
    }

    let half = 0.5 * stroke.width;
    let dir = d / len;
    let n = kurbo::Vec2::new(-dir.y, dir.x) * half;
    let (a, b) = match stroke.start_cap {
        Cap::Butt => (p0, p1),
        Cap::Square => (p0 - dir * half, p1 + dir * half),
        Cap::Round => return None,
    };

    Some(BezPath::from_vec(vec![
        PathEl::MoveTo(a + n),
        PathEl::LineTo(b + n),
        PathEl::LineTo(b - n),
        PathEl::LineTo(a - n),
        PathEl::ClosePath,
    ]))
}
