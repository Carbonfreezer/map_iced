//! This module administrates the way points, A way point is a single isolated location on the map.
//! This differentiates from the paths, where several points are interconnected with each other.
//!
//! A way point can be anchored to another annotation, see [`WaypointSystem::set_anchor`]:
//! the way points of one anchor are drawn around it as a star, each on a spoke of
//! fixed pixel length.

use crate::annotation_system::annotation_support::{
    Annotation, AnnotationKey, ClosestPoint, DirectionFlag, LabelPosition, MercatorRectangle,
    RenderingInformation,
};
use crate::gui_system::internal_math::MercatorPoint;
use crate::gui_system::latitude_longitude::LatitudeLongitude;
use crate::gui_system::map_widget::focus::FocusTarget;
/// Re-exported so that callers who already hold a `Bytes` for [`WaypointSymbol::image`]
/// do not have to depend on `bytes` themselves and keep its version in step with ours.
/// Everyone else passes a `Vec<u8>` or `&'static [u8]`.
pub use bytes::Bytes;
use iced::advanced::image::Handle;
use iced::{Color, Vector};
use slotmap::{SlotMap, new_key_type};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::ops::{Bound, RangeBounds};

/// The tile zoom levels a way point is shown at, see [`WaypointSystem::set_zoom_range`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ZoomRange {
    start: Bound<u8>,
    end: Bound<u8>,
}

impl ZoomRange {
    /// Every zoom level, the default.
    pub(crate) const ALL: ZoomRange = ZoomRange {
        start: Bound::Unbounded,
        end: Bound::Unbounded,
    };

    fn new(zooms: impl RangeBounds<u8>) -> Self {
        ZoomRange {
            start: zooms.start_bound().cloned(),
            end: zooms.end_bound().cloned(),
        }
    }

    pub(crate) fn contains(&self, zoom: u8) -> bool {
        (self.start, self.end).contains(&zoom)
    }
}

/// Half the size of a way point symbol in pixels, unless the symbol sets its own with
/// [`WaypointSymbol::with_half_size`]. The half size is at the same time the pixel
/// padding of the way point's [`MercatorRectangle`], which the widget uses for
/// culling, hit testing and the size of the drawn symbol. Widening the padding
/// therefore also grows the symbol.
pub(crate) const WAYPOINT_HALF_SIZE: f64 = 12.0;

/// How many spokes a ring of a star has, evenly spread starting at east.
const SPOKES_PER_RING: u16 = 8;

/// The pixel length of the spokes of the first ring of a star, from the anchor to
/// the centre of the symbol. Leaves a gap of two symbol sizes between neighbours.
const FIRST_RING_RADIUS: f32 = 40.0;

/// How much longer the spokes of each further ring are.
const RING_SPACING: f32 = 30.0;

/// The pixel offset of the symbol on `spoke` from its anchor, see
/// [`WaypointSystem::set_anchor`]. Every second ring is turned by half a step, so
/// that its spokes run between the symbols of the ring inside. The spokes are laid
/// out for symbols of the default size and grow in proportion with `half_size`;
/// `spoke_length`, if given, replaces the length of the first ring (see
/// [`WaypointSymbol::with_spoke_length`]), the further rings keep their spacing.
pub(crate) fn spoke_offset(spoke: u16, half_size: f64, spoke_length: Option<f64>) -> Vector {
    let ring = spoke / SPOKES_PER_RING;
    let step = TAU / SPOKES_PER_RING as f32;
    let turn = if ring % 2 == 1 { 0.5 } else { 0.0 };
    // From east: north is where an attached direction arrow sits by default (above
    // the symbol, pointing down), so the first symbols of a star keep clear of it.
    let angle = FRAC_PI_2 + ((spoke % SPOKES_PER_RING) as f32 + turn) * step;
    let scale = (half_size / WAYPOINT_HALF_SIZE) as f32;
    let first = spoke_length.map_or(FIRST_RING_RADIUS * scale, |length| length as f32);
    let radius = first + RING_SPACING * scale * ring as f32;
    // The angle runs clockwise from north, with y pointing down.
    Vector::new(radius * angle.sin(), -radius * angle.cos())
}

new_key_type! {
    /// The handle of a way point inside a [`WaypointSystem`]. A type of its own, so
    /// that it cannot be confused with the handles of the other annotation kinds.
    ///
    /// It is `Copy`, `Eq`, `Hash` and `Ord`, so data of your own about a way point
    /// can live in a `HashMap` or `BTreeMap` keyed by it.
    pub struct WaypointKey;
}

