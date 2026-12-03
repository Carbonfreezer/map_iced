//! This system represents regions that can be selected and annotated and zoomed to.

use crate::annotation_system::annotation_support::{
    Annotation, ClosestPoint, DirectionFlag, LabelPosition, MercatorRectangle,
    RenderingClosedShape, RenderingInformation,
};
use crate::gui_system::internal_math::MercatorPoint;
use crate::gui_system::latitude_longitude::LatitudeLongitude;
use geo::{
    Area, BoundingRect, Closest, ClosestPoint as _, ConvexHull, InteriorPoint, LineString,
    MultiPoint, Polygon, Validation, Winding, point,
};
use iced::Color;
use slotmap::{SlotMap, new_key_type};

/// Below this ratio of area to squared size a convex hull counts as a line, see
/// [`RegionShape::ConvexHull`].
const DEGENERATE_AREA_RATIO: f64 = 1e-9;

/// How many points a full circle gets. A sector gets its share of them on the arc.
const RING_POINTS: usize = 128;

new_key_type! {
    /// The handle of a region inside a [`RegionSystem`]. A type of its own, so
    /// that it cannot be confused with the handles of the other annotation kinds.
    ///
    /// It is `Copy`, `Eq`, `Hash` and `Ord`, so data of your own about a region
    /// can live in a `HashMap` or `BTreeMap` keyed by it.
    pub struct RegionKey;
}

/// A region that may represent different shapes.
#[derive(Debug, Clone)]
pub(crate) struct Region {
    /// The mercator rectangle of the region.
    bounds: MercatorRectangle,
    /// The point the region stands for, reported by [`Annotation::get_center`] and
    /// targeted by the direction arrow: the apex of a sector, the centre of a circle,
    /// a point inside a polygon, the centre of the bounds of a convex hull.
    center: LatitudeLongitude,
    /// The ring as polygon in Mercator space for the hit test, see
    /// [`Annotation::closest_point`].
    mercator_polygon: Polygon,
    /// The rendering information.
    rendering_info: RenderingClosedShape,
    /// The annotation text of the region.
    /// An optional string that may be drawn in hover over.
    pub(crate) description: Option<String>,
    /// The direction arrow, if the region is flagged. Set with
    /// [`RegionSystem::set_flag`].
    pub(crate) flag: Option<DirectionFlag>,
}

impl Annotation for Region {
    fn description(&self, _cursor: LatitudeLongitude) -> Option<String> {
        self.description.clone()
    }

    fn cull_bounds(&self) -> &MercatorRectangle {
        &self.bounds
    }

    fn get_center(&self) -> LatitudeLongitude {
        self.center
    }

    fn closest_point(&self, position: MercatorPoint) -> ClosestPoint {
        match self
            .mercator_polygon
            .closest_point(&point!(x: position.x, y: position.y))
        {
            Closest::SinglePoint(nearest) => ClosestPoint::Nearest(MercatorPoint {
                x: nearest.x(),
                y: nearest.y(),
            }),
            // Indeterminate only comes from an empty ring, which add_region rejects.
            Closest::Intersection(_) | Closest::Indeterminate => ClosestPoint::Inside,
        }
    }

    fn label_anchor(&self, _cursor: LatitudeLongitude) -> LabelPosition {
        LabelPosition::AtMousePosition
    }

    fn get_flag(&self) -> Option<DirectionFlag> {
        self.flag
    }

    fn get_render_information(&self) -> RenderingInformation<'_> {
        RenderingInformation::Polygon(&self.rendering_info)
    }

    fn clone_box(&self) -> Box<dyn Annotation> {
        Box::new(self.clone())
    }
}

/// The region system for all the different regions.
#[derive(Debug, Clone, Default)]
pub struct RegionSystem {
    pub(crate) region_collection: SlotMap<RegionKey, Region>,
}

/// The errors of the [`RegionSystem`]. A method that fails changes nothing.
///
/// Further errors may come without a breaking release, so a `match` on it outside
/// this crate needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum RegionError {
    /// There is no region with this key, or not any more.
    KeyNotContained,
    /// The shape would span no area, see the variants of [`RegionShape`] for when.
    DegenerateShape,
    /// The rings of a [`RegionShape::Polygon`] do not form a valid polygon: a ring
    /// crosses itself, a hole reaches outside the exterior, or two rings cross or
    /// overlap. A coordinate that is not finite counts as such too.
    InvalidShape,
}

/// Everything a region derives from its [`RegionShape`].
struct Outline {
    /// The open counter-clockwise exterior ring.
    positions_ccw: Vec<LatitudeLongitude>,
    /// The open clockwise holes.
    holes_cw: Vec<Vec<LatitudeLongitude>>,
    /// The point the region reports as its centre.
    center: LatitudeLongitude,
    /// The bounds of the ring.
    bounds: MercatorRectangle,
    /// The rings as polygon in Mercator space for the hit test.
    mercator_polygon: Polygon,
}

