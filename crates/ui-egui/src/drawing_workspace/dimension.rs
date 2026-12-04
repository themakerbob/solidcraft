//! The Drawing workspace's Dimension tool, as the sketch's: pick one edge of a view for its length,
//! or a circle's or an arc's radius or diameter; pick a second for the distance between the two, or
//! the angle between two lines that aren't parallel. A cylinder seen side on shows no circle: one of
//! its two outline lines, or both, gives its diameter. Once the picks say what it measures, the
//! dimension follows the pointer until a click on the sheet, or Enter, places it, horizontal, vertical or
//! aligned by where the pointer is ([`linear_axis`], the sketch tool's rule) and
//! an angle in the sector the pointer is in ([`in_sector`]). A click on another
//! edge of the same view while one is picked takes it as the second pick.
//!
//! A drawing's dimensions are reference dimensions: each measures the view as it shows the model
//! and never drives it. The preview is `drawing.dimension.add` itself, dry run with the pointer as
//! its place (`line_through_mm`, or a radius's `text_to_mm`), so it is laid out as the placed one will be; the click adds the
//! same thing, and Enter adds it where the preview is ([`place_preview`]). Esc drops the picks, then leaves the tool,
//! through the workspace's own Esc.
use serde_json::{Value, json};
use solidcore_record::{Seg2, Vec2, Vec3};
use solidcraft_engine::sketch::{LinearAxis, in_sector, linear_axis};
use solidcraft_engine::{
    doc::{drawing::dimension::{CornerPick, EdgePick}, ids},
    drawing_scene,
    geom::{PlaneGeom, Seg2Geom, Vec2Geom},
};
use solidcraft_kernel::hlr::Source;
use solidcraft_theme::Tokens;

use super::close_panel;
use crate::{
    SolveApp,
    drawing_sheet_page::OnScreen,
    ui_kit::{self, Button},
};

const COMMAND: &str = "drawing.dimension.add";
/// How finely a preview's curves and letters are flattened, on paper: finer than the sheet needs at
/// any zoom it shows a dimension being placed at.
const PREVIEW_TOLERANCE_MM: f64 = 0.01;
/// How far the pointer moves on paper, in screen points, before the preview is laid out again.
const RELAYOUT_PX: f64 = 1.0;
/// Two lines whose directions' cross product is under this are parallel.
const PARALLEL: f64 = 1e-6;

/// The tool's picks and its preview, on one sheet as of one revision of the design.
pub(super) struct Draft {
    sheet: u64,
    revision: u64,
    view: u64,
    picks: Vec<Picked>,
    /// A straight edge picked alone makes the body's overall width or height, rounded corners
    /// included, not the edge's own length: set by a double-click on the edge or the panel's option.
    overall: bool,
    preview: Option<Preview>,
}

/// What the pointer did on the sheet this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Clicks {
    /// A click that isn't the second of a double-click.
    pub clicked: bool,
    /// A double-click.
    pub double: bool,
}

impl Clicks {
    /// The frame's clicks from egui's two answers. A user's double-click is two frames: the first
    /// click only `clicked`, the second `clicked` and `double_clicked` both, which is the
    /// double-click alone, not another click for the tool to place something with.
    pub(crate) fn of_frame(clicked: bool, double_clicked: bool) -> Clicks {
        Clicks { clicked: clicked && !double_clicked, double: double_clicked }
    }

    /// Whether this frame offers the overall size option (a hint at the panel's checkbox): a
    /// double-click, on a draft that offers it, on the edge it picked (`on_picked_edge` is only asked
    /// when the rest holds). It sets nothing.
    pub(crate) fn offers_overall(self, offers: bool, on_picked_edge: impl FnOnce() -> bool) -> bool {
        self.double && offers && on_picked_edge()
    }
}

impl Draft {
    /// Whether the picks are one straight edge that runs across or up the sheet, the only thing an
    /// overall size is asked of: a slanted edge is not offered it, since it would measure the edge.
    fn offers_overall(&self) -> bool {
        matches!(self.picks.as_slice(), [one] if matches!(one.shape, Shape::Straight([a, b]) if overall_direction(a, b).is_some()))
    }

    /// Asks for the body's overall size (or the edge's own length) when [`Draft::offers_overall`].
    fn set_overall(&mut self, on: bool) {
        if self.offers_overall() {
            self.overall = on;
            self.preview = None;
        }
    }
}

/// Sets the open draft's overall size option, as the panel's checkbox does. Whether the draft offers it.
pub(crate) fn set_overall(app: &mut SolveApp, on: bool) -> bool {
    app.drawing_workspace.dimension.as_mut().is_some_and(|draft| {
        draft.set_overall(on);
        draft.offers_overall()
    })
}

/// What a click would pick where the pointer is, looked up once for each place the pointer rests:
/// it is shaded before the click, as a sketch shades the curve under the pointer.
pub(super) struct Hover {
    sheet: u64,
    revision: u64,
    at: Vec2,
    hit: Option<(u64, Picked)>,
}

/// A line picked on a view: what drew it, how `drawing.dimension.add` names that, and its shape on
/// paper.
#[derive(Clone, Debug)]
pub(crate) struct Picked {
    body: String,
    of: Of,
    path: Vec<u64>,
    shape: Shape,
    /// Its stroke on paper, as the view drew it when it was picked: the draft ends with the
    /// revision, so it never outlives a moved view.
    stroke: Vec<Seg2>,
}

/// What drew a picked line: an edge of the body, or the outline (silhouette) of its curved face, by
/// their index among the body's edges or faces. A cylinder seen side on shows two outline lines.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Of {
    Edge(usize),
    Outline(usize),
}

/// What a picked edge is on paper, read from the stroke the view draws for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Shape {
    /// A line from one end to the other.
    Straight([Vec2; 2]),
    /// A circle or an arc about its centre.
    Round(Vec2),
    /// A genuine model vertex, with its paper and design coordinates.
    Point(Vec2, Vec3),
    SilhouettePoint(Vec2, bool, bool),
    /// Neither: a spline, or an ellipse a tilted circle makes.
    Other,
}

/// The dimension the picks make with the pointer at `at`, drawn as it will be placed.
struct Preview {
    at: Vec2,
    /// The dimension alone on its sheet, as the sheet will draw it once placed.
    marks: Option<crate::drawing_sheet_page::Marks>,
    /// Why the engine won't place it here, when it won't (#20181): the panel says so before the
    /// click, where the preview would otherwise just be missing.
    refused: Option<String>,
}