/// The way point parameter symbol we paint over the map, built with
/// [`WaypointSymbol::image`] or [`WaypointSymbol::cross`], in the default size of 24
/// pixels unless [`WaypointSymbol::with_half_size`] sets another.
#[derive(Debug, Clone)]
pub struct WaypointSymbol {
    image: InternalWaypointImage,
    half_size: f64,
    spoke_length: Option<f64>,
}

impl WaypointSymbol {
    /// An image symbol from the encoded image file data, e.g. a `Vec<u8>` read at
    /// runtime or a `&'static [u8]` from `include_bytes!`, without naming [`Bytes`].
    ///
    /// # Example
    /// ```
    /// use map_iced::annotation_system::waypoint_system::WaypointSymbol;
    /// const ICON: &[u8] = include_bytes!("../../assets/Test.png");
    /// let symbol = WaypointSymbol::image(ICON);
    /// ```
    ///
    /// Every call uploads the image anew to the graphics card, also for the same
    /// data. To swap between symbols, e.g. a normal and a highlighted one, build each
    /// once and hand over clones: a clone shares the uploaded image.
    pub fn image(data: impl Into<Bytes>) -> Self {
        WaypointSymbol {
            image: InternalWaypointImage::Image(Handle::from_bytes(data.into())),
            half_size: WAYPOINT_HALF_SIZE,
            spoke_length: None,
        }
    }

    /// A cross drawn in `color`.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::WaypointSymbol;
    /// let symbol = WaypointSymbol::cross(Color::from_rgb(1.0, 0.0, 0.0));
    /// ```
    pub fn cross(color: Color) -> Self {
        WaypointSymbol {
            image: InternalWaypointImage::Cross(color),
            half_size: WAYPOINT_HALF_SIZE,
            spoke_length: None,
        }
    }

    /// The symbol drawn `2 * half_size` pixels wide and high instead of the default 24,
    /// e.g. icons that have to stand out among the symbols of the map tiles. The hit
    /// area and the badge follow the size, and so do the spokes of a way point anchored
    /// with [`WaypointSystem::set_anchor`].
    ///
    /// # Panics
    /// If `half_size` is not a finite number above zero.
    ///
    /// # Example
    /// ```
    /// use map_iced::annotation_system::waypoint_system::WaypointSymbol;
    /// const ICON: &[u8] = include_bytes!("../../assets/Test.png");
    /// // 48 pixels, twice the default.
    /// let symbol = WaypointSymbol::image(ICON).with_half_size(24.0);
    /// ```
    pub fn with_half_size(self, half_size: f64) -> Self {
        assert!(
            half_size.is_finite() && half_size > 0.0,
            "the half size of a way point symbol has to be a finite number above zero, not {half_size}"
        );
        WaypointSymbol { half_size, ..self }
    }

    /// The pixel length of the spoke, from the centre of the anchor to the centre of
    /// the symbol, while the way point is anchored with [`WaypointSystem::set_anchor`]
    /// and stands on the first ring of the star. Further rings are longer by the usual
    /// spacing. Without it the spokes are 40 pixels for the default size and grow in
    /// proportion with [`Self::with_half_size`]. Set it when the anchor's own symbol
    /// is larger or smaller than the anchored ones, so that the star clears it.
    ///
    /// # Panics
    /// If `length` is not a finite number of zero or more.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::WaypointSymbol;
    /// // A 48 pixel car icon around a 48 pixel site icon, with a gap of 24 pixels.
    /// let car = WaypointSymbol::cross(Color::WHITE)
    ///     .with_half_size(24.0)
    ///     .with_spoke_length(72.0);
    /// ```
    pub fn with_spoke_length(self, length: f64) -> Self {
        assert!(
            length.is_finite() && length >= 0.0,
            "the spoke length of a way point symbol has to be a finite number of zero or more, not {length}"
        );
        WaypointSymbol {
            spoke_length: Some(length),
            ..self
        }
    }
}

/// The administration for the whole waypoint system.
#[derive(Debug, Clone, Default)]
pub struct WaypointSystem {
    /// The collection as a slot map.
    pub(crate) waypoint_collection: SlotMap<WaypointKey, WaypointInfo>,
}