/// The colours a region is drawn with.
#[derive(Debug, Clone, Copy)]
pub struct RegionStyle {
    /// The colour the inside is filled with, usually translucent.
    pub fill: Color,
    /// The colour of the outline.
    pub border: Color,
}

/// The shape of a region, as it is handed to [`RegionSystem::add_region`] or
/// [`RegionSystem::update_shape`]. The region is built from it, the shape itself is
/// not kept.
///
/// All rings built from it run counter-clockwise with longitude as x and latitude as
/// y, see `RenderingClosedShape`.
///
/// Further shapes may come without a breaking release, so a `match` on it outside
/// this crate needs a wildcard arm.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RegionShape {
    /// A circle of `radius_meter` around `center`, measured along great circles. The
    /// region reports `center` as its centre.
    Circle {
        center: LatitudeLongitude,
        radius_meter: f64,
    },
    /// The convex hull of `points`, computed with longitude as x and latitude as y.
    /// Points inside the hull are dropped, so their
    /// order does not matter. Fewer than three points, or points on a single line, span
    /// no area. The region reports the centre of its bounds as its centre.
    ConvexHull { points: Vec<LatitudeLongitude> },
    /// The fan of `radius_meter` around `apex`, opened by `opening_degree` and centred
    /// on `heading_degree`, the compass bearing it points to, clockwise from north.
    ///
    /// The heading is where the sector points *to*. A wind direction is reported as
    /// where the wind comes *from*, gas carried by a 270 degree wind spreads towards
    /// 90 degrees. The opening has to lie in `0 < opening <= 180`, which keeps the
    /// sector convex.
    ///
    /// The region reports the apex as its centre, so a direction arrow points at the
    /// lighthouse or the leak rather than into the fan.
    Sector {
        apex: LatitudeLongitude,
        radius_meter: f64,
        heading_degree: f64,
        opening_degree: f64,
    },
    /// Any simple polygon, convex or not, with `holes` cut out of it, e.g. a district
    /// that encloses another one. Each ring is given open or closed and in either
    /// direction; a repeated closing point is dropped, and the rings are brought to
    /// counter-clockwise for the exterior and clockwise for the holes.
    ///
    /// The edges are straight in Mercator space, as on the map, for the drawing and the
    /// hit test alike. A ring of fewer than three points, or one that spans no area,
    /// gives [`RegionError::DegenerateShape`]. A ring that crosses itself, a hole that
    /// reaches outside the exterior, or rings that cross or overlap each other give
    /// [`RegionError::InvalidShape`]; for those, what is drawn as filled and what a
    /// click counts as inside could differ.
    ///
    /// The region reports `center` as its centre, or with `None` a point that lies
    /// inside the polygon for sure (the centre of the bounds of a U-shaped polygon
    /// may not). A hand-placed `center` is taken as given, even outside.
    Polygon {
        exterior: Vec<LatitudeLongitude>,
        holes: Vec<Vec<LatitudeLongitude>>,
        center: Option<LatitudeLongitude>,
    },
}

impl RegionShape {
    /// Everything the region derives from the shape, see [`Self::ring`] for when it
    /// fails.
    fn outline(&self) -> Result<Outline, RegionError> {
        if let RegionShape::Polygon {
            exterior,
            holes,
            center,
        } = self
        {
            return polygon_outline(exterior, holes, *center);
        }
        let (positions_ccw, center) = self.ring()?;
        // Projected vertex by vertex, the same way the outline gets drawn. Mercator y
        // points south, so the ring runs clockwise here, which geo does not mind.
        let mercator_polygon = Polygon::new(
            positions_ccw
                .iter()
                .map(|pos| {
                    let MercatorPoint { x, y } = (*pos).into();
                    (x, y)
                })
                .collect(),
            vec![],
        );
        let bounds =
            MercatorRectangle::create_from_position_array(positions_ccw.iter().copied(), 0.0)
                .expect("a ring that spans an area has positions");
        Ok(Outline {
            center: center.unwrap_or_else(|| bounds.get_center()),
            positions_ccw,
            holes_cw: vec![],
            bounds,
            mercator_polygon,
        })
    }