/// What a stroke drawn on paper is: one line (its pieces on one line, as hidden-line removal
/// splits it), a circle or an arc, or something else.
pub(crate) fn shape_of(path: &[Seg2]) -> Shape {
    let mut ends: Vec<Vec2> = Vec::new();
    let mut centre = None;
    for seg in path {
        match *seg {
            Seg2::Line { a, b } => ends.extend([a, b]),
            Seg2::Arc { center, .. } => centre = Some(center),
            _ => return Shape::Other,
        }
    }
    if let Some(centre) = centre {
        return if ends.is_empty() { Shape::Round(centre) } else { Shape::Other };
    }
    let (Some(first), Some(last)) = (ends.first().copied(), ends.last().copied()) else { return Shape::Other };
    let Some(dir) = (last - first).normalized() else { return Shape::Other };
    let len = first.dist(last);
    if ends.iter().any(|p| (*p - first).cross(dir).abs() > 1e-6 * len.max(1.0)) {
        return Shape::Other;
    }
    let along = |p: &Vec2| (*p - first).dot(dir);
    let lo = ends.iter().copied().min_by(|p, q| along(p).total_cmp(&along(q))).unwrap_or(first);
    let hi = ends.iter().copied().max_by(|p, q| along(p).total_cmp(&along(q))).unwrap_or(last);
    Shape::Straight([lo, hi])
}

/// A linear dimension's direction as `drawing.dimension.add` takes it, square to a line running
/// along `dir`: horizontal or vertical when that is one, else along it.
fn across(dir: Vec2) -> Value {
    let n = dir.perp();
    if n.y.abs() <= PARALLEL * n.len() {
        json!("horizontal")
    } else if n.x.abs() <= PARALLEL * n.len() {
        json!("vertical")
    } else {
        json!({"along": [n.x, n.y]})
    }
}

fn axis_name(axis: LinearAxis) -> &'static str {
    match axis {
        LinearAxis::Aligned => "aligned",
        LinearAxis::Horizontal => "horizontal",
        LinearAxis::Vertical => "vertical",
    }
}

/// Where two lines meet on paper, and the smaller angle between them there as the layout draws it
/// (the first ray and the sweep): the frame [`in_sector`] tests the pointer against.
fn smaller_angle(a: [Vec2; 2], b: [Vec2; 2]) -> Option<(Vec2, Vec2, f64)> {
    let (da, db) = ((a[1] - a[0]).normalized()?, (b[1] - b[0]).normalized()?);
    let turn = da.perp().dot(db);
    if turn.abs() < PARALLEL {
        return None;
    }
    let vertex = a[0] + da * ((b[0] - a[0]).perp().dot(db) / turn);
    let ray = |p: Vec2, q: Vec2| (if p.dist(vertex) >= q.dist(vertex) { p } else { q } - vertex).normalized();
    let (from_a, from_b) = (ray(a[0], a[1]).unwrap_or(da), ray(b[0], b[1]).unwrap_or(db));
    let from_b = if from_a.dot(from_b) < 0.0 { -from_b } else { from_b };
    let cross = from_a.perp().dot(from_b);
    let d0 = if cross >= 0.0 { from_a } else { from_b };
    Some((vertex, d0, cross.abs().atan2(from_a.dot(from_b))))
}

impl Picked {
    fn index(&self) -> usize {
        match self.of {
            Of::Edge(index) | Of::Outline(index) => index,
        }
    }

    /// The edge, or the outline's face: both are named by the body, the index and the path.
    fn edge(&self) -> Value {
        json!({"body": self.body, "index": self.index(), "path": self.path})
    }

    fn centre(&self) -> Value {
        json!({"centre": {"body": self.body, "index": self.index()}, "path": self.path})
    }

    fn is_outline(&self) -> bool {
        matches!(self.of, Of::Outline(_))
    }

    /// Whether `other` is this pick again: the same edge, or the same outline line (a cylinder's two
    /// outline lines share their face, so their strokes tell them apart).
    fn same(&self, other: &Picked) -> bool {
        if matches!(self.shape, Shape::SilhouettePoint(..)) || matches!(other.shape, Shape::SilhouettePoint(..)) {
            return self.body == other.body && self.of == other.of && self.path == other.path && self.shape == other.shape;
        }
        if matches!(self.shape, Shape::Point(..)) || matches!(other.shape, Shape::Point(..)) {
            return matches!((self.shape, other.shape), (Shape::Point(_, a), Shape::Point(_, b)) if a == b)
                && self.body == other.body && self.path == other.path;
        }
        self.body == other.body && self.of == other.of && self.path == other.path && (!self.is_outline() || self.stroke == other.stroke)
    }

    /// One end of a straight edge, preferably named by its body's meeting edges
    /// to disambiguate touching bodies. Resolve against the drawing view's source.
    fn end(&self, source: &solidcraft_engine::Session) -> Option<Value> {
        let pick = EdgePick::Index { body: self.body.clone(), index: self.index() };
        if let Ok(edges) = source.doc.edge_corner_edges(&source.model, &pick, &self.path) {
            let edges: Vec<Value> = edges.into_iter().map(|index| json!({"body": self.body, "index": index})).collect();
            return Some(json!({"edges": edges, "path": self.path}));
        }
        if let Ok([start, _]) = source.doc.edge_line(&source.model, &pick, &self.path) {
            return Some(json!({"point": [start.x, start.y, start.z], "path": self.path}));
        }
        // A circular rim seen edge-on is a straight stroke. Its centre is on
        // that projected line, so it is a valid anchor for perpendicular distance.
        source.doc.corner_reference(&source.model, &CornerPick::Centre(pick), &self.path).ok()?;
        Some(self.centre())
    }
}