/// The errors of the [`WaypointSystem`]. A method that fails changes nothing.
///
/// Further errors may come without a breaking release, so a `match` on it outside
/// this crate needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum WaypointError {
    /// There is no way point with this key, or not any more.
    KeyNotContained,
    /// The anchor handed to [`WaypointSystem::set_anchor`] cannot carry the way point,
    /// see there.
    InvalidAnchor,
}

impl WaypointSystem {
    /// Adds a new waypoint to the system.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let key = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0),None);
    /// ```
    pub fn add_way_point(
        &mut self,
        symbol: WaypointSymbol,
        position: LatitudeLongitude,
        description: Option<String>,
    ) -> WaypointKey {
        self.waypoint_collection.insert(WaypointInfo {
            image: symbol.image,
            half_size: symbol.half_size,
            spoke_length: symbol.spoke_length,
            mercator_rectangle: MercatorRectangle::create_from_position(position, symbol.half_size),
            description,
            flag: None,
            badge: None,
            anchor: None,
            raised: false,
            zooms: ZoomRange::ALL,
        })
    }

    /// Sets the position of an existing way point.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let key = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0),None);
    /// let _ = system.update_waypoint_position(key, LatitudeLongitude::new(50.0, 8.0));
    /// ```
    pub fn update_waypoint_position(
        &mut self,
        key: WaypointKey,
        position: LatitudeLongitude,
    ) -> Result<(), WaypointError> {
        let waypoint = self
            .waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?;
        waypoint.mercator_rectangle =
            MercatorRectangle::create_from_position(position, waypoint.half_size);
        Ok(())
    }

    /// Sets the image / symbol of an existing way point.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let key = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0),None);
    /// let _ = system.update_waypoint_symbol(key, WaypointSymbol::cross(Color::BLACK));
    /// ```
    pub fn update_waypoint_symbol(
        &mut self,
        key: WaypointKey,
        symbol: WaypointSymbol,
    ) -> Result<(), WaypointError> {
        let waypoint = self
            .waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?;
        // The size may change with the symbol, the position stays.
        waypoint.mercator_rectangle = MercatorRectangle::create_from_position(
            waypoint.mercator_rectangle.get_center(),
            symbol.half_size,
        );
        waypoint.image = symbol.image;
        waypoint.half_size = symbol.half_size;
        waypoint.spoke_length = symbol.spoke_length;
        Ok(())
    }

    /// Sets the (optional) description of an existing way point.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let key = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0),None);
    /// let _ = system.update_waypoint_description(key, Some("Annotation".to_string()));
    /// ```
    pub fn update_waypoint_description(
        &mut self,
        key: WaypointKey,
        description: Option<String>,
    ) -> Result<(), WaypointError> {
        self.waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?
            .description = description;
        Ok(())
    }

    /// Flags the way point, or takes the flag away with `None`. A flagged way point
    /// gets an arrow on the edge of every widget it is off screen in; with
    /// [`DirectionFlag::stay_when_visible`] the arrow stays at the symbol while it is
    /// in view.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::annotation_support::DirectionFlag;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let key = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0),None);
    /// let flag = DirectionFlag::new(Color::from_rgb(1.0, 0.0, 0.0), 3);
    /// assert!(system.set_flag(key, Some(flag)).is_ok());
    /// ```
    pub fn set_flag(
        &mut self,
        key: WaypointKey,
        flag: Option<DirectionFlag>,
    ) -> Result<(), WaypointError> {
        self.waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?
            .flag = flag;
        Ok(())
    }

    /// Sets a short text drawn at the top right corner of the symbol on a dark
    /// background, e.g. a count; `None` takes it away. Keep it to a few characters, it
    /// is sized for the symbol. It is no part of the hit test: a click on it counts
    /// for the way point only where it covers the symbol.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let depot = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0), None);
    /// // Seven vehicles rest there, drawn as one symbol.
    /// assert!(system.set_badge(depot, Some("×7".to_string())).is_ok());
    /// ```
    pub fn set_badge(
        &mut self,
        key: WaypointKey,
        badge: Option<String>,
    ) -> Result<(), WaypointError> {
        self.waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?
            .badge = badge;
        Ok(())
    }