    /// The open counter-clockwise ring of the shape and the point the region reports
    /// as its centre, `None` for the centre of the bounds. A shape that spans no area
    /// gives [`RegionError::DegenerateShape`]; a radius that is not positive counts as such.
    fn ring(&self) -> Result<(Vec<LatitudeLongitude>, Option<LatitudeLongitude>), RegionError> {
        match self {
            RegionShape::Polygon { .. } => unreachable!("handled by polygon_outline"),
            RegionShape::Circle {
                center,
                radius_meter,
            } => {
                if radius_meter.is_nan() || *radius_meter <= 0.0 {
                    return Err(RegionError::DegenerateShape);
                }
                Ok((
                    center.create_circle_around(*radius_meter, RING_POINTS),
                    Some(*center),
                ))
            }
            RegionShape::ConvexHull { points } => {
                let points: MultiPoint = points
                    .iter()
                    .map(|pos| (pos.longitude, pos.latitude))
                    .collect::<Vec<_>>()
                    .into();
                let hull = points.convex_hull();
                // Even a thin corridor, ten metres wide over ten kilometres, stays
                // orders of magnitude above the threshold.
                if spans_no_area(&hull) {
                    return Err(RegionError::DegenerateShape);
                }
                // geo hands the exterior over counter-clockwise, but closed: the first
                // point is repeated at the end, our rings are open.
                let ring = hull.exterior().0.as_slice();
                let positions = ring[..ring.len() - 1]
                    .iter()
                    .map(|coord| LatitudeLongitude::new(coord.y, coord.x))
                    .collect();
                Ok((positions, None))
            }
            RegionShape::Sector {
                apex,
                radius_meter,
                heading_degree,
                opening_degree,
            } => {
                if !(*opening_degree > 0.0 && *opening_degree <= 180.0 && *radius_meter > 0.0) {
                    return Err(RegionError::DegenerateShape);
                }
                let arc_points = (RING_POINTS as f64 * opening_degree / 360.0).ceil() as usize + 1;
                let positions = apex.create_sector_around(
                    *radius_meter,
                    *heading_degree,
                    *opening_degree,
                    arc_points,
                );
                Ok((positions, Some(*apex)))
            }
        }
    }
}

/// Whether the ring spans no area: its area is tiny against its squared size. Points
/// on one line still leave an area from rounding, so the area is taken relative.
/// Taken with longitude as x and latitude as y, so points on one line of latitude
/// and longitude count as such, although Mercator bends that line a little.
fn spans_no_area(ring: &Polygon) -> bool {
    let size_squared = ring
        .bounding_rect()
        .map_or(0.0, |rect| rect.width().powi(2) + rect.height().powi(2));
    ring.unsigned_area() <= size_squared * DEGENERATE_AREA_RATIO
}

/// The ring without a repeated closing point, at least three points long.
fn open_ring(ring: &[LatitudeLongitude]) -> Result<Vec<LatitudeLongitude>, RegionError> {
    let mut ring = ring.to_vec();
    if ring.len() > 1 && ring.first() == ring.last() {
        ring.pop();
    }
    if ring.len() < 3 {
        return Err(RegionError::DegenerateShape);
    }
    Ok(ring)
}

/// The ring projected vertex by vertex to Mercator, the way it gets drawn, and
/// closed, as geo expects it.
fn mercator_ring(ring: &[LatitudeLongitude]) -> LineString {
    let mut ring: LineString = ring
        .iter()
        .map(|pos| {
            let MercatorPoint { x, y } = (*pos).into();
            (x, y)
        })
        .collect::<Vec<_>>()
        .into();
    ring.close();
    ring
}

/// The ring with longitude as x and latitude as y, for [`spans_no_area`].
fn degree_polygon(ring: &[LatitudeLongitude]) -> Polygon {
    Polygon::new(
        ring.iter()
            .map(|pos| (pos.longitude, pos.latitude))
            .collect::<Vec<_>>()
            .into(),
        vec![],
    )
}

/// The outline of a [`RegionShape::Polygon`], see there for the rules.
fn polygon_outline(
    exterior: &[LatitudeLongitude],
    holes: &[Vec<LatitudeLongitude>],
    center: Option<LatitudeLongitude>,
) -> Result<Outline, RegionError> {
    let mut exterior = open_ring(exterior)?;
    let mut holes = holes
        .iter()
        .map(|hole| open_ring(hole))
        .collect::<Result<Vec<_>, _>>()?;
    if exterior
        .iter()
        .chain(holes.iter().flatten())
        .any(|pos| !pos.latitude.is_finite() || !pos.longitude.is_finite())
    {
        return Err(RegionError::InvalidShape);
    }
    for ring in std::iter::once(&exterior).chain(&holes) {
        if spans_no_area(&degree_polygon(ring)) {
            return Err(RegionError::DegenerateShape);
        }
    }

    // Validated and oriented in Mercator space, where the edges are straight. Mercator
    // y points south, so a ring that runs counter-clockwise on the map runs
    // clockwise there.
    if mercator_ring(&exterior).is_ccw() {
        exterior.reverse();
    }
    for hole in &mut holes {
        if mercator_ring(hole).is_cw() {
            hole.reverse();
        }
    }
    let mercator_polygon = Polygon::new(
        mercator_ring(&exterior),
        holes.iter().map(|hole| mercator_ring(hole)).collect(),
    );
    if !mercator_polygon.is_valid() {
        return Err(RegionError::InvalidShape);
    }

    let bounds = MercatorRectangle::create_from_position_array(exterior.iter().copied(), 0.0)
        .expect("a ring of three points");
    let center = center.unwrap_or_else(|| {
        let inside = mercator_polygon
            .interior_point()
            .expect("a valid polygon with an area has an interior point");
        MercatorPoint {
            x: inside.x(),
            y: inside.y(),
        }
        .into()
    });
    Ok(Outline {
        positions_ccw: exterior,
        holes_cw: holes,
        center,
        bounds,
        mercator_polygon,
    })
}

