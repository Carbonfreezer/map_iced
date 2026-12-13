//! Contains the compounded subsystems for way points, paths and regions.

use crate::annotation_system::annotation_support::{
    Annotation, AnnotationError, AnnotationKey, MercatorRectangle,
};
use crate::annotation_system::path_system::PathSystem;
use crate::annotation_system::region_system::RegionSystem;
use crate::annotation_system::waypoint_system::{WaypointKey, WaypointSystem, ZoomRange};
use crate::gui_system::latitude_longitude::LatitudeLongitude;
use crate::gui_system::map_widget::focus::FocusTarget;

/// The annotation system as a compound of one separate subsystem per annotation kind:
/// way points, paths and regions. Each kind keeps its own storage, unifying
/// the storage over an enum is not worth the hassle. Only the keys are unified, in
/// [`AnnotationKey`], and the widgets see all kinds through the [`Annotation`] trait.
#[derive(Debug, Clone, Default)]
pub(crate) struct AnnotationSystem {
    pub(crate) waypoint_system: WaypointSystem,
    pub(crate) region_system: RegionSystem,
    pub(crate) path_system: PathSystem,
}

impl AnnotationSystem {
    /// Gets the way point system
    pub fn waypoint_system(&mut self) -> &mut WaypointSystem {
        &mut self.waypoint_system
    }

    /// Asks for the region system.
    pub fn region_system(&mut self) -> &mut RegionSystem {
        &mut self.region_system
    }

    /// Asks for the path system.
    pub fn path_system(&mut self) -> &mut PathSystem {
        &mut self.path_system
    }

    /// All annotations in render order: regions at the bottom, then paths, then way
    /// points, the raised ones last (see `WaypointSystem::set_raised`). The hit test
    /// runs through it backwards, so the topmost wins.
    pub(crate) fn get_complete_render_list(
        &self,
    ) -> impl Iterator<Item = (AnnotationKey, &dyn Annotation)> {
        let waypoints = |raised: bool| {
            self.waypoint_system
                .waypoint_collection
                .iter()
                .filter(move |(_, value)| value.raised == raised)
                .map(|(key, value)| (AnnotationKey::Waypoint(key), value as &dyn Annotation))
        };
        let waypoint = waypoints(false).chain(waypoints(true));
        let region = self
            .region_system
            .region_collection
            .iter()
            .map(|(key, value)| (AnnotationKey::Region(key), value as &dyn Annotation));
        let path = self
            .path_system
            .path_collection
            .iter()
            .map(|(key, value)| (AnnotationKey::Path(key), value as &dyn Annotation));
        region.chain(path).chain(waypoint)
    }

    /// Sets the description of the annotation `key`, whatever its kind.
    pub(crate) fn update_description(
        &mut self,
        key: AnnotationKey,
        description: Option<String>,
    ) -> Result<(), AnnotationError> {
        // The only way the kinds fail here is a missing key.
        let updated = match key {
            AnnotationKey::Waypoint(key) => self
                .waypoint_system
                .update_waypoint_description(key, description)
                .is_ok(),
            AnnotationKey::Region(key) => self
                .region_system
                .update_description(key, description)
                .is_ok(),
            AnnotationKey::Path(key) => self
                .path_system
                .update_description(key, description)
                .is_ok(),
        };
        updated
            .then_some(())
            .ok_or(AnnotationError::KeyNotContained)
    }

    /// The centre of the annotation `anchor` that way points anchored to it stand
    /// around, `None` if it does not exist. A way point counts with its own position,
    /// anchors do not chain.
    fn anchor_center(&self, anchor: AnnotationKey) -> Option<LatitudeLongitude> {
        match anchor {
            AnnotationKey::Waypoint(key) => self
                .waypoint_system
                .waypoint_collection
                .get(key)
                .map(|waypoint| waypoint.own_position()),
            other => self
                .get_specific_element(other)
                .ok()
                .map(|annotation| annotation.get_center()),
        }
    }

    /// The centre of the anchor of the way point `key`, as it is now, if the way
    /// point is anchored to an existing annotation.
    fn current_anchor_center(&self, key: AnnotationKey) -> Option<LatitudeLongitude> {
        let AnnotationKey::Waypoint(key) = key else {
            return None;
        };
        let anchor = self
            .waypoint_system
            .waypoint_collection
            .get(key)?
            .anchor
            .as_ref()?;
        self.anchor_center(anchor.key)
    }