    /// Raises the way point above the others, or lowers it back with `false`. Way points
    /// overlap where the map is zoomed out, and the one drawn last covers the rest; a
    /// raised way point is drawn after every way point that is not raised and wins the
    /// hit test where they overlap, e.g. the places the user can pick right now.
    /// Among themselves, raised way points keep the order of the others.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let site = LatitudeLongitude::new(50.0, 7.0);
    /// let shop = system.add_way_point(WaypointSymbol::cross(Color::BLACK), site, None);
    /// let target = system.add_way_point(WaypointSymbol::cross(Color::WHITE), site, None);
    /// // The shop may cover the target; raised, the target stays on top and clickable.
    /// assert!(system.set_raised(target, true).is_ok());
    /// ```
    pub fn set_raised(&mut self, key: WaypointKey, raised: bool) -> Result<(), WaypointError> {
        self.waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?
            .raised = raised;
        Ok(())
    }

    /// Shows the way point only at the tile zoom levels in `zooms`, e.g. `14..` for
    /// details that would clutter the overview, `..14` for a summary that stands in
    /// for them there, `..` for every level again (the default). The level is the
    /// whole-numbered one the map tiles are drawn at, the continuous zoom rounded, so
    /// a symbol does not flicker on and off while a zoom runs through the fractions.
    ///
    /// Outside its range the way point is left out altogether: no symbol, no badge,
    /// no direction arrow, no hit. The way points anchored to it (see
    /// [`Self::set_anchor`]) go with it, on top of their own range.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let shop = system.add_way_point(WaypointSymbol::cross(Color::BLACK), LatitudeLongitude::new(50.0, 7.0), None);
    /// // Only from zoom level 14 on, not on the overview.
    /// assert!(system.set_zoom_range(shop, 14..).is_ok());
    /// ```
    pub fn set_zoom_range(
        &mut self,
        key: WaypointKey,
        zooms: impl RangeBounds<u8>,
    ) -> Result<(), WaypointError> {
        self.waypoint_collection
            .get_mut(key)
            .ok_or(WaypointError::KeyNotContained)?
            .zooms = ZoomRange::new(zooms);
        Ok(())
    }

    /// Anchors the way point to another annotation, or releases it with `None`. An
    /// anchored way point ignores its own position: it is drawn on a spoke of fixed
    /// pixel length around the centre of its anchor (see
    /// [`MapWidgetSystem::center`](crate::gui_system::map_widget_system::MapWidgetSystem::center)),
    /// with a thin line to the anchor, at every zoom level. That way several way points
    /// at one site, like vehicles working there, all stay visible, and so does the
    /// anchor's own symbol.
    ///
    /// The spokes are spread clockwise from east, eight to a ring, further ones on
    /// longer rings; their length follows the symbol's size, or is set with
    /// [`WaypointSymbol::with_spoke_length`]. A way point keeps its spoke until it is released or anchored
    /// elsewhere, a newly anchored one takes the lowest free spoke, so no symbol jumps
    /// when another one leaves. Hit test, culling, label and direction arrow follow
    /// the drawn position; a focus on the way point aims at its anchor. Stars of
    /// nearby anchors may overlap, nothing avoids that.
    ///
    /// Way points, regions and paths can be anchors; anchors do not chain. So
    /// [`WaypointError::InvalidAnchor`] if the anchor is the way point itself, a way
    /// point that does not exist or is anchored itself, or if other way points are
    /// anchored to this one. A region or path is not checked here: once the anchor
    /// is deleted, or if it never existed, the way point is released and returns to
    /// its own position.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let site = LatitudeLongitude::new(50.0, 7.0);
    /// let market = system.add_way_point(WaypointSymbol::cross(Color::BLACK), site, Some("Market".to_string()));
    /// // Two vehicles working at the market, drawn around it.
    /// for _ in 0..2 {
    ///     let vehicle = system.add_way_point(WaypointSymbol::cross(Color::WHITE), site, None);
    ///     assert!(system.set_anchor(vehicle, Some(market.into())).is_ok());
    /// }
    /// ```
    pub fn set_anchor(
        &mut self,
        key: WaypointKey,
        anchor: Option<AnnotationKey>,
    ) -> Result<(), WaypointError> {
        let current = &self
            .waypoint_collection
            .get(key)
            .ok_or(WaypointError::KeyNotContained)?
            .anchor;
        let Some(anchor) = anchor else {
            self.waypoint_collection[key].anchor = None;
            return Ok(());
        };
        if current
            .as_ref()
            .is_some_and(|current| current.key == anchor)
        {
            return Ok(());
        }
        if let AnnotationKey::Waypoint(anchor_key) = anchor {
            let anchor_is_free = anchor_key != key
                && self
                    .waypoint_collection
                    .get(anchor_key)
                    .is_some_and(|waypoint| waypoint.anchor.is_none());
            if !anchor_is_free {
                return Err(WaypointError::InvalidAnchor);
            }
        }
        let anchored_here = |waypoint: &WaypointInfo, target: AnnotationKey| {
            waypoint
                .anchor
                .as_ref()
                .is_some_and(|anchoring| anchoring.key == target)
        };
        if self
            .waypoint_collection
            .values()
            .any(|waypoint| anchored_here(waypoint, key.into()))
        {
            return Err(WaypointError::InvalidAnchor);
        }
        let taken: Vec<u16> = self
            .waypoint_collection
            .values()
            .filter(|waypoint| anchored_here(waypoint, anchor))
            .filter_map(|waypoint| waypoint.anchor.as_ref().map(|anchoring| anchoring.spoke))
            .collect();
        let spoke = (0..)
            .find(|spoke| !taken.contains(spoke))
            .expect("fewer way points than spokes");
        self.waypoint_collection[key].anchor = Some(Anchoring {
            key: anchor,
            spoke,
            resolved: None,
            anchor_zooms: ZoomRange::ALL,
        });
        Ok(())
    }