impl RegionSystem {
    /// Adds a region of the given shape and returns the key. A shape that spans no area
    /// gives [`RegionError::DegenerateShape`], see the variants of [`RegionShape`].
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionError, RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::from_rgba(1.0, 0.0, 0.0, 0.3), border: Color::from_rgb(1.0, 0.0, 0.0) };
    ///
    /// // A circle of 2 km around Trier.
    /// let circle = RegionShape::Circle { center: LatitudeLongitude::new(49.75, 6.63), radius_meter: 2_000.0 };
    /// let circle_key = system.add_region(circle, style, Some("Circle".to_string()));
    /// assert!(circle_key.is_ok());
    ///
    /// // The convex hull of four points, the inner one is dropped.
    /// let points = vec![
    ///     LatitudeLongitude::new(49.70, 6.60),
    ///     LatitudeLongitude::new(49.70, 6.70),
    ///     LatitudeLongitude::new(49.80, 6.65),
    ///     LatitudeLongitude::new(49.72, 6.65),
    /// ];
    /// assert!(system.add_region(RegionShape::ConvexHull { points }, style, None).is_ok());
    ///
    /// // A 60 degree fan of 5 km pointing east, e.g. gas carried by a west wind.
    /// let sector = RegionShape::Sector {
    ///     apex: LatitudeLongitude::new(49.75, 6.63),
    ///     radius_meter: 5_000.0,
    ///     heading_degree: 90.0,
    ///     opening_degree: 60.0,
    /// };
    /// assert!(system.add_region(sector, style, None).is_ok());
    ///
    /// // A square district with a smaller one cut out of it.
    /// let ring = |points: [(f64, f64); 4]| points.map(|(lat, long)| LatitudeLongitude::new(lat, long)).to_vec();
    /// let district = RegionShape::Polygon {
    ///     exterior: ring([(49.70, 6.60), (49.70, 6.70), (49.80, 6.70), (49.80, 6.60)]),
    ///     holes: vec![ring([(49.74, 6.64), (49.74, 6.66), (49.76, 6.66), (49.76, 6.64)])],
    ///     center: None,
    /// };
    /// assert!(system.add_region(district, style, None).is_ok());
    ///
    /// // Two points span no area.
    /// let line = vec![LatitudeLongitude::new(49.70, 6.60), LatitudeLongitude::new(49.80, 6.70)];
    /// let result = system.add_region(RegionShape::ConvexHull { points: line }, style, None);
    /// assert_eq!(result.err(), Some(RegionError::DegenerateShape));
    /// ```
    pub fn add_region(
        &mut self,
        shape: RegionShape,
        style: RegionStyle,
        description: Option<String>,
    ) -> Result<RegionKey, RegionError> {
        let outline = shape.outline()?;
        let region = Region {
            center: outline.center,
            bounds: outline.bounds,
            mercator_polygon: outline.mercator_polygon,
            rendering_info: RenderingClosedShape {
                positions_ccw: outline.positions_ccw,
                holes_cw: outline.holes_cw,
                core_color: style.fill,
                border_color: style.border,
            },
            description,
            flag: None,
        };
        Ok(self.region_collection.insert(region))
    }

    /// The point the region stands for: the centre of a circle, the apex of a sector,
    /// the centre of the bounds of a convex hull, a point inside a polygon or its
    /// hand-placed centre. Direction arrows point at it.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::WHITE, border: Color::BLACK };
    /// let apex = LatitudeLongitude::new(49.75, 6.63);
    /// let sector = RegionShape::Sector { apex, radius_meter: 5_000.0, heading_degree: 90.0, opening_degree: 60.0 };
    /// let key = system.add_region(sector, style, None).expect("a valid sector");
    /// // How far a click lies from the source of the plume.
    /// let click = LatitudeLongitude::new(49.75, 6.66);
    /// let distance_meter = system.center(key).expect("present").get_distance_to(click);
    /// assert!((distance_meter - 2_157.0).abs() < 10.0);
    /// ```
    pub fn center(&self, key: RegionKey) -> Result<LatitudeLongitude, RegionError> {
        Ok(self
            .region_collection
            .get(key)
            .ok_or(RegionError::KeyNotContained)?
            .center)
    }

    /// Gives the region a new shape, of any kind. Key, style, description and flag stay,
    /// so the region keeps being the same thing for the application and keeps a
    /// selection in the widgets, like a gas plume whose forecast is renewed every hour.
    /// Something that has become a different thing is better deleted and added anew.
    ///
    /// A shape that spans no area leaves the region unchanged.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::WHITE, border: Color::BLACK };
    /// let plume = |heading_degree| RegionShape::Sector {
    ///     apex: LatitudeLongitude::new(49.75, 6.63),
    ///     radius_meter: 5_000.0,
    ///     heading_degree,
    ///     opening_degree: 60.0,
    /// };
    /// let key = system.add_region(plume(90.0), style, Some("Gas plume".to_string())).expect("a valid sector");
    /// // The wind has turned, the plume now spreads south.
    /// assert!(system.update_shape(key, plume(180.0)).is_ok());
    /// ```
    pub fn update_shape(&mut self, key: RegionKey, shape: RegionShape) -> Result<(), RegionError> {
        let region = self
            .region_collection
            .get_mut(key)
            .ok_or(RegionError::KeyNotContained)?;
        let outline = shape.outline()?;
        region.center = outline.center;
        region.bounds = outline.bounds;
        region.mercator_polygon = outline.mercator_polygon;
        region.rendering_info.positions_ccw = outline.positions_ccw;
        region.rendering_info.holes_cw = outline.holes_cw;
        Ok(())
    }

    /// Changes the colours of the region.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::WHITE, border: Color::BLACK };
    /// let circle = RegionShape::Circle { center: LatitudeLongitude::new(49.75, 6.63), radius_meter: 2_000.0 };
    /// let key = system.add_region(circle, style, None).expect("a valid circle");
    /// let warning = RegionStyle { fill: Color::from_rgba(1.0, 0.5, 0.0, 0.3), border: Color::from_rgb(1.0, 0.5, 0.0) };
    /// let _ = system.update_style(key, warning);
    /// ```
    pub fn update_style(&mut self, key: RegionKey, style: RegionStyle) -> Result<(), RegionError> {
        let render_info = &mut self
            .region_collection
            .get_mut(key)
            .ok_or(RegionError::KeyNotContained)?
            .rendering_info;
        render_info.core_color = style.fill;
        render_info.border_color = style.border;
        Ok(())
    }

    /// Sets a new annotation description.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::WHITE, border: Color::BLACK };
    /// let circle = RegionShape::Circle { center: LatitudeLongitude::new(49.75, 6.63), radius_meter: 2_000.0 };
    /// let key = system.add_region(circle, style, None).expect("a valid circle");
    /// let _ = system.update_description(key, Some("Annotation".to_string()));
    /// ```
    pub fn update_description(
        &mut self,
        key: RegionKey,
        description: Option<String>,
    ) -> Result<(), RegionError> {
        self.region_collection
            .get_mut(key)
            .ok_or(RegionError::KeyNotContained)?
            .description = description;
        Ok(())
    }

    /// Flags the region, or takes the flag away with `None`. A flagged region gets an
    /// arrow on the edge of every widget it is off screen in, pointing at its centre; with
    /// [`DirectionFlag::stay_when_visible`] the arrow stays at the centre while it is in view.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::annotation_system::annotation_support::DirectionFlag;
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::WHITE, border: Color::BLACK };
    /// let circle = RegionShape::Circle { center: LatitudeLongitude::new(49.75, 6.63), radius_meter: 2_000.0 };
    /// let key = system.add_region(circle, style, None).expect("a valid circle");
    /// let flag = DirectionFlag::new(Color::from_rgb(1.0, 0.0, 0.0), 3);
    /// assert!(system.set_flag(key, Some(flag)).is_ok());
    /// ```
    pub fn set_flag(
        &mut self,
        key: RegionKey,
        flag: Option<DirectionFlag>,
    ) -> Result<(), RegionError> {
        self.region_collection
            .get_mut(key)
            .ok_or(RegionError::KeyNotContained)?
            .flag = flag;
        Ok(())
    }

    /// Removes the region with the indicated key.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::region_system::{RegionError, RegionShape, RegionStyle, RegionSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = RegionSystem::default();
    /// let style = RegionStyle { fill: Color::WHITE, border: Color::BLACK };
    /// let circle = RegionShape::Circle { center: LatitudeLongitude::new(49.75, 6.63), radius_meter: 2_000.0 };
    /// let key = system.add_region(circle, style, None).expect("a valid circle");
    /// assert!(system.delete_region(key).is_ok());
    /// assert_eq!(system.delete_region(key), Err(RegionError::KeyNotContained));
    /// ```
    pub fn delete_region(&mut self, key: RegionKey) -> Result<(), RegionError> {
        let deletion = self.region_collection.remove(key);
        if deletion.is_some() {
            Ok(())
        } else {
            Err(RegionError::KeyNotContained)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STYLE: RegionStyle = RegionStyle {
        fill: Color::WHITE,
        border: Color::BLACK,
    };

    fn add(system: &mut RegionSystem, points: &[(f64, f64)]) -> Result<RegionKey, RegionError> {
        let points = points
            .iter()
            .map(|&(lat, long)| LatitudeLongitude::new(lat, long))
            .collect();
        system.add_region(RegionShape::ConvexHull { points }, STYLE, None)
    }

    /// Whether the region counts `position` as inside, whatever the padding.
    fn hits(region: &Region, position: LatitudeLongitude) -> bool {
        region.closest_point(position.into()) == ClosestPoint::Inside
    }

    #[test]
    fn closest_point_outside_lies_on_the_border_in_mercator() {
        let mut system = RegionSystem::default();
        let key = add(
            &mut system,
            &[(49.7, 6.6), (49.7, 6.7), (49.8, 6.7), (49.8, 6.6)],
        )
        .expect("the square spans an area");
        let region = &system.region_collection[key];
        // East of the square: the nearest point is straight west on the east edge.
        let ClosestPoint::Nearest(nearest) =
            region.closest_point(LatitudeLongitude::new(49.75, 6.8).into())
        else {
            panic!("east of the square is outside");
        };
        let expected = MercatorPoint::from(LatitudeLongitude::new(49.75, 6.7));
        assert!((nearest.x - expected.x).abs() < 1e-12);
        assert!((nearest.y - expected.y).abs() < 1e-12);
    }

    #[test]
    fn hull_drops_inner_points_and_stays_open_and_ccw() {
        let mut system = RegionSystem::default();
        // A square around Trier with one point inside, in no particular order.
        let key = add(
            &mut system,
            &[
                (49.8, 6.7),
                (49.7, 6.6),
                (49.75, 6.65),
                (49.7, 6.7),
                (49.8, 6.6),
            ],
        )
        .expect("the square spans an area");
        let region = &system.region_collection[key];
        let ring = &region.rendering_info.positions_ccw;
        assert_eq!(
            ring.len(),
            4,
            "inner point dropped, no repeated closing point"
        );

        // Twice the signed area, longitude as x and latitude as y.
        let doubled_area: f64 = ring
            .iter()
            .zip(ring.iter().cycle().skip(1))
            .map(|(a, b)| a.longitude * b.latitude - b.longitude * a.latitude)
            .sum();
        assert!(doubled_area > 0.0);

        assert_eq!(region.bounds.min_max_lat, (49.7, 49.8));
        assert_eq!(region.bounds.min_max_long, (6.6, 6.7));
        assert!(hits(region, LatitudeLongitude::new(49.75, 6.65)));
        assert!(!hits(region, LatitudeLongitude::new(49.75, 6.75)));
    }

    #[test]
    fn degenerate_points_give_no_region() {
        let mut system = RegionSystem::default();
        assert!(add(&mut system, &[]).is_err());
        assert!(add(&mut system, &[(49.7, 6.6), (49.8, 6.7)]).is_err());
        assert!(add(&mut system, &[(49.7, 6.6), (49.75, 6.65), (49.8, 6.7)]).is_err());
        assert!(add(&mut system, &[(49.7, 6.6), (49.7, 6.6), (49.7, 6.6)]).is_err());
        assert!(system.region_collection.is_empty());
    }

    fn add_sector(
        system: &mut RegionSystem,
        radius: f64,
        opening: f64,
    ) -> Result<RegionKey, RegionError> {
        let shape = RegionShape::Sector {
            apex: LatitudeLongitude::new(49.75, 6.63),
            radius_meter: radius,
            heading_degree: 90.0,
            opening_degree: opening,
        };
        system.add_region(shape, STYLE, None)
    }

    #[test]
    fn sector_points_east_and_reports_its_apex() {
        let mut system = RegionSystem::default();
        let key = add_sector(&mut system, 10_000.0, 60.0).expect("a valid sector");
        let region = &system.region_collection[key];
        assert_eq!(region.get_center().latitude, 49.75);
        assert_eq!(region.get_center().longitude, 6.63);
        // 0.07 degrees of longitude are about 5 km at this latitude.
        assert!(hits(region, LatitudeLongitude::new(49.75, 6.70)));
        assert!(!hits(region, LatitudeLongitude::new(49.75, 6.56)));
        assert!(!hits(region, LatitudeLongitude::new(49.80, 6.63)));
        // The bounds start at the apex and reach east only.
        assert_eq!(region.bounds.min_max_long.0, 6.63);
    }

    #[test]
    fn sector_limits() {
        let mut system = RegionSystem::default();
        assert!(add_sector(&mut system, 10_000.0, 180.0).is_ok());
        assert!(add_sector(&mut system, 10_000.0, 0.0).is_err());
        assert!(add_sector(&mut system, 10_000.0, 180.5).is_err());
        assert!(add_sector(&mut system, 10_000.0, f64::NAN).is_err());
        assert!(add_sector(&mut system, 0.0, 60.0).is_err());
        assert_eq!(system.region_collection.len(), 1);
    }

    #[test]
    fn circle_reports_its_own_centre() {
        let mut system = RegionSystem::default();
        let center = LatitudeLongitude::new(49.75, 6.63);
        let shape = RegionShape::Circle {
            center,
            radius_meter: 10_000.0,
        };
        let key = system
            .add_region(shape, STYLE, None)
            .expect("a valid circle");
        let reported = system.region_collection[key].get_center();
        assert_eq!((reported.latitude, reported.longitude), (49.75, 6.63));

        system.delete_region(key).expect("present");
        assert!(system.region_collection.get(key).is_none());
    }

    #[test]
    fn update_shape_keeps_the_region_and_rebuilds_its_outline() {
        let mut system = RegionSystem::default();
        let apex = LatitudeLongitude::new(49.75, 6.63);
        let sector = |heading_degree| RegionShape::Sector {
            apex,
            radius_meter: 10_000.0,
            heading_degree,
            opening_degree: 60.0,
        };
        let key = system
            .add_region(sector(90.0), STYLE, Some("plume".to_string()))
            .expect("a valid sector");
        let east = LatitudeLongitude::new(49.75, 6.70);
        let west = LatitudeLongitude::new(49.75, 6.56);
        assert!(hits(&system.region_collection[key], east));

        // The wind turns, the plume now spreads west.
        system
            .update_shape(key, sector(270.0))
            .expect("a valid sector");
        let region = &system.region_collection[key];
        assert!(hits(region, west));
        assert!(!hits(region, east));
        assert_eq!(region.bounds.min_max_long.1, 6.63);
        assert_eq!(region.description.as_deref(), Some("plume"));

        // Another kind of shape is fine too, and reports its own centre.
        let points = vec![
            LatitudeLongitude::new(49.7, 6.6),
            LatitudeLongitude::new(49.7, 6.8),
            LatitudeLongitude::new(49.9, 6.6),
        ];
        system
            .update_shape(key, RegionShape::ConvexHull { points })
            .expect("a valid triangle");
        let center = system.region_collection[key].get_center();
        assert!((center.latitude - 49.8).abs() < 1e-9 && (center.longitude - 6.7).abs() < 1e-9);
    }

    #[test]
    fn failed_update_shape_leaves_the_region_alone() {
        let mut system = RegionSystem::default();
        let center = LatitudeLongitude::new(49.75, 6.63);
        let key = system
            .add_region(
                RegionShape::Circle {
                    center,
                    radius_meter: 10_000.0,
                },
                STYLE,
                None,
            )
            .expect("a valid circle");
        let ring_before = system.region_collection[key]
            .rendering_info
            .positions_ccw
            .len();

        let flat = RegionShape::Circle {
            center,
            radius_meter: 0.0,
        };
        assert_eq!(
            system.update_shape(key, flat),
            Err(RegionError::DegenerateShape)
        );
        assert_eq!(
            system.region_collection[key]
                .rendering_info
                .positions_ccw
                .len(),
            ring_before
        );
        // Still the 10 km circle: about 5.6 km north is inside.
        assert!(hits(
            &system.region_collection[key],
            LatitudeLongitude::new(49.80, 6.63)
        ));

        system.delete_region(key).expect("present");
        let valid = RegionShape::Circle {
            center,
            radius_meter: 10_000.0,
        };
        assert_eq!(
            system.update_shape(key, valid),
            Err(RegionError::KeyNotContained)
        );
    }

    fn ring(points: &[(f64, f64)]) -> Vec<LatitudeLongitude> {
        points
            .iter()
            .map(|&(lat, long)| LatitudeLongitude::new(lat, long))
            .collect()
    }

    fn polygon(exterior: &[(f64, f64)], holes: &[&[(f64, f64)]]) -> RegionShape {
        RegionShape::Polygon {
            exterior: ring(exterior),
            holes: holes.iter().map(|hole| ring(hole)).collect(),
            center: None,
        }
    }

    /// Twice the signed area, longitude as x and latitude as y; positive is
    /// counter-clockwise.
    fn doubled_area(ring: &[LatitudeLongitude]) -> f64 {
        ring.iter()
            .zip(ring.iter().cycle().skip(1))
            .map(|(a, b)| a.longitude * b.latitude - b.longitude * a.latitude)
            .sum()
    }

    /// A U open to the north: two prongs on a base, the bay between them at
    /// longitude 6.63 to 6.67 north of latitude 49.72.
    const U_SHAPE: [(f64, f64); 8] = [
        (49.70, 6.60),
        (49.70, 6.70),
        (49.80, 6.70),
        (49.80, 6.67),
        (49.72, 6.67),
        (49.72, 6.63),
        (49.80, 6.63),
        (49.80, 6.60),
    ];

    #[test]
    fn non_convex_polygon_reports_a_centre_inside() {
        let mut system = RegionSystem::default();
        let key = system
            .add_region(polygon(&U_SHAPE, &[]), STYLE, None)
            .expect("a valid U");
        let region = &system.region_collection[key];
        // The centre of the bounds lies in the bay, outside.
        let bounds_center = region.bounds.get_center();
        assert!(!hits(region, bounds_center));
        assert!(hits(region, region.get_center()));
        // The prongs are inside, the bay is not.
        assert!(hits(region, LatitudeLongitude::new(49.78, 6.61)));
        assert!(hits(region, LatitudeLongitude::new(49.78, 6.69)));
        assert!(!hits(region, LatitudeLongitude::new(49.78, 6.65)));
    }

    #[test]
    fn polygon_rings_get_oriented_and_opened() {
        let mut system = RegionSystem::default();
        // Exterior clockwise and closed, hole counter-clockwise.
        let exterior = [
            (49.70, 6.60),
            (49.80, 6.60),
            (49.80, 6.70),
            (49.70, 6.70),
            (49.70, 6.60),
        ];
        let hole = [(49.74, 6.64), (49.74, 6.66), (49.76, 6.66), (49.76, 6.64)];
        let key = system
            .add_region(polygon(&exterior, &[&hole]), STYLE, None)
            .expect("a square with a hole");
        let region = &system.region_collection[key];
        let info = &region.rendering_info;
        assert_eq!(info.positions_ccw.len(), 4, "closing point dropped");
        assert!(doubled_area(&info.positions_ccw) > 0.0);
        assert_eq!(info.holes_cw.len(), 1);
        assert!(doubled_area(&info.holes_cw[0]) < 0.0);
        // The hole is outside the region, the ring around it inside.
        assert!(!hits(region, LatitudeLongitude::new(49.75, 6.65)));
        assert!(hits(region, LatitudeLongitude::new(49.72, 6.65)));
        assert!(hits(region, region.get_center()));
    }

    #[test]
    fn polygon_keeps_a_hand_placed_centre() {
        let mut system = RegionSystem::default();
        let market = LatitudeLongitude::new(49.71, 6.65);
        let shape = RegionShape::Polygon {
            exterior: ring(&U_SHAPE),
            holes: vec![],
            center: Some(market),
        };
        let key = system.add_region(shape, STYLE, None).expect("a valid U");
        assert_eq!(system.center(key), Ok(market));
    }

    #[test]
    fn broken_polygons_give_no_region() {
        let mut system = RegionSystem::default();
        let square = [(49.70, 6.60), (49.70, 6.70), (49.80, 6.70), (49.80, 6.60)];
        let degenerate = [
            polygon(&[(49.70, 6.60), (49.80, 6.70)], &[]),
            polygon(&[(49.70, 6.60), (49.75, 6.65), (49.80, 6.70)], &[]),
            polygon(&square, &[&[(49.74, 6.64), (49.76, 6.66)]]),
        ];
        for shape in degenerate {
            assert_eq!(
                system.add_region(shape, STYLE, None),
                Err(RegionError::DegenerateShape)
            );
        }
        let invalid = [
            // A bow tie crosses itself; a lopsided one, a symmetric one has no area
            // in sum and counts as degenerate.
            polygon(
                &[(49.70, 6.60), (49.80, 6.70), (49.70, 6.70), (49.75, 6.60)],
                &[],
            ),
            // A hole reaching outside.
            polygon(
                &square,
                &[&[(49.75, 6.65), (49.75, 6.75), (49.78, 6.75), (49.78, 6.65)]],
            ),
            polygon(&[(49.70, 6.60), (49.70, f64::NAN), (49.80, 6.70)], &[]),
        ];
        for shape in invalid {
            assert_eq!(
                system.add_region(shape, STYLE, None),
                Err(RegionError::InvalidShape)
            );
        }
        assert!(system.region_collection.is_empty());
    }

    #[test]
    fn circle_needs_a_positive_radius() {
        let mut system = RegionSystem::default();
        let center = LatitudeLongitude::new(49.75, 6.63);
        for radius_meter in [0.0, -5.0, f64::NAN] {
            let shape = RegionShape::Circle {
                center,
                radius_meter,
            };
            assert!(system.add_region(shape, STYLE, None).is_err());
        }
        assert!(system.region_collection.is_empty());
    }
}