/// The `kind` of `drawing.dimension.add` the picks make with the pointer at `at`, as the sketch's
/// Dimension tool reads the same picks: one line its length, one circle or arc its size, two lines
/// the angle between them or, parallel, the distance across them, a line and a circle from the line
/// to the centre, two circles between their centres. A cylinder seen side on is measured by its
/// outline: one of its outline lines, or both, is its Ø. An outline with anything else measures nothing.
pub(crate) fn kind_for(app: &SolveApp, view: u64, picks: &[Picked], at: Vec2) -> Option<Value> {
    // Use the same source model as the drawing view, including imported components.
    let drawing = app.session.drawing(COMMAND).ok()?;
    let resolved = drawing.resolve_view(view).ok()?;
    let mut sessions = solidcraft_engine::drawing_view::ViewSessions::new(&app.session);
    let source = sessions.of(&resolved).ok()?;
    if picks.iter().any(|p| matches!(p.shape, Shape::SilhouettePoint(..))) {
        let [first, second] = picks else { return None };
        let anchor = |p: &Picked| -> Option<(Vec2, Value)> {
            match p.shape {
                Shape::SilhouettePoint(at, positive, end) => Some((at, json!({"silhouette": {"face": p.edge(), "positive": positive, "end": end}}))),
                Shape::Point(at, model) => Some((at, json!({"corner": {"point": [model.x, model.y, model.z], "path": p.path}}))),
                Shape::Round(at) => Some((at, json!({"corner": p.centre()}))),
                _ => None,
            }
        };
        let (a, pa) = anchor(first)?;
        let (b, pb) = anchor(second)?;
        return Some(json!({"projected_points": {"a": pa, "b": pb, "direction": axis_name(linear_axis(a, b, at))}}));
    }
    if let Some(first) = picks.iter().find(|p| p.is_outline()) {
        let Shape::Straight([a, b]) = first.shape else { return None };
        let face = source.doc.face_reference(&source.model, &EdgePick::Index { body: first.body.clone(), index: first.index() }, &first.path).ok()?;
        let generators = source.doc.cylinder_generators(&source.model, &face, &resolved.basis).ok()?;
        let frame = drawing_scene::cached_view_frame(&app.session, drawing.id, view)?;
        let centre = drawing.view_centre(view).ok()?;
        let dir = (b - a).normalized()?;
        let side = |p: Vec2| {
            let distance = |i: usize| (frame.to_paper(generators[i][0]) + centre - p).cross(dir).abs();
            let (x, y) = (distance(0), distance(1));
            if x.min(y) > 1e-4 || (x-y).abs() < 1e-6 { None } else { Some(x < y) }
        };
        let positive = side(a)?;
        if picks.len() == 2 {
            if let Some(other) = picks.iter().find(|p| !p.is_outline()) {
                if let Shape::Straight(line) = other.shape {
                    let (vertex, d0, sweep) = smaller_angle([a, b], line)?;
                    let t = at - vertex;
                    let other_side = !(in_sector(d0, sweep, t) || in_sector(-d0, sweep, t));
                    return Some(json!({"silhouette_angle": {"face": first.edge(), "positive": positive, "edge": other.edge(), "other_side": other_side}}));
                }
            }
        }
        let (opposite, direction) = match picks {
            [_] => (false, json!(axis_name(linear_axis(a, b, at)))),
            [_, second] if second.is_outline() && second.body == first.body && second.of == first.of && second.path == first.path => {
                let Shape::Straight([p, _]) = second.shape else { return None };
                if side(p)? == positive { return None; }
                (true, across(dir))
            }
            _ => return None,
        };
        return Some(json!({"silhouette_length": {"face": first.edge(), "positive": positive, "opposite": opposite, "direction": direction}}));
    }
    Some(match picks {
        [one] => match one.shape {
            Shape::Straight([a, b]) => json!({"length": {"edge": one.edge(), "direction": axis_name(linear_axis(a, b, at))}}),
            Shape::Round(_) => json!({"radial": {"edge": one.edge()}}),
            Shape::SilhouettePoint(..) | Shape::Point(..) | Shape::Other => return None,
        },
        [first, second] => match (first.shape, second.shape) {
            (Shape::Point(a, p), Shape::Point(b, q)) => json!({"linear": {
                "a": {"point": [p.x, p.y, p.z], "path": first.path},
                "b": {"point": [q.x, q.y, q.z], "path": second.path},
                "direction": axis_name(linear_axis(a, b, at))}}),
            (Shape::Point(a, p), Shape::Round(b)) => json!({"linear": {
                "a": {"point": [p.x, p.y, p.z], "path": first.path}, "b": second.centre(),
                "direction": axis_name(linear_axis(a, b, at))}}),
            (Shape::Round(a), Shape::Point(b, q)) => json!({"linear": {
                "a": first.centre(), "b": {"point": [q.x, q.y, q.z], "path": second.path},
                "direction": axis_name(linear_axis(a, b, at))}}),
            (Shape::Point(_, p), Shape::Straight([a, b])) => json!({"linear": {
                "a": {"point": [p.x, p.y, p.z], "path": first.path}, "b": second.end(source)?,
                "direction": across((b - a).normalized()?)}}),
            (Shape::Straight([a, b]), Shape::Point(_, q)) => json!({"linear": {
                "a": first.end(source)?, "b": {"point": [q.x, q.y, q.z], "path": second.path},
                "direction": across((b - a).normalized()?)}}),
            (Shape::Straight(a), Shape::Straight(b)) => match smaller_angle(a, b) {
                Some((vertex, d0, sweep)) => {
                    let t = at - vertex;
                    let other_side = !(in_sector(d0, sweep, t) || in_sector(-d0, sweep, t));
                    json!({"angle": {"a": first.edge(), "b": second.edge(), "other_side": other_side}})
                }
                None => {
                    let dir = (a[1] - a[0]).normalized()?;
                    json!({"linear": {"a": first.end(source)?, "b": second.end(source)?, "direction": across(dir)}})
                }
            },
            (Shape::Straight([p, q]), Shape::Round(_)) => {
                json!({"linear": {"a": second.centre(), "b": first.end(source)?, "direction": across((q - p).normalized()?)}})
            }
            (Shape::Round(_), Shape::Straight([p, q])) => {
                json!({"linear": {"a": first.centre(), "b": second.end(source)?, "direction": across((q - p).normalized()?)}})
            }
            (Shape::Round(c), Shape::Round(d)) => {
                json!({"linear": {"a": first.centre(), "b": second.centre(), "direction": axis_name(linear_axis(c, d, at))}})
            }
            _ => return None,
        },
        _ => return None,
    })
}

pub(super) fn panel(app: &mut SolveApp, ui: &mut egui::Ui) {
    let picked = app.drawing_workspace.dimension.as_ref().is_some_and(|draft| !draft.picks.is_empty());
    let refused = refusal(app).map(str::to_owned);
    let key = match (picked, &refused) {
        (true, Some(_)) => "ui.drawing_dimension_tool.refused",
        (true, None) => "ui.drawing_dimension_tool.place",
        (false, _) => "ui.drawing_dimension_tool.pick",
    };
    let text = match &refused {
        Some(reason) => solidcraft_ui_text::format(key, &[("reason", reason)]),
        None => solidcraft_ui_text::tr_by_id(key).to_owned(),
    };
    // The option is for a lone straight edge: what it picks stays the edge's own length without it.
    let straight = app.drawing_workspace.dimension.as_ref().is_some_and(Draft::offers_overall);
    let mut overall = app.drawing_workspace.dimension.as_ref().is_some_and(|draft| draft.overall);
    let close = super::inset(ui, |ui| {
        ui_kit::text(ui, &text, ui_kit::Text::Note(key));
        if straight && ui_kit::checkbox(ui, tr!("ui.drawing_dimension_tool.overall"), &mut overall).changed() {
            set_overall(app, overall);
        }
        ui.separator();
        ui_kit::button(ui, tr!("ui.cancel"), Button::Normal).clicked()
    });
    if close {
        close_panel(app);
    }
}