    /// Hands every anchored way point the current centre of its anchor, and releases
    /// those whose anchor is gone. Runs before the widgets take their snapshot, as
    /// the anchors may have moved since. An anchor that is a way point also hands
    /// over its zoom range, see `WaypointSystem::set_zoom_range`.
    pub(crate) fn resolve_anchors(&mut self) {
        let centers: Vec<(WaypointKey, Option<LatitudeLongitude>, ZoomRange)> = self
            .waypoint_system
            .waypoint_collection
            .iter()
            .filter_map(|(key, waypoint)| {
                let anchor = waypoint.anchor.as_ref()?;
                let zooms = match anchor.key {
                    AnnotationKey::Waypoint(anchor) => self
                        .waypoint_system
                        .waypoint_collection
                        .get(anchor)
                        .map_or(ZoomRange::ALL, |anchor| anchor.zooms),
                    _ => ZoomRange::ALL,
                };
                Some((key, self.anchor_center(anchor.key), zooms))
            })
            .collect();
        for (key, center, zooms) in centers {
            let waypoint = &mut self.waypoint_system.waypoint_collection[key];
            match (center, waypoint.anchor.as_mut()) {
                (Some(center), Some(anchoring)) => {
                    anchoring.resolved = Some(MercatorRectangle::create_from_position(
                        center,
                        waypoint.half_size,
                    ));
                    anchoring.anchor_zooms = zooms;
                }
                _ => waypoint.anchor = None,
            }
        }
    }

    /// The point the annotation `key` stands for, see [`Annotation::get_center`],
    /// with the anchor of a way point taken as it is now.
    pub(crate) fn center(&self, key: AnnotationKey) -> Result<LatitudeLongitude, AnnotationError> {
        let annotation = self.get_specific_element(key)?;
        Ok(self
            .current_anchor_center(key)
            .unwrap_or_else(|| annotation.get_center()))
    }

    /// What a focus on the annotation `key` aims at, see [`Annotation::focus_target`],
    /// with the anchor of a way point taken as it is now.
    pub(crate) fn focus_target(
        &self,
        key: AnnotationKey,
        fill: f32,
    ) -> Result<FocusTarget, AnnotationError> {
        let annotation = self.get_specific_element(key)?;
        Ok(match self.current_anchor_center(key) {
            Some(center) => FocusTarget::Position(center),
            None => annotation.focus_target(fill),
        })
    }

    /// A focus that covers every annotation: the union of their bounds, with the
    /// largest pixel padding among them, so a symbol at the edge stays whole. An
    /// anchored way point counts through its anchor. `None` without annotations.
    pub(crate) fn focus_target_all(&self, fill: f32) -> Option<FocusTarget> {
        let bounds = self
            .get_complete_render_list()
            .filter(|(key, _)| self.current_anchor_center(*key).is_none())
            .map(|(_, annotation)| annotation.cull_bounds().clone())
            .reduce(|all, bounds| all.union(&bounds))?;
        Some(FocusTarget::Area { bounds, fill })
    }