    /// Deletes the way point with the indicated key.
    ///
    /// # Example
    /// ```
    /// use iced::Color;
    /// use map_iced::annotation_system::waypoint_system::{WaypointSymbol, WaypointSystem};
    /// use map_iced::gui_system::LatitudeLongitude;
    /// let mut system = WaypointSystem::default();
    /// let key = system.add_way_point(WaypointSymbol::cross(Color::WHITE), LatitudeLongitude::new(50.0, 7.0),None);
    /// let _ = system.delete_waypoint(key);
    /// ```
    pub fn delete_waypoint(&mut self, key: WaypointKey) -> Result<(), WaypointError> {
        self.waypoint_collection
            .remove(key)
            .ok_or(WaypointError::KeyNotContained)?;
        // The way points anchored to it return to their own positions.
        let deleted = AnnotationKey::from(key);
        for waypoint in self.waypoint_collection.values_mut() {
            if waypoint
                .anchor
                .as_ref()
                .is_some_and(|anchoring| anchoring.key == deleted)
            {
                waypoint.anchor = None;
            }
        }
        Ok(())
    }
}

/// The internal way point image we have as a way point.
#[derive(Debug, Clone)]
pub(crate) enum InternalWaypointImage {
    /// A registered image as a handle.
    Image(Handle),
    /// A cross with an indicated color.
    Cross(Color),
}

/// A way point as stored in the [`WaypointSystem`].
#[derive(Debug, Clone)]
pub(crate) struct WaypointInfo {
    /// This contains the graphical representation. Internal, the outside has no
    /// business with the way we hold on to an image or a colour.
    pub(crate) image: InternalWaypointImage,
    /// Half the size of the symbol in pixels, see [`WaypointSymbol::with_half_size`].
    pub(crate) half_size: f64,
    /// The length of the first ring's spokes, see [`WaypointSymbol::with_spoke_length`].
    pub(crate) spoke_length: Option<f64>,
    /// An optional string that may be drawn in hover over.
    pub(crate) description: Option<String>,
    /// The direction arrow, if the way point is flagged. Set with
    /// [`WaypointSystem::set_flag`].
    pub(crate) flag: Option<DirectionFlag>,
    /// The mercator rectangle around the way point's own position.
    pub(crate) mercator_rectangle: MercatorRectangle,
    /// The short text at the corner of the symbol, see [`WaypointSystem::set_badge`].
    pub(crate) badge: Option<String>,
    /// The annotation the way point is anchored to, see [`WaypointSystem::set_anchor`].
    pub(crate) anchor: Option<Anchoring>,
    /// Drawn above the other way points, see [`WaypointSystem::set_raised`].
    pub(crate) raised: bool,
    /// The zoom levels it is shown at, see [`WaypointSystem::set_zoom_range`].
    pub(crate) zooms: ZoomRange,
}