/// Why the dimension can't go where the pointer is, as the engine says, while it can't (#20181).
pub(crate) fn refusal(app: &SolveApp) -> Option<&str> {
    app.drawing_workspace.dimension.as_ref()?.preview.as_ref()?.refused.as_deref()
}

/// The engine's reason without the command's name in front, in the user's language where known.
fn reason(error: &solidcraft_engine::EngineError) -> String {
    let text = error.to_string();
    let prefix = format!("invalid parameters for `{COMMAND}`: ");
    crate::i18n::tr_diagnostic(text.strip_prefix(&prefix).unwrap_or(&text))
}

/// Whether the tool has picked something for the dimension it is making.
pub(crate) fn has_picks(app: &SolveApp) -> bool {
    app.drawing_workspace.dimension.as_ref().is_some_and(|draft| !draft.picks.is_empty())
}

/// Drops the tool's picks, keeping the tool: the first Esc, as in the sketch. Whether there were any.
pub(crate) fn clear_picks(app: &mut SolveApp) -> bool {
    app.drawing_workspace.dimension.take().is_some_and(|draft| !draft.picks.is_empty())
}

/// The line under `point`, picked: on a drawn view, an edge of a body or the outline of its curved face.
fn pick(app: &mut SolveApp, sheet: u64, point: Vec2, band: f64) -> Result<Option<(u64, Picked)>, String> {
    let Some(hit) = drawing_scene::line_at(&mut app.session, sheet, point, band).map_err(|error| error.to_string())? else { return Ok(None) };
    let of = match hit.source {
        Source::Edge { edge, .. } => Of::Edge(edge),
        Source::Silhouette { face } => Of::Outline(face),
    };
    let mut shape = shape_of(&hit.path);
    // Only snap to verified model vertices, not HLR clipping points or arc extrema.
    if let (Of::Edge(index), Shape::Straight([a, b])) = (of, shape) {
        if let Some((paper, model)) = vertex_snap(app, hit.view, &hit.body.body, &hit.body.path, index, [a, b], point, band) {
            shape = Shape::Point(paper, model);
        }
    }
    if let (Of::Outline(index), Shape::Straight([a, b])) = (of, shape) {
        if let Some((paper, positive, end)) = silhouette_snap(app, hit.view, &hit.body.body, &hit.body.path, index, [a,b], point, band) {
            shape = Shape::SilhouettePoint(paper, positive, end);
        }
    }
    Ok(Some((hit.view, Picked { body: hit.body.body, of, path: hit.body.path, shape, stroke: hit.path })))
}

/// Snap only to analytic generator endpoints matching the picked visible stroke.
fn silhouette_snap(app: &SolveApp, view: u64, body: &str, path: &[u64], index: usize,
    [a,b]: [Vec2;2], pointer: Vec2, band: f64) -> Option<(Vec2,bool,bool)> {
    let drawing = app.session.drawing(COMMAND).ok()?;
    let resolved = drawing.resolve_view(view).ok()?;
    let mut sessions = solidcraft_engine::drawing_view::ViewSessions::new(&app.session);
    let source = sessions.of(&resolved).ok()?;
    let face = source.doc.face_reference(&source.model, &EdgePick::Index { body: body.to_owned(), index }, path).ok()?;
    let generators = source.doc.cylinder_generators(&source.model, &face, &resolved.basis).ok()?;
    let frame = drawing_scene::cached_view_frame(&app.session, drawing.id, view)?;
    let centre = drawing.view_centre(view).ok()?;
    let dir = (b-a).normalized()?;
    let mut best = None;
    let mut distance = band;
    for (side, ends) in generators.iter().enumerate() {
        for (end, model) in ends.iter().enumerate() {
            let paper = frame.to_paper(*model) + centre;
            if (paper-a).cross(dir).abs() > 1e-4 || paper.dist(a).min(paper.dist(b)) > 1e-4 { continue; }
            let d = pointer.dist(paper);
            if d <= distance { distance = d; best = Some((paper, side == 0, end == 1)); }
        }
    }
    best
}

/// Match the visible stroke to the full projected model edge before snapping.
fn vertex_snap(app: &SolveApp, view: u64, body: &str, path: &[u64], index: usize,
    [a, b]: [Vec2; 2], pointer: Vec2, band: f64) -> Option<(Vec2, Vec3)> {
    let drawing = app.session.drawing(COMMAND).ok()?;
    let resolved = drawing.resolve_view(view).ok()?;
    let mut sessions = solidcraft_engine::drawing_view::ViewSessions::new(&app.session);
    let source = sessions.of(&resolved).ok()?;
    let pick = EdgePick::Index { body: body.to_owned(), index };
    let [mut p, mut q] = source.doc.edge_line(&source.model, &pick, path).ok()?;
    let delta = (resolved.basis.to_local(q) - resolved.basis.to_local(p)) * resolved.scale.value.factor();
    let run = b - a;
    let tolerance = 1e-5 * run.len().max(1.0);
    if (delta - run).len() > tolerance {
        if (delta + run).len() > tolerance { return None; }
        std::mem::swap(&mut p, &mut q);
    }
    let (paper, model) = if pointer.dist(a) <= pointer.dist(b) { (a, p) } else { (b, q) };
    if pointer.dist(paper) > band { return None; }
    source.doc.corner_reference(&source.model, &CornerPick::Point(model), path).ok()?;
    Some((paper, model))
}

/// The overall size of the body of a lone straight edge, when the draft asks for it: along the edge,
/// as the view shows it, so the end edge of a plate with rounded corners gives the plate's width. An
/// edge that is neither across nor up the sheet (slanted) has none.
fn overall_kind(draft: &Draft) -> Option<Value> {
    let [one] = draft.picks.as_slice() else { return None };
    let Shape::Straight([a, b]) = one.shape else { return None };
    if !draft.overall {
        return None;
    }
    let direction = overall_direction(a, b)?;
    Some(json!({"overall": {"body": one.body, "path": one.path, "direction": direction}}))
}

/// Which way an overall size along the straight edge from `a` to `b` on paper reads: `horizontal` for an
/// edge across the sheet, `vertical` for one up it, none for a slanted one. The same tolerance as a
/// picked edge's straightness ([`PARALLEL`]).
pub(crate) fn overall_direction(a: Vec2, b: Vec2) -> Option<&'static str> {
    let run = b - a;
    if run.y.abs() <= PARALLEL * run.x.abs().max(1.0) {
        Some("horizontal")
    } else if run.x.abs() <= PARALLEL * run.y.abs().max(1.0) {
        Some("vertical")
    } else {
        None
    }
}

