//! Associative manual centre lines between two named model points.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use solidcore_record::{Plane, Vec2, Vec3};
use solidcraft_geom::prelude::*;
use solidcraft_geom::paper::MAX_SIDE_MM;

use super::by_id::Record;
use super::dimension::{Lookup, ModelPoint, ModelEdge, ModelFace, ProjectedPoint, Reference, Status, check_point, check_edge, check_face};
use super::{Drawing, require};
use crate::{DocError, Document, Model, Result, ids};

/// Maximum number of manual centre lines in one drawing.
pub const MAX_CENTRE_LINES: usize = 10_000;

/// A line connecting projected named points and extending beyond each on paper.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CentreLine {
    #[serde(with = "crate::ids")]
    pub id: u64,
    #[serde(with = "crate::ids")]
    pub view: u64,
    pub a: Anchor,
    pub b: Anchor,
    pub overshoot_mm: f64,
}

/// Legacy point records retain their original JSON representation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Anchor {
    Edge { edge: ModelEdge },
    Silhouette { face: ModelFace, positive: bool },
    Point(ModelPoint),
}
impl Anchor {
    pub fn reference(&self) -> Reference<'_> {
        match self { Self::Edge { edge } => Reference::Edge(edge), Self::Silhouette { face, .. } => Reference::Face(face), Self::Point(p) => Reference::Point(p) }
    }
    fn check(&self) -> Result<()> {
        match self { Self::Edge { edge } => check_edge(edge), Self::Silhouette { face, .. } => check_face(face), Self::Point(p) => check_point(p) }
    }
    fn segment(&self, lookup: &mut Lookup<'_>, basis: &Plane) -> std::result::Result<([Vec3; 2], bool), Status> {
        match self {
            Self::Edge { edge } => lookup.line(edge, basis, super::measure::Reading::Projected),
            Self::Silhouette { face, positive } => {
                let get = |lookup: &mut Lookup<'_>, end| lookup.projected_point(&ProjectedPoint::Silhouette { face: face.clone(), positive: *positive, end }, basis);
                let (a, ea) = get(lookup, false)?;
                let (b, eb) = get(lookup, true)?;
                Ok(([a,b], ea && eb))
            }
            Self::Point(_) => Err(Status::Unmeasurable("select two lines or two points".into())),
        }
    }
}

/// Bisect parallel projected segments, spanning their combined longitudinal extent.
pub fn bisect(a: [Vec2;2], b: [Vec2;2]) -> Option<[Vec2;2]> {
    let dir = (a[1]-a[0]).normalized()?;
    let other = (b[1]-b[0]).normalized()?;
    if dir.cross(other).abs() > 1e-5 || (b[0]-a[0]).cross(dir).abs() < 1e-6 { return None; }
    let origin = (a[0]+b[0])*0.5;
    let t = [a[0],a[1],b[0],b[1]].map(|p| (p-origin).dot(dir));
    let lo = t.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = t.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Some([origin+dir*lo, origin+dir*hi])
}

impl Record for CentreLine {
    fn id(&self) -> u64 {
        self.id
    }
}

/// Current points and status, derived from the model rather than saved.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub status: Status,
    pub points: Option<[Vec3; 2]>,
    pub exact: bool,
}

impl Document {
    /// Resolve both points and reject a line whose ends coincide in its view.
    pub fn resolve_centre_lines(&self, model: &Model, drawing: &Drawing, wanted: &[u64]) -> Result<Vec<Resolved>> {
        let mut lookup = Lookup::new(self, model);
        wanted
            .iter()
            .map(|id| {
                let line = drawing.centre_line(*id).ok_or_else(|| DocError::Unknown(format!("centre line {}", ids::encode(*id))))?;
                let basis = drawing.resolve_view(line.view)?.basis;
                let found = (|| {
                    if let (Anchor::Point(a), Anchor::Point(b)) = (&line.a, &line.b) {
                        let (a, ea) = lookup.corner(a)?;
                        let (b, eb) = lookup.corner(b)?;
                        if !solidcraft_kernel::planar::projected_endpoints_are_distinct(basis, [a,b]) {
                            return Err(Status::Unmeasurable("the centre-line endpoints coincide in the view".into()));
                        }
                        return Ok(([a,b], ea && eb));
                    }
                    let (a, ea) = line.a.segment(&mut lookup, &basis)?;
                    let (b, eb) = line.b.segment(&mut lookup, &basis)?;
                    let points = bisect(a.map(|p| basis.to_local(p)), b.map(|p| basis.to_local(p)))
                        .ok_or_else(|| Status::Unmeasurable("select two distinct parallel lines".into()))?;
                    Ok((points.map(|p| basis.to_world(p)), ea && eb))
                })();
                Ok(match found {
                    Ok((points, exact)) => Resolved { status: Status::Ok, points: Some(points), exact },
                    Err(status) => Resolved { status, points: None, exact: false },
                })
            })
            .collect()
    }
}

impl Drawing {
    pub fn add_centre_lines(&mut self, lines: impl IntoIterator<Item = Arc<CentreLine>>) {
        self.centre_lines.add(lines);
    }

    pub fn centre_line(&self, id: u64) -> Option<&CentreLine> {
        self.centre_lines.by_id(id)
    }

    pub fn centre_line_index(&self, id: u64) -> Option<usize> {
        self.centre_lines.index_of(id)
    }

    pub(super) fn check_centre_lines(&self) -> Result<()> {
        self.centre_lines.check(MAX_CENTRE_LINES, "centre line", |line| {
            require(self.view(line.view).is_some(), || "names a missing view".into())?;
            line.a.check()?;
            line.b.check()?;
            require(line.overshoot_mm.is_finite() && (0.0..=MAX_SIDE_MM).contains(&line.overshoot_mm), || {
                format!("centre-line paper overshoot is 0 to {MAX_SIDE_MM} mm")
            })
        })
    }
}