/// Where an anchored way point stands, see [`WaypointSystem::set_anchor`].
#[derive(Debug, Clone)]
pub(crate) struct Anchoring {
    /// The annotation the way point is anchored to.
    pub(crate) key: AnnotationKey,
    /// The spoke of the star around the anchor, see [`spoke_offset`].
    pub(crate) spoke: u16,
    /// The rectangle around the anchor's centre with the symbol padding, the way
    /// point's cull bounds while anchored. Filled in by
    /// `AnnotationSystem::resolve_anchors` before the widgets get their snapshot;
    /// until then the way point stands at its own position.
    pub(crate) resolved: Option<MercatorRectangle>,
    /// The zoom range of the anchor, if it is a way point; filled in with
    /// `resolved`. The anchored way point is hidden wherever its anchor is.
    pub(crate) anchor_zooms: ZoomRange,
}

impl WaypointInfo {
    /// The way point's own position, whether it is anchored or not.
    pub(crate) fn own_position(&self) -> LatitudeLongitude {
        self.mercator_rectangle.get_center()
    }

    /// The rectangle around the anchor's centre, if the way point stands on a spoke.
    fn resolved_anchor(&self) -> Option<&MercatorRectangle> {
        self.anchor.as_ref()?.resolved.as_ref()
    }
}

impl Annotation for WaypointInfo {
    fn description(&self, _cursor: LatitudeLongitude) -> Option<String> {
        self.description.clone()
    }

    fn cull_bounds(&self) -> &MercatorRectangle {
        self.resolved_anchor().unwrap_or(&self.mercator_rectangle)
    }

    /// A way point has no extent, its padded bounds are the hit area.
    fn closest_point(&self, _position: MercatorPoint) -> ClosestPoint {
        ClosestPoint::Inside
    }

    /// A way point has no extent to fit, the focus keeps the zoom level. An anchored
    /// one aims at its anchor.
    fn focus_target(&self, _fill: f32) -> FocusTarget {
        FocusTarget::Position(self.get_center())
    }

    fn label_anchor(&self, _cursor: LatitudeLongitude) -> LabelPosition {
        LabelPosition::FixGeoLocation(self.get_center())
    }

    fn pixel_offset(&self) -> Vector {
        match &self.anchor {
            Some(Anchoring {
                spoke,
                resolved: Some(_),
                ..
            }) => spoke_offset(*spoke, self.half_size, self.spoke_length),
            _ => Vector::ZERO,
        }
    }

    fn badge(&self) -> Option<&str> {
        self.badge.as_deref()
    }

    fn shown_at(&self, zoom: u8) -> bool {
        self.zooms.contains(zoom)
            && self
                .anchor
                .as_ref()
                .is_none_or(|anchoring| anchoring.anchor_zooms.contains(zoom))
    }

    fn get_flag(&self) -> Option<DirectionFlag> {
        self.flag
    }