/// What `drawing.dimension.add` takes for the picks with the text at `at`, or `None` when they make
/// no dimension.
fn params_for(app: &SolveApp, draft: &Draft, at: Vec2) -> Option<Value> {
    let kind = overall_kind(draft).or_else(|| kind_for(app, draft.view, &draft.picks, at))?;
    // A radius's text goes where the pointer is, its leader turned to it; the others' line or arc
    // passes through the pointer, their text on it, as a sketch dimension's line does.
    let drag = if kind.get("radial").is_some() { "text_to_mm" } else { "line_through_mm" };
    let mut params = json!({"view": ids::encode(draft.view), "kind": kind});
    params[drag] = json!([at.x, at.y]);
    Some(params)
}

/// The dimension the picks make with the pointer at `at`, drawn as the placed one will be: the same
/// group from the same layout, at its paper size, so the preview is what the click places.
fn preview(app: &mut SolveApp, draft: &Draft, at: Vec2) -> Option<Preview> {
    let params = params_for(app, draft, at)?;
    Some(match solidcraft_engine::cmd::drawing_dimension_preview(&app.session, &params) {
        Ok(scene) => Preview { at, marks: Some(crate::drawing_sheet_page::Marks::of(&scene, 0, PREVIEW_TOLERANCE_MM)), refused: None },
        Err(error) => Preview { at, marks: None, refused: Some(reason(&error)) },
    })
}

/// Adds the dimension the picks make with its text at `at`, as a click there does; on a refusal the
/// status bar says why and the picks stay. Whether it was added.
fn place(app: &mut SolveApp, draft: &Draft, at: Vec2) -> bool {
    let Some(params) = params_for(app, draft, at) else {
        app.set_status(tr!("ui.drawing_dimension_tool.measures_nothing"), true);
        return false;
    };
    // `run` puts a refusal's reason in the status bar itself.
    app.run(COMMAND, params).is_ok()
}

/// Enter (#22661): places the dimension where its preview is, the place the tool last laid it out,
/// as a click there would. Whether the tool took the key: only while a preview of the picks shows
/// on the drawing's open sheet, as of this revision; otherwise Enter is left to the rest of the app.
pub(crate) fn place_preview(app: &mut SolveApp) -> bool {
    let revision = app.session.revision;
    let sheet = crate::drawing_sheet_page::active_sheet(app);
    let Some(draft) = app.drawing_workspace.dimension.take() else { return false };
    let Some(at) = draft.preview.as_ref().map(|p| p.at).filter(|_| Some(draft.sheet) == sheet && draft.revision == revision) else {
        app.drawing_workspace.dimension = Some(draft);
        return false;
    };
    if !place(app, &draft, at) {
        app.drawing_workspace.dimension = Some(draft);
    }
    true
}

/// Paints a picked edge's stroke, so the picks show.
fn paint_pick(painter: &egui::Painter, at: OnScreen, shape: Shape, path: &[Seg2]) {
    let stroke = egui::Stroke::new(2.5, Tokens::get().accent);
    if let Shape::Point(p, _) | Shape::SilhouettePoint(p, _, _) = shape {
        painter.circle_stroke(at.screen(p), 5.0, stroke);
        return;
    }
    if let Shape::Straight([a, b]) = shape {
        painter.line_segment([at.screen(a), at.screen(b)], stroke);
        return;
    }
    for seg in path {
        let line: Vec<egui::Pos2> = (0..=24).map(|i| at.screen(seg.point_at(f64::from(i) / 24.0))).collect();
        painter.add(egui::Shape::line(line, stroke));
    }
}

/// The edge a click at `point` would pick, kept while the pointer rests there. None once the picks
/// are complete, where a click places the dimension instead.
fn hovered(app: &mut SolveApp, at: OnScreen, sheet: u64, point: Vec2, band: f64, more: bool) -> Option<(u64, Picked)> {
    if !more {
        app.drawing_workspace.dimension_hover = None;
        return None;
    }
    let revision = app.session.revision;
    let kept = app
        .drawing_workspace
        .dimension_hover
        .take()
        .filter(|h| h.sheet == sheet && h.revision == revision && h.at.dist(point) * at_scale(at) <= RELAYOUT_PX);
    let hover = kept.unwrap_or_else(|| Hover { sheet, revision, at: point, hit: pick(app, sheet, point, band).ok().flatten() });
    let hit = hover.hit.clone();
    app.drawing_workspace.dimension_hover = Some(hover);
    hit
}

pub(crate) fn on_sheet(app: &mut SolveApp, painter: &egui::Painter, at: OnScreen, sheet: u64, point: Vec2, band: f64, clicks: Clicks) {
    let Clicks { clicked, .. } = clicks;
    let revision = app.session.revision;
    let mut draft = app.drawing_workspace.dimension.take().filter(|draft| draft.sheet == sheet && draft.revision == revision);
    // A double-click on the lone picked straight edge only offers the overall size, pointing to the
    // panel's option: placing stays what it was, the edge's own length, until the option is ticked.
    if let Some(d) = &draft
        && let [only] = d.picks.as_slice()
        && clicks.offers_overall(
            d.offers_overall(),
            || matches!(pick(app, sheet, point, band), Ok(Some((view, ref hit))) if view == d.view && hit.same(only)),
        )
    {
        app.set_status(tr!("ui.drawing_dimension_tool.overall_hint"), false);
    }
    if clicked {
        let more = draft.as_ref().is_none_or(|draft| draft.picks.len() < 2);
        let hit = if more {
            match pick(app, sheet, point, band) {
                Ok(hit) => hit,
                Err(error) => {
                    app.set_status(error, true);
                    None
                }
            }
        } else {
            None
        };
        // A curve that is neither a line nor a face-on circle on paper (a fillet junction, a
        // tilted circle) has no dimension the engine measures: say so rather than pick it.
        let hit = match hit {
            Some((_, picked)) if picked.shape == Shape::Other && !picked.is_outline() => {
                app.set_status(tr!("ui.drawing_dimension_tool.curve"), true);
                None
            }
            hit => hit,
        };
        match (&mut draft, hit) {
            // A first pick, or another edge of the same view as the first.
            (None, Some((view, picked))) => draft = Some(Draft { sheet, revision, view, picks: vec![picked], overall: false, preview: None }),
            (Some(d), Some((view, picked))) if view == d.view && !d.picks.iter().any(|p| p.same(&picked)) => {
                // A second pick that makes no dimension with the first is refused with a reason,
                // rather than taken and then a place on the sheet asked for in vain (#20181).
                let mut picks = d.picks.clone();
                picks.push(picked);
                if kind_for(app, d.view, &picks, point).is_some() {
                    d.picks = picks;
                    d.preview = None;
                } else {
                    app.set_status(tr!("ui.drawing_dimension_tool.measures_nothing"), true);
                }
            }
            // Anywhere else: the dimension the picks make goes where the pointer is.
            (Some(d), _) => {
                if place(app, d, point) {
                    draft = None;
                }
            }
            (None, None) => {}
        }
    }
    // The edge a click would take is shaded before the click, as the sketch's Dimension tool shades
    // the curve under the pointer: an edge of the picked view that is not picked yet.
    let more = draft.as_ref().is_none_or(|draft| draft.picks.len() < 2);
    if let Some((view, edge)) = hovered(app, at, sheet, point, band, more)
        && draft.as_ref().is_none_or(|d| view == d.view && !d.picks.iter().any(|p| p.same(&edge)))
    {
        paint_pick(painter, at, edge.shape, &edge.stroke);
    }
    if let Some(d) = &mut draft {
        let stale = d.preview.as_ref().is_none_or(|p| p.at.dist(point) * at_scale(at) > RELAYOUT_PX);
        if stale {
            d.preview = preview(app, d, point);
        }
        for picked in &d.picks {
            paint_pick(painter, at, picked.shape, &picked.stroke);
        }
        // In the accent colour, as every preview on the sheet is; otherwise just as it will print.
        if let Some(marks) = d.preview.as_ref().and_then(|p| p.marks.as_ref()) {
            at.paint_preview(painter, marks, Vec2::ZERO, Tokens::get().accent);
        }
        painter.ctx().request_repaint();
    }
    app.drawing_workspace.dimension = draft;
}