    pub(crate) fn get_specific_element(
        &self,
        key: AnnotationKey,
    ) -> Result<&dyn Annotation, AnnotationError> {
        let annotation: Option<&dyn Annotation> = match key {
            AnnotationKey::Waypoint(key) => self
                .waypoint_system
                .waypoint_collection
                .get(key)
                .map(|value| value as &dyn Annotation),
            AnnotationKey::Region(key) => self
                .region_system
                .region_collection
                .get(key)
                .map(|value| value as &dyn Annotation),
            AnnotationKey::Path(key) => self
                .path_system
                .path_collection
                .get(key)
                .map(|value| value as &dyn Annotation),
        };
        annotation.ok_or(AnnotationError::KeyNotContained)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation_system::region_system::{RegionShape, RegionStyle};
    use crate::annotation_system::waypoint_system::WaypointSymbol;
    use iced::Color;

    #[test]
    fn focus_on_all_covers_every_annotation() {
        let mut system = AnnotationSystem::default();
        assert!(system.focus_target_all(0.9).is_none(), "nothing to cover");
        let circle = RegionShape::Circle {
            center: LatitudeLongitude::new(49.75, 6.63),
            radius_meter: 1_000.0,
        };
        let style = RegionStyle {
            fill: Color::WHITE,
            border: Color::BLACK,
        };
        let region = system
            .region_system()
            .add_region(circle, style, None)
            .expect("a valid circle");
        let symbol = WaypointSymbol::cross(Color::BLACK).with_half_size(18.0);
        system.waypoint_system().add_way_point(
            symbol.clone(),
            LatitudeLongitude::new(49.80, 6.70),
            None,
        );
        // Anchored far away from everything: counts through its anchor, the region.
        let anchored = system.waypoint_system().add_way_point(
            symbol,
            LatitudeLongitude::new(10.0, 10.0),
            None,
        );
        system
            .waypoint_system()
            .set_anchor(anchored, Some(region.into()))
            .expect("a region anchor");
        let Some(FocusTarget::Area { bounds, fill }) = system.focus_target_all(0.9) else {
            panic!("an area is expected");
        };
        assert_eq!(fill, 0.9);
        // South and west from the circle (about 0.009 degrees of latitude), north and
        // east from the way point.
        assert!((bounds.min_max_lat.0 - 49.741).abs() < 0.001, "{bounds:?}");
        assert!((bounds.min_max_long.0 - 6.616).abs() < 0.001, "{bounds:?}");
        assert_eq!(bounds.min_max_lat.1, 49.80);
        assert_eq!(bounds.min_max_long.1, 6.70);
        assert_eq!(
            bounds.pixel_padding, 18.0,
            "the padding of the larger symbol"
        );
    }

    #[test]
    fn way_point_follows_its_region_anchor_until_it_is_deleted() {
        let mut system = AnnotationSystem::default();
        let center = LatitudeLongitude::new(49.75, 6.63);
        let circle = RegionShape::Circle {
            center,
            radius_meter: 1_000.0,
        };
        let style = RegionStyle {
            fill: Color::WHITE,
            border: Color::BLACK,
        };
        let region = system
            .region_system
            .add_region(circle, style, None)
            .unwrap();
        let own = LatitudeLongitude::new(50.0, 7.0);
        let car =
            system
                .waypoint_system
                .add_way_point(WaypointSymbol::cross(Color::WHITE), own, None);
        system
            .waypoint_system
            .set_anchor(car, Some(region.into()))
            .unwrap();

        // Asked before any widget resolved it, the anchor counts already.
        assert_eq!(system.center(car.into()), Ok(center));
        assert!(matches!(
            system.focus_target(car.into(), 0.9),
            Ok(FocusTarget::Position(p)) if p == center
        ));
        system.resolve_anchors();
        let info = system.get_specific_element(car.into()).unwrap();
        assert_eq!(info.get_center(), center);
        assert_ne!(info.pixel_offset(), iced::Vector::ZERO);

        system.region_system.delete_region(region).unwrap();
        system.resolve_anchors();
        assert_eq!(system.center(car.into()), Ok(own));
        assert!(
            system.waypoint_system.waypoint_collection[car]
                .anchor
                .is_none()
        );
    }

    #[test]
    fn raised_way_points_come_last_in_the_render_order() {
        let mut system = AnnotationSystem::default();
        let at = LatitudeLongitude::new(49.75, 6.63);
        let keys: Vec<WaypointKey> = (0..3)
            .map(|_| {
                system
                    .waypoint_system
                    .add_way_point(WaypointSymbol::cross(Color::WHITE), at, None)
            })
            .collect();
        let order = |system: &AnnotationSystem| -> Vec<AnnotationKey> {
            system
                .get_complete_render_list()
                .map(|(key, _)| key)
                .collect()
        };
        let all: Vec<AnnotationKey> = keys.iter().map(|&key| key.into()).collect();
        assert_eq!(order(&system), all);
        system.waypoint_system.set_raised(keys[0], true).unwrap();
        assert_eq!(order(&system), vec![all[1], all[2], all[0]]);
        system.waypoint_system.set_raised(keys[0], false).unwrap();
        assert_eq!(order(&system), all);
    }

    /// A way point shows only in its zoom range, and one anchored to it goes with it.
    #[test]
    fn zoom_ranges_hide_way_points_and_their_stars() {
        let mut system = AnnotationSystem::default();
        let at = LatitudeLongitude::new(49.75, 6.63);
        let symbol = WaypointSymbol::cross(Color::WHITE);
        let site = system
            .waypoint_system
            .add_way_point(symbol.clone(), at, None);
        let summary = system
            .waypoint_system
            .add_way_point(symbol.clone(), at, None);
        let car = system.waypoint_system.add_way_point(symbol, at, None);
        system
            .waypoint_system
            .set_anchor(car, Some(site.into()))
            .unwrap();
        system.waypoint_system.set_zoom_range(site, 14..).unwrap();
        system
            .waypoint_system
            .set_zoom_range(summary, ..14)
            .unwrap();
        system.resolve_anchors();
        let shown = |system: &AnnotationSystem, key: WaypointKey, zoom: u8| {
            system.waypoint_system.waypoint_collection[key].shown_at(zoom)
        };
        for (zoom, detail) in [(0, false), (13, false), (14, true), (19, true)] {
            assert_eq!(shown(&system, site, zoom), detail, "site at {zoom}");
            assert_eq!(shown(&system, car, zoom), detail, "car at {zoom}");
            assert_eq!(shown(&system, summary, zoom), !detail, "summary at {zoom}");
        }
        // Back to every level, the star follows once the anchors are resolved again.
        system.waypoint_system.set_zoom_range(site, ..).unwrap();
        system.resolve_anchors();
        assert!(shown(&system, car, 0));
        // Released, the car keeps only its own range.
        system.waypoint_system.set_zoom_range(site, 14..).unwrap();
        system.waypoint_system.set_anchor(car, None).unwrap();
        system.resolve_anchors();
        assert!(shown(&system, car, 0));
        assert!(!shown(&system, site, 0));
    }
}