    fn get_render_information(&self) -> RenderingInformation<'_> {
        match self.image.clone() {
            InternalWaypointImage::Image(image) => RenderingInformation::Image(image),
            InternalWaypointImage::Cross(color) => RenderingInformation::Cross(color),
        }
    }

    fn clone_box(&self) -> Box<dyn Annotation> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symbol_sets_its_own_size() {
        let mut system = WaypointSystem::default();
        let position = LatitudeLongitude::new(50.0, 7.0);
        let small = add(&mut system);
        let big = system.add_way_point(
            WaypointSymbol::cross(Color::WHITE).with_half_size(24.0),
            position,
            None,
        );
        let padding = |key| {
            system.waypoint_collection[key]
                .mercator_rectangle
                .pixel_padding()
        };
        assert_eq!(padding(small), 12.0);
        assert_eq!(padding(big), 24.0);
    }

    #[test]
    fn a_new_symbol_brings_its_size_and_keeps_the_position() {
        let mut system = WaypointSystem::default();
        let key = add(&mut system);
        system
            .update_waypoint_symbol(
                key,
                WaypointSymbol::cross(Color::BLACK).with_half_size(30.0),
            )
            .unwrap();
        let info = &system.waypoint_collection[key];
        assert_eq!(info.mercator_rectangle.pixel_padding(), 30.0);
        assert_eq!(info.get_center(), LatitudeLongitude::new(50.0, 7.0));
        // A move keeps the new size.
        system
            .update_waypoint_position(key, LatitudeLongitude::new(51.0, 8.0))
            .unwrap();
        assert_eq!(
            system.waypoint_collection[key]
                .mercator_rectangle
                .pixel_padding(),
            30.0
        );
    }

    #[test]
    fn spokes_grow_with_the_symbol() {
        let default = spoke_offset(3, WAYPOINT_HALF_SIZE, None);
        let double = spoke_offset(3, 2.0 * WAYPOINT_HALF_SIZE, None);
        assert!((double.x - 2.0 * default.x).abs() < 1e-4);
        assert!((double.y - 2.0 * default.y).abs() < 1e-4);
    }

    #[test]
    fn a_spoke_length_replaces_the_first_ring_and_keeps_the_spacing() {
        let first = spoke_offset(0, 2.0 * WAYPOINT_HALF_SIZE, Some(72.0));
        assert!((first.x - 72.0).abs() < 1e-4 && first.y.abs() < 1e-4);
        let outer = spoke_offset(SPOKES_PER_RING, 2.0 * WAYPOINT_HALF_SIZE, Some(72.0));
        assert!((outer.x.hypot(outer.y) - (72.0 + 2.0 * RING_SPACING)).abs() < 1e-3);
    }

    #[test]
    fn a_new_symbol_brings_its_spoke_length() {
        let mut system = WaypointSystem::default();
        let key = add(&mut system);
        assert_eq!(system.waypoint_collection[key].spoke_length, None);
        let symbol = WaypointSymbol::cross(Color::BLACK).with_spoke_length(60.0);
        system.update_waypoint_symbol(key, symbol).unwrap();
        assert_eq!(system.waypoint_collection[key].spoke_length, Some(60.0));
    }

    #[test]
    #[should_panic(expected = "zero or more")]
    fn a_spoke_length_must_not_be_negative() {
        let _ = WaypointSymbol::cross(Color::WHITE).with_spoke_length(-1.0);
    }

    #[test]
    #[should_panic(expected = "finite number above zero")]
    fn a_symbol_needs_a_size_above_zero() {
        let _ = WaypointSymbol::cross(Color::WHITE).with_half_size(0.0);
    }

    #[test]
    fn creation_deletion() {
        let mut system = WaypointSystem::default();

        let key = system.add_way_point(
            WaypointSymbol::cross(Color::WHITE),
            LatitudeLongitude::new(50.0, 7.0),
            None,
        );
        assert_ne!(key, WaypointKey::default());
        let first = system.delete_waypoint(key);
        assert!(first.is_ok(), "We should have some data here.");
        let second = system.delete_waypoint(key);
        assert!(second.is_err(), "That should be empty.");
    }

    #[test]
    fn updates_reach_the_stored_way_point() {
        let mut system = WaypointSystem::default();
        let key = system.add_way_point(
            WaypointSymbol::cross(Color::WHITE),
            LatitudeLongitude::new(50.0, 7.0),
            None,
        );
        let moved = LatitudeLongitude::new(51.0, 8.0);
        system.update_waypoint_position(key, moved).unwrap();
        system
            .update_waypoint_symbol(key, WaypointSymbol::cross(Color::BLACK))
            .unwrap();
        system
            .update_waypoint_description(key, Some("Moved".to_string()))
            .unwrap();
        let stored = &system.waypoint_collection[key];
        let center = stored.mercator_rectangle.get_center();
        assert!((center.latitude - 51.0).abs() < 1e-9 && (center.longitude - 8.0).abs() < 1e-9);
        let InternalWaypointImage::Cross(color) = stored.image else {
            panic!("a cross is expected");
        };
        assert_eq!(color, Color::BLACK);
        assert_eq!(stored.description.as_deref(), Some("Moved"));
    }

    fn add(system: &mut WaypointSystem) -> WaypointKey {
        system.add_way_point(
            WaypointSymbol::cross(Color::WHITE),
            LatitudeLongitude::new(50.0, 7.0),
            None,
        )
    }

    fn spoke(system: &WaypointSystem, key: WaypointKey) -> Option<u16> {
        system.waypoint_collection[key]
            .anchor
            .as_ref()
            .map(|anchoring| anchoring.spoke)
    }

    #[test]
    fn spokes_start_east_and_turn_clockwise() {
        // East first, clear of an attached arrow above the anchor.
        let east = spoke_offset(0, WAYPOINT_HALF_SIZE, None);
        assert!((east.x - FIRST_RING_RADIUS).abs() < 1e-4 && east.y.abs() < 1e-4);
        let south = spoke_offset(2, WAYPOINT_HALF_SIZE, None);
        assert!(south.x.abs() < 1e-4 && (south.y - FIRST_RING_RADIUS).abs() < 1e-4);
        // North, under the arrow, only for the seventh symbol.
        let north = spoke_offset(6, WAYPOINT_HALF_SIZE, None);
        assert!(north.x.abs() < 1e-4 && (north.y + FIRST_RING_RADIUS).abs() < 1e-4);
        // The second ring is longer and turned by half a step.
        let outer = spoke_offset(SPOKES_PER_RING, WAYPOINT_HALF_SIZE, None);
        let radius = FIRST_RING_RADIUS + RING_SPACING;
        assert!((outer.x.hypot(outer.y) - radius).abs() < 1e-3);
        assert!((outer.x.atan2(-outer.y).to_degrees() - 112.5).abs() < 1e-3);
    }

    #[test]
    fn anchored_way_points_keep_their_spokes() {
        let mut system = WaypointSystem::default();
        let anchor = add(&mut system);
        let cars: Vec<_> = (0..3).map(|_| add(&mut system)).collect();
        for car in &cars {
            system.set_anchor(*car, Some(anchor.into())).unwrap();
        }
        assert_eq!(
            cars.iter()
                .map(|car| spoke(&system, *car))
                .collect::<Vec<_>>(),
            [Some(0), Some(1), Some(2)]
        );

        // The middle one leaves, the others stay put, a new one fills the gap.
        system.set_anchor(cars[1], None).unwrap();
        assert_eq!(spoke(&system, cars[2]), Some(2));
        let newcomer = add(&mut system);
        system.set_anchor(newcomer, Some(anchor.into())).unwrap();
        assert_eq!(spoke(&system, newcomer), Some(1));
        // Anchoring again to the same anchor keeps the spoke.
        system.set_anchor(cars[2], Some(anchor.into())).unwrap();
        assert_eq!(spoke(&system, cars[2]), Some(2));

        // Deleting the anchor releases them all.
        system.delete_waypoint(anchor).unwrap();
        assert!(
            system
                .waypoint_collection
                .values()
                .all(|w| w.anchor.is_none())
        );
    }

    #[test]
    fn anchors_do_not_chain() {
        let mut system = WaypointSystem::default();
        let (a, b, c) = (add(&mut system), add(&mut system), add(&mut system));
        assert_eq!(
            system.set_anchor(a, Some(a.into())),
            Err(WaypointError::InvalidAnchor)
        );
        system.set_anchor(b, Some(a.into())).unwrap();
        // Onto an anchored way point, or anchoring an anchor.
        assert_eq!(
            system.set_anchor(c, Some(b.into())),
            Err(WaypointError::InvalidAnchor)
        );
        assert_eq!(
            system.set_anchor(a, Some(c.into())),
            Err(WaypointError::InvalidAnchor)
        );
        // A deleted way point is no anchor either.
        system.delete_waypoint(c).unwrap();
        assert_eq!(
            system.set_anchor(b, Some(c.into())),
            Err(WaypointError::InvalidAnchor)
        );
        assert_eq!(spoke(&system, b), Some(0), "a failed call changes nothing");
        assert_eq!(
            system.set_anchor(c, None),
            Err(WaypointError::KeyNotContained)
        );
    }

    #[test]
    fn anchored_way_point_stands_at_its_anchor_once_resolved() {
        let mut system = WaypointSystem::default();
        let anchor = add(&mut system);
        let car = add(&mut system);
        system.set_anchor(car, Some(anchor.into())).unwrap();
        // Unresolved, it stays where it is.
        assert_eq!(system.waypoint_collection[car].pixel_offset(), Vector::ZERO);
        let elsewhere = LatitudeLongitude::new(51.0, 8.0);
        system.waypoint_collection[car]
            .anchor
            .as_mut()
            .unwrap()
            .resolved = Some(MercatorRectangle::create_from_position(
            elsewhere,
            WAYPOINT_HALF_SIZE,
        ));
        let info = &system.waypoint_collection[car];
        assert_eq!(info.get_center(), elsewhere);
        assert_eq!(
            info.pixel_offset(),
            spoke_offset(0, WAYPOINT_HALF_SIZE, None)
        );
        assert!(matches!(info.focus_target(0.9), FocusTarget::Position(p) if p == elsewhere));
    }
}