/// Paper points per millimetre on screen.
fn at_scale(at: OnScreen) -> f64 {
    at.screen(Vec2::new(1.0, 0.0)).x as f64 - at.screen(Vec2::ZERO).x as f64
}

/// What is shaded under the pointer, for tests: its shape on paper.
#[cfg(test)]
pub(crate) fn hovered_shape(app: &SolveApp) -> Option<Shape> {
    app.drawing_workspace.dimension_hover.as_ref().and_then(|h| h.hit.as_ref().map(|(_, picked)| picked.shape))
}

/// The picks so far, for tests: their shapes on paper.
#[cfg(test)]
pub(crate) fn picked_shapes(app: &SolveApp) -> Vec<Shape> {
    app.drawing_workspace.dimension.as_ref().map(|d| d.picks.iter().map(|p| p.shape).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A box with a 6 mm hole through it inside component Block, and a front view of it.
    fn block_in_a_component() -> (SolveApp, Value, u64) {
        let mut s = solidcraft_engine::Session::default();
        let block = s.execute("component.create", &json!({"name": "Block"})).unwrap()["occurrence"].as_u64().unwrap();
        s.execute("solid.box", &json!({"length": 20, "width": 30, "height": 10, "body_name": "Block", "operation": "new"})).unwrap();
        s.execute("solid.hole", &json!({"position": [10, 15, 10], "direction": [0, 0, -1], "diameter": 6})).unwrap();
        s.execute("component.activate", &json!({"component": 0})).unwrap();
        s.execute("drawing.create", &json!({})).unwrap();
        let view = s.execute("drawing.view.base", &json!({"sheet": "Sheet 1", "scale": "1:1", "position_mm": [200, 150]})).unwrap()["view"].clone();
        (SolveApp::new(s, crate::Services::default()), view, block)
    }

    /// The index of Block's edge whose points all pass `on`.
    fn edge_of(app: &SolveApp, on: impl Fn(Vec3) -> bool) -> usize {
        let state = app.session.model.state();
        let mesh = state.body("Block").unwrap().mesh();
        mesh.edges.iter().position(|line| line.iter().all(|p| on(*p))).unwrap()
    }

    fn add(app: &mut SolveApp, view: &Value, kind: Value) -> Result<Value, String> {
        app.session.execute("drawing.dimension.add", &json!({"view": view, "kind": kind})).map_err(|e| e.to_string())
    }

    /// An edge picked on a part inside a component is dimensioned.
    #[test]
    fn an_edge_of_a_part_in_a_component_can_be_dimensioned() {
        let (mut app, view, block) = block_in_a_component();
        let index = edge_of(&app, |p| p.y.abs() < 1e-9 && p.z.abs() < 1e-9);
        let picked = Picked { body: "Block".into(), of: Of::Edge(index), path: vec![block], shape: Shape::Other, stroke: Vec::new() };
        add(&mut app, &view, json!({"length": {"edge": picked.edge()}})).unwrap();
    }

    /// Two parallel edges, and a hole's rim with an edge, picked on a part inside a component are
    /// dimensioned across: the picks' ends and centres carry the path too.
    #[test]
    fn two_picks_on_a_part_in_a_component_can_be_dimensioned_across() {
        let (mut app, view, block) = block_in_a_component();
        let bottom = edge_of(&app, |p| p.y.abs() < 1e-9 && p.z.abs() < 1e-9);
        let top = edge_of(&app, |p| p.y.abs() < 1e-9 && (p.z - 10.0).abs() < 1e-9);
        let rim = edge_of(&app, |p| (p.z - 10.0).abs() < 1e-9 && ((p.x - 10.0).hypot(p.y - 15.0) - 3.0).abs() < 1e-6);
        let pick = |index, shape| Picked { body: "Block".into(), of: Of::Edge(index), path: vec![block], shape, stroke: Vec::new() };
        let line = |z: f64| Shape::Straight([Vec2::new(0.0, z), Vec2::new(20.0, z)]);
        for picks in [[pick(bottom, line(0.0)), pick(top, line(10.0))], [pick(rim, Shape::Round(Vec2::new(10.0, 10.0))), pick(bottom, line(0.0))]] {
            let kind = kind_for(&app, ids::decode(view.as_str().unwrap()).unwrap(), &picks, Vec2::new(30.0, 5.0)).unwrap();
            add(&mut app, &view, kind.clone()).unwrap_or_else(|e| panic!("{kind}: {e}"));
        }
    }

    /// Dimensioning across edges whose corners touch another body names each corner by its body's
    /// edges instead of a bare point, avoiding "is a corner of more than one body" (#25108).
    #[test]
    fn touching_bodies_at_a_shared_corner_can_be_dimensioned() {
        let mut s = solidcraft_engine::Session::default();
        s.execute("solid.box", &json!({"length": 20, "width": 30, "height": 10, "corner": [0, 0, 0], "body_name": "Lower", "operation": "new"}))
            .unwrap();
        s.execute("solid.hole", &json!({"position": [10, 0, 5], "direction": [0, 1, 0], "diameter": 4, "targets": ["Lower"]})).unwrap();
        s.execute("solid.box", &json!({"length": 20, "width": 30, "height": 15, "corner": [0, 0, 10], "body_name": "Upper", "operation": "new"}))
            .unwrap();
        s.execute("drawing.create", &json!({})).unwrap();
        let view = s.execute("drawing.view.base", &json!({"sheet": "Sheet 1", "view": "front", "scale": "1:1", "position_mm": [200, 150]})).unwrap()
            ["view"]
            .clone();
        let mut app = SolveApp::new(s, crate::Services::default());

        // Sanity: a bare point at the shared corner is indeed refused as ambiguous.
        let bare = add(&mut app, &view, json!({"linear": {"a": [0, 0, 10], "b": [0, 0, 25], "direction": "vertical"}})).unwrap_err();
        assert!(bare.contains("is a corner of more than one body"), "{bare}");

        let edge_on = |app: &SolveApp, body: &str, on: &dyn Fn(Vec3) -> bool| -> usize {
            let state = app.session.model.state();
            let mesh = state.body(body).unwrap().mesh();
            mesh.edges.iter().position(|line| line.iter().all(|p| on(*p))).unwrap()
        };
        let pick = |body: &str, index: usize, shape| Picked { body: body.into(), of: Of::Edge(index), path: Vec::new(), shape, stroke: Vec::new() };
        let line = |z: f64| Shape::Straight([Vec2::new(0.0, z), Vec2::new(20.0, z)]);

        let upper_seam = edge_on(&app, "Upper", &|p| p.y.abs() < 1e-9 && (p.z - 10.0).abs() < 1e-9);
        let upper_top = edge_on(&app, "Upper", &|p| p.y.abs() < 1e-9 && (p.z - 25.0).abs() < 1e-9);
        let lower_seam = edge_on(&app, "Lower", &|p| p.y.abs() < 1e-9 && (p.z - 10.0).abs() < 1e-9);
        let lower_bot = edge_on(&app, "Lower", &|p| p.y.abs() < 1e-9 && p.z.abs() < 1e-9);
        let hole_rim = edge_on(&app, "Lower", &|p| p.y.abs() < 1e-9 && ((p.x - 10.0).hypot(p.z - 5.0) - 2.0).abs() < 1e-6);

        for (picks, want_value) in [
            ([pick("Upper", upper_seam, line(10.0)), pick("Upper", upper_top, line(25.0))], 15.0),
            ([pick("Lower", lower_bot, line(0.0)), pick("Lower", lower_seam, line(10.0))], 10.0),
            ([pick("Lower", hole_rim, Shape::Round(Vec2::new(10.0, 5.0))), pick("Lower", lower_seam, line(10.0))], 5.0),
        ] {
            let kind = kind_for(&app, ids::decode(view.as_str().unwrap()).unwrap(), &picks, Vec2::new(30.0, 12.0)).unwrap();
            let added = add(&mut app, &view, kind.clone()).unwrap_or_else(|e| panic!("{kind}: {e}"));
            let value = added["value"].as_f64().unwrap_or_else(|| panic!("no value in {added}"));
            assert!((value - want_value).abs() < 1e-6, "got {value}, expected {want_value}: {added}");
        }
    }

    /// Touching component occurrences sharing a world corner can also be dimensioned across (#25108).
    #[test]
    fn touching_component_occurrences_at_a_shared_corner_can_be_dimensioned() {
        let mut s = solidcraft_engine::Session::default();
        let occ1 = s.execute("component.create", &json!({"name": "Board"})).unwrap()["occurrence"].as_u64().unwrap();
        s.execute("solid.box", &json!({"length": 20, "width": 30, "height": 10, "corner": [0, 0, 0], "body_name": "Board", "operation": "new"}))
            .unwrap();
        s.execute("component.activate", &json!({"component": 0})).unwrap();
        let occ2 = s.execute("occurrence.copy", &json!({"component": "Board", "translate": [0, 0, 10]})).unwrap()["occurrence"].as_u64().unwrap();
        s.execute("drawing.create", &json!({})).unwrap();
        let view = s.execute("drawing.view.base", &json!({"sheet": "Sheet 1", "view": "front", "scale": "1:1", "position_mm": [200, 150]})).unwrap()
            ["view"]
            .clone();
        let mut app = SolveApp::new(s, crate::Services::default());

        let state = app.session.model.state();
        let mesh = state.body("Board").unwrap().mesh();
        let seam = mesh.edges.iter().position(|l| l.iter().all(|p| p.y.abs() < 1e-9 && p.z.abs() < 1e-9)).unwrap();
        let top = mesh.edges.iter().position(|l| l.iter().all(|p| p.y.abs() < 1e-9 && (p.z - 10.0).abs() < 1e-9)).unwrap();
        let line = |z: f64| Shape::Straight([Vec2::new(0.0, z), Vec2::new(20.0, z)]);
        let picks = [
            Picked { body: "Board".into(), of: Of::Edge(seam), path: vec![occ2], shape: line(10.0), stroke: Vec::new() },
            Picked { body: "Board".into(), of: Of::Edge(top), path: vec![occ2], shape: line(20.0), stroke: Vec::new() },
        ];
        let _ = occ1;
        let kind = kind_for(&app, ids::decode(view.as_str().unwrap()).unwrap(), &picks, Vec2::new(30.0, 15.0)).unwrap();
        let added = add(&mut app, &view, kind.clone()).unwrap_or_else(|e| panic!("{kind}: {e}"));
        let value = added["value"].as_f64().unwrap_or_else(|| panic!("no value in {added}"));
        assert!((value - 10.0).abs() < 1e-6, "got {value}, expected 10.0: {added}");
    }
}


// h31: use the existing associative centre annotation commands.
pub(super) fn centre_panel(app: &mut SolveApp, ui: &mut egui::Ui) {
    let old = app.drawing_workspace.centre_mode;
    ui.radio_value(&mut app.drawing_workspace.centre_mode, 0, "Centre mark");
    ui.radio_value(&mut app.drawing_workspace.centre_mode, 1, "Centre line (two edges or rims)");
    ui.radio_value(&mut app.drawing_workspace.centre_mode, 2, "Automatic marks on");
    ui.radio_value(&mut app.drawing_workspace.centre_mode, 3, "Automatic marks off");
    if old != app.drawing_workspace.centre_mode {
        app.drawing_workspace.centre_first = None;
    }
    let extension = app.drawing_workspace.centre_extension.get_or_insert(2.0);
    ui.add(egui::DragValue::new(extension).range(0.0..=20.0).speed(0.1).suffix(" mm"));
    ui.label(match app.drawing_workspace.centre_mode {
        0 => "Click a circular edge or arc.",
        1 if app.drawing_workspace.centre_first.is_some() => "Click a second parallel edge or circular rim in the same view.",
        1 => "Click a straight edge, cylinder silhouette or circular rim.",
        _ => "Click an edge in the target view.",
    });
    if ui_kit::button(ui, "Finish", Button::Normal).clicked() { close_panel(app); }
}

// Validate the actual model edge, including circular rims projected edge-on.
fn centre_anchor(app: &SolveApp, view: u64, edge: &Picked) -> Option<Vec2> {
    if edge.is_outline() { return None; }
    // A face-on analytic arc is already certified by the drawing projection.
    // Do not require a second, mesh-based circle fit just to highlight it.
    if let Shape::Round(c) = edge.shape { return Some(c); }
    let drawing = app.session.drawing(COMMAND).ok()?;
    let resolved = drawing.resolve_view(view).ok()?;
    let mut sessions = solidcraft_engine::drawing_view::ViewSessions::new(&app.session);
    let source = sessions.of(&resolved).ok()?;
    let pick = EdgePick::Index { body: edge.body.clone(), index: edge.index() };
    source.doc.corner_reference(&source.model, &CornerPick::Centre(pick), &edge.path).ok()?;
    match edge.shape {
        Shape::Straight([a,b]) => Some((a+b)*0.5),
        _ => None,
    }
}

// A straight projected stroke is a line unless it is a circular model rim.
fn centre_line_pick(app: &SolveApp, view: u64, edge: &Picked) -> Option<(Value, Option<[Vec2;2]>, Vec2)> {
    if let Some(c) = centre_anchor(app, view, edge) { return Some((edge.centre(), None, c)); }
    let Shape::Straight([a,b]) = edge.shape else { return None };
    let param = if edge.is_outline() {
        let drawing = app.session.drawing(COMMAND).ok()?;
        let resolved = drawing.resolve_view(view).ok()?;
        let mut sessions = solidcraft_engine::drawing_view::ViewSessions::new(&app.session);
        let source = sessions.of(&resolved).ok()?;
        let face = source.doc.face_reference(&source.model, &EdgePick::Index { body: edge.body.clone(), index: edge.index() }, &edge.path).ok()?;
        let generators = source.doc.cylinder_generators(&source.model, &face, &resolved.basis).ok()?;
        let frame = drawing_scene::cached_view_frame(&app.session, drawing.id, view)?;
        let centre = drawing.view_centre(view).ok()?;
        let dir = (b-a).normalized()?;
        let distance = |i: usize| (frame.to_paper(generators[i][0])+centre-a).cross(dir).abs();
        let (x,y) = (distance(0),distance(1));
        if x.min(y) > 1e-4 || (x-y).abs() < 1e-6 { return None; }
        json!({"silhouette_face": edge.edge(), "positive": x<y})
    } else {
        json!({"line_edge": edge.edge()})
    };
    Some((param, Some([a,b]), (a+b)*0.5))
}

pub(crate) fn centre_on_sheet(app: &mut SolveApp, painter: &egui::Painter, at: OnScreen,
    sheet: u64, point: Vec2, band: f64, clicked: bool) {
    let revision = app.session.revision;
    let mode = app.drawing_workspace.centre_mode;
    let extension = app.drawing_workspace.centre_extension.unwrap_or(2.0);
    let first = app.drawing_workspace.centre_first.take().filter(|(s,r,_,_,_)| *s == sheet && *r == revision);
    app.drawing_workspace.centre_first = first.clone();
    if let Some((_,_,_,edge,_)) = &first { paint_pick(painter, at, edge.shape, &edge.stroke); }
    let picked = if mode < 2 {
        match drawing_scene::circular_line_at(&mut app.session, sheet, point, band) {
            Ok(None) => drawing_scene::line_at(&mut app.session, sheet, point, band),
            other => other,
        }
    } else {
        drawing_scene::line_at(&mut app.session, sheet, point, band)
    };
    let hit = match picked {
        Ok(Some(hit)) => hit,
        Ok(None) => return,
        Err(e) => { if clicked { app.set_status(e.to_string(), true); } return; }
    };
    let view = hit.view;
    let of = match hit.source { Source::Edge { edge, .. } => Of::Edge(edge), Source::Silhouette { face } => Of::Outline(face) };
    let edge = Picked { body: hit.body.body, path: hit.body.path, of, shape: shape_of(&hit.path), stroke: hit.path };
    let line_pick = if mode == 1 { centre_line_pick(app, view, &edge) } else { None };
    let anchor = if mode == 1 { line_pick.as_ref().map(|(_,_,c)| *c) } else if mode == 0 { centre_anchor(app, view, &edge) } else { None };
    if mode < 2 && anchor.is_none() {
        if clicked { app.set_status("Select eligible geometry: a circular rim, or two parallel lines in centre-line mode.", true); }
        return;
    }
    if let Some((_,_,v,old,c)) = &first {
        if *v != view || old.same(&edge) {
            if clicked { app.set_status("Select different geometry in the same view.", true); }
            return;
        }
        let preview = match (centre_line_pick(app, view, old), &line_pick) {
            (Some((_,Some(a),_)), Some((_,Some(b),_))) => solidcraft_engine::doc::drawing::centre_line::bisect(a,*b),
            (Some((_,None,_)), Some((_,None,b))) => Some([*c,*b]),
            _ => None,
        };
        let Some([a,b]) = preview else {
            if clicked { app.set_status("Select two parallel lines or two circular rims.", true); }
            return;
        };
        let Some(dir) = (b-a).normalized() else { return; };
        painter.line_segment([at.screen(a-dir*extension), at.screen(b+dir*extension)], egui::Stroke::new(1.5, Tokens::get().accent));
    }
    paint_pick(painter, at, edge.shape, &edge.stroke);
    if !clicked { return; }
    let result = match mode {
        0 => app.run("drawing.center_mark.add", json!({"view": ids::encode(view), "edge": edge.edge(), "overshoot_mm": extension})),
        1 => {
            let Some((_,_,_,old,_)) = first else {
                if let Some(c) = anchor { app.drawing_workspace.centre_first = Some((sheet,revision,view,edge,c)); }
                return;
            };
            let Some((a,_,_)) = centre_line_pick(app, view, &old) else { return; };
            let Some((b,_,_)) = line_pick else { return; };
            let result = app.run("drawing.center_line.add", json!({"view": ids::encode(view), "a": a, "b": b, "overshoot_mm": extension}));
            if result.is_ok() { app.drawing_workspace.centre_first = None; }
            result
        }
        _ => app.run("drawing.auto_center_mark.set", json!({"view": ids::encode(view), "enabled": mode == 2})),
    };
    if let Err(e) = result { app.set_status(e, true); }
}
