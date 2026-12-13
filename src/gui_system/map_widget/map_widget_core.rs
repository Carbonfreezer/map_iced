//! This module contains the core part of the map widget.

use crate::annotation_system::annotation_support::{
    Annotation, AnnotationKey, ClosestPoint, LabelPosition, RenderingInformation,
};
use crate::gui_system::distance_units::DistanceUnits;
use crate::gui_system::hashmap_stable::HashmapStable;
use crate::gui_system::high_level_tile_cache::TilesToDraw;
use crate::gui_system::internal_math::{
    BoundingRectangle, DrawingPositionConverter, RectConversionError, TILE_SIZE_PIXEL,
};
use crate::gui_system::latitude_longitude::LatitudeLongitude;
use crate::gui_system::map_widget::direction_arrow::{
    DEFAULT_ATTACHED_DIRECTION, PlacedArrow, arrow_hit, attached_arrow, draw_arrow, radar_arrow,
    symbol_visible,
};
use crate::gui_system::map_widget::focus::{FocalPoint, FocusRequest, FocusTarget, resolve_target};
use crate::gui_system::map_widget::focus_animation::FocusAnimation;
use crate::gui_system::map_widget::map_widget_components::{
    FONT_SIZE, MapInteractionCommand, SpecificInteractionCommand, TEXT_COLOR,
};
use crate::gui_system::map_widget::map_widget_support::{
    AnnotationInteractionState, HALO_COLOR, HoverHit, HoverTarget, fill_text_with_halo,
};
use crate::gui_system::map_widget::scale_bar::{draw_scale_bar, scale_bar};
use iced::advanced::graphics::geometry::Frame;
use iced::advanced::image::Image;
use iced::advanced::text;
use iced::widget::Action;
use iced::widget::canvas::{Cache, Geometry, LineCap, LineJoin, Path, Stroke, Text, stroke};
use iced::{Color, Point, Rectangle, Renderer, Size, Vector, alignment};
use std::time::Instant;

/// Horizontal gap between a way point symbol and its hover description.
const DESCRIPTION_GAP: f32 = 4.0;

/// The stroke width of the line from an anchor to an anchored way point.
const SPOKE_WIDTH: f32 = 1.5;

/// The colour of the line from an anchor to an anchored way point.
const SPOKE_COLOR: Color = Color::from_rgba(0.1, 0.1, 0.1, 0.8);

/// The font size of a badge as share of the half symbol size.
const BADGE_FONT_SHARE: f32 = 0.9;

/// The background of a badge.
const BADGE_BACKGROUND: Color = Color::from_rgba(0.1, 0.1, 0.1, 0.9);

/// The text colour of a badge.
const BADGE_TEXT_COLOR: Color = Color::WHITE;

/// The widget used for rendering a tile.
pub(crate) struct MapWidget {
    /// The drawing cache for the tiles.
    pub(crate) tile_drawing_cache: Cache,
    /// The copyright text overlay.
    overlay_cache: Cache,
    /// The drawing cache for the annotation info.
    annotation_cache: Cache,
    /// The drawing cache for what lies on top of the symbols: badges and arrows.
    marks_cache: Cache,
    /// The drawing cache for the scale bar, it changes with the focal point.
    scale_cache: Cache,
    /// Tiles for the current view, possibly still filling up.
    pub(crate) drawing_tiles: Vec<TilesToDraw>,
    /// Last complete set, kept as backdrop while the current one fills up.
    pub(crate) fallback_tiles: Vec<TilesToDraw>,
    /// The internal id of the widget.
    pub(crate) client_id: u32,
    /// The view this widget currently shows. Source of truth for interaction.
    pub(crate) focal_point: FocalPoint,
    /// Derived from `focal_point` plus the canvas bounds, for rendering only.
    pub(crate) position_converter: Option<DrawingPositionConverter>,
    /// The copyright text we need for drawing.
    copyright_text: String,
    /// The unit system of the scale bar.
    distance_units: DistanceUnits,
    /// All the elements that gets rendered as overlay.
    annotation_info: HashmapStable,
    /// The direction arrows of the current view, see [`Self::place_arrows`].
    arrows: Vec<PlacedArrow>,
    /// The view still to be published, a hard focus or a republish of the current
    /// one after annotation changes from the outside.
    pub(crate) focus_request: FocusRequest,
    /// The last focus that is fitted to the widget's size, see
    /// [`FocusTarget::to_fit`]. It is fitted again on every resize, until the user
    /// pans or zooms or another focus replaces it.
    pub(crate) fit: Option<FocusTarget>,
    /// The soft focus currently running, if any.
    pub(crate) animation: Option<FocusAnimation>,
    /// Counts the animations started, so that a frame published for an animation
    /// that has been replaced or cancelled in the meantime can be recognised.
    pub(crate) animation_generation: u64,
}

/// The rectangle that covers one tile.
pub(crate) const STANDARD_RECTANGLE: Rectangle = Rectangle {
    x: 0.0,
    y: 0.0,
    width: TILE_SIZE_PIXEL as f32,
    height: TILE_SIZE_PIXEL as f32,
};

impl MapWidget {
    /// Creates a new widget from the client id.
    pub fn new(
        client_id: u32,
        copyright_text: String,
        focal_point: FocalPoint,
        distance_units: DistanceUnits,
    ) -> Self {
        Self {
            tile_drawing_cache: Default::default(),
            overlay_cache: Default::default(),
            annotation_cache: Default::default(),
            marks_cache: Default::default(),
            scale_cache: Default::default(),
            drawing_tiles: vec![],
            fallback_tiles: vec![],
            client_id,
            position_converter: None,
            focal_point,
            copyright_text,
            distance_units,
            annotation_info: Default::default(),
            arrows: vec![],
            focus_request: FocusRequest::Republish,
            fit: None,
            animation: None,
            animation_generation: 0,
        }
    }

    /// Switches the unit system of the scale bar.
    pub(crate) fn set_distance_units(&mut self, distance_units: DistanceUnits) {
        self.distance_units = distance_units;
        self.scale_cache.clear();
    }

    /// Asks for the drawing position converter if existing.
    pub(crate) fn position_converter(&self) -> Option<&DrawingPositionConverter> {
        self.position_converter.as_ref()
    }

    /// The size the widget was last laid out with, `None` before the first layout.
    pub(crate) fn view_size(&self) -> Option<Size> {
        self.position_converter.as_ref().map(|c| c.drawing_size())
    }

    /// The hard focus on a [`FocusTarget`]: cancels a running soft focus and keeps
    /// the target until the next view is published, see [`FocusRequest`]. That makes
    /// an area focus right after creating the widget work.
    pub(crate) fn jump_to(&mut self, target: &FocusTarget) {
        self.cancel_animation();
        self.fit = target.to_fit();
        self.focus_request = FocusRequest::Target(target.clone());
    }

    /// The soft focus, see [`FocusAnimation`] for the path it takes. A hard focus
    /// still waiting to be published is where it starts, so that a cut followed by a
    /// move plays as such. A widget that has never been laid out has no size to plan
    /// with, it jumps instead.
    pub(crate) fn animate_to(&mut self, target: &FocusTarget) {
        let Some(view_size) = self.view_size() else {
            self.jump_to(target);
            return;
        };
        // A republish is dropped with it, the animation frames apply their views.
        let request = std::mem::replace(&mut self.focus_request, FocusRequest::None);
        self.focal_point = request.focal_point(self.focal_point, view_size);
        let end = resolve_target(target, self.focal_point, view_size);
        // Only fitted again once the animation is over, see `fitted_view`.
        self.fit = target.to_fit();
        self.animation_generation += 1;
        self.animation = Some(FocusAnimation::new(
            self.focal_point,
            end,
            view_size,
            Instant::now(),
        ));
    }

    /// Whether a frame published under `generation` still belongs to the running
    /// animation.
    pub(crate) fn is_current_animation(&self, generation: u64) -> bool {
        self.animation.is_some() && self.animation_generation == generation
    }

    /// Drops the running animation. Frames already published for it are ignored.
    pub(crate) fn cancel_animation(&mut self) {
        self.animation = None;
    }

    /// The user took the view over, a resize keeps the zoom level from now on.
    pub(crate) fn release_fit(&mut self) {
        self.fit = None;
    }

    /// The current fit resolved for `size`, `None` without one or while an
    /// animation is running, whose frames are what gets shown then.
    pub(crate) fn fitted_view(&self, size: Size) -> Option<FocalPoint> {
        if self.animation.is_some() {
            return None;
        }
        let fit = self.fit.as_ref()?;
        Some(resolve_target(fit, self.focal_point, size))
    }

    /// The view to publish with `bounds`: a waiting target, see
    /// [`FocusRequest::focal_point`], otherwise the fit for these bounds, otherwise
    /// the current view.
    pub(crate) fn focal_point_to_publish(&self, bounds: Rectangle) -> FocalPoint {
        if let FocusRequest::Target(_) = self.focus_request {
            return self
                .focus_request
                .focal_point(self.focal_point, bounds.size());
        }
        self.fitted_view(bounds.size()).unwrap_or(self.focal_point)
    }

    /// Rebuilds the converter for a new view and reports the tiles it needs.
    pub fn apply_focal_point(
        &mut self,
        focal_point: FocalPoint,
        bounds: Rectangle,
    ) -> Option<BoundingRectangle> {
        // The published point already has a waiting target resolved, see
        // `focal_point_to_publish`.
        self.focus_request = FocusRequest::None;
        let (converter, rectangle) = DrawingPositionConverter::new(
            &focal_point.position,
            focal_point.continuous_zoom_level,
            &bounds,
        );
        let zoom_changed =
            self.position_converter.as_ref().map(|c| c.zoom()) != Some(converter.zoom());
        if zoom_changed {
            let previous = std::mem::take(&mut self.drawing_tiles);
            if !previous.is_empty() {
                self.fallback_tiles = previous;
            }
        }
        self.focal_point = focal_point;
        self.position_converter = Some(converter);
        self.tile_drawing_cache.clear();
        self.scale_cache.clear();
        debug_assert!(
            !matches!(rectangle, Err(RectConversionError::NegativeSize)),
            "Negative size in rectangle detected."
        );
        rectangle.ok()
    }

    /// Does an invalidation by requesting a reset of the focal point. This is
    /// relevant, if annotations change.
    pub(crate) fn request_focal_reset(&mut self) {
        self.focus_request.republish();
    }

    /// Called from the map widget system to set the annotation information:
    /// the annotations around the view, and all flagged ones for the arrows.
    pub(crate) fn set_annotation_info(
        &mut self,
        render_points: HashmapStable,
        flagged_points: HashmapStable,
    ) {
        self.annotation_info = render_points;
        self.place_arrows(flagged_points);
        self.annotation_cache.clear();
        self.marks_cache.clear();
    }

    /// Swaps the snapshot of one annotation for a newer one that differs only in
    /// what is not drawn into the cached geometry, like its description. The caches
    /// stay, the label is drawn uncached anyway. An annotation outside this widget's
    /// view has no snapshot here and is left alone.
    pub(crate) fn refresh_annotation(
        &mut self,
        key: AnnotationKey,
        annotation: Box<dyn Annotation>,
    ) {
        self.annotation_info.replace(&key, annotation);
    }

    /// Places the direction arrows for the current view.
    ///
    /// An off screen annotation gets a radar arrow on the edge. One that comes into
    /// view during a soft focus keeps the arrow it had in the frame before, now
    /// attached to its symbol and with the direction frozen, until the animation is
    /// over. Otherwise the arrow would vanish halfway through the move, and taking
    /// the direction from the centre would spin it once the centre reaches the target.
    /// A flag that stays when visible keeps that attached arrow, sitting above the
    /// symbol and pointing down (from north) outside a soft focus, so that arrows and
    /// the symbols around a site always leave the same side free; during a soft focus
    /// it carries its direction over as the others do.
    fn place_arrows(&mut self, flagged: HashmapStable) {
        let Some(converter) = &self.position_converter else {
            self.arrows.clear();
            return;
        };
        let size = converter.drawing_size();
        let animating = self.animation.is_some();
        let previous = &self.arrows;

        let centre = Vector::new(size.width as f64 * 0.5, size.height as f64 * 0.5);
        let mut ranked: Vec<_> = flagged
            .get_iterator()
            .filter_map(|(key, annotation)| {
                let flag = annotation.get_flag()?;
                let offset = annotation.pixel_offset();
                let target = converter.get_unclipped_drawing_position(annotation.get_center())
                    + Vector::new(offset.x as f64, offset.y as f64);
                let distance = (target.x - centre.x).hypot(target.y - centre.y);
                let padding = annotation.cull_bounds().pixel_padding();
                let placement = if !symbol_visible(size, target, padding as f64) {
                    radar_arrow(size, target)?
                } else if flag.stay_when_visible && !animating {
                    attached_arrow(target, DEFAULT_ATTACHED_DIRECTION, padding)
                } else if animating {
                    let carried = previous
                        .iter()
                        .find(|arrow| arrow.key == key)
                        .map(|arrow| arrow.placement.direction);
                    let direction = match carried {
                        Some(direction) => direction,
                        None if flag.stay_when_visible => DEFAULT_ATTACHED_DIRECTION,
                        None => return None,
                    };
                    attached_arrow(target, direction, padding)
                } else {
                    return None;
                };
                let arrow = PlacedArrow {
                    key,
                    placement,
                    color: flag.color,
                };
                Some((flag.priority, distance, arrow))
            })
            .collect();

        // Drawn in this order, so the last one lies on top and wins the click: the
        // highest priority, and within one priority the nearest annotation, which is
        // the one to head for first.
        ranked.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
        self.arrows = ranked.into_iter().map(|(_, _, arrow)| arrow).collect();
    }

    /// Called from the outside if new tiles have arrived.
    pub(crate) fn set_drawing_tiles(&mut self, drawing_tiles: Vec<TilesToDraw>) {
        self.drawing_tiles = drawing_tiles;
        self.tile_drawing_cache.clear();
    }

    /// Helper function to issue a command to set a focal point.
    pub(crate) fn publish(
        &self,
        focal_point: FocalPoint,
        bounds: Rectangle,
    ) -> Option<Action<MapInteractionCommand>> {
        Some(Action::publish(MapInteractionCommand {
            client_id: self.client_id,
            command: SpecificInteractionCommand::SetFocalPoint(focal_point, bounds),
        }))
    }

    /// Like [`Self::publish`], for a view the user panned or zoomed to. It ends the
    /// current fit.
    pub(crate) fn publish_user_move(
        &self,
        focal_point: FocalPoint,
        bounds: Rectangle,
    ) -> Option<Action<MapInteractionCommand>> {
        Some(Action::publish(MapInteractionCommand {
            client_id: self.client_id,
            command: SpecificInteractionCommand::UserMoved(focal_point, bounds),
        }))
    }

    /// Prints the copyright information into the lower right corner
    fn print_copyright_text(&self, bounds: Rectangle, frame: &mut Frame<Renderer>) {
        let text_content = self.copyright_text.clone();

        // Not measured, estimated from the character count.
        let estimated_width = text_content.len() as f32 * (FONT_SIZE * 0.5);

        let padding = 5.0; // Distance from the absolute edges
        let x = bounds.width - estimated_width - padding;
        let y = bounds.height - FONT_SIZE - padding;

        fill_text_with_halo(
            frame,
            Text {
                content: text_content,
                position: Point::new(x, y),
                color: TEXT_COLOR,
                size: FONT_SIZE.into(),
                ..Default::default()
            },
        );
    }

    /// Hit test in widget coordinates against the direction arrows. Returns the key
    /// of the annotation whose arrow covers `position`, the topmost one first.
    pub(crate) fn arrow_at(&self, position: Point) -> Option<AnnotationKey> {
        self.arrows
            .iter()
            .rev()
            .find(|arrow| arrow_hit(arrow.placement, position))
            .map(|arrow| arrow.key)
    }

    /// Looks if we have an annotation at the indicated position, the topmost one first.
    /// The cull bounds are the coarse test, the closest point of the annotation within
    /// their pixel padding the fine one. Both run where the annotation is drawn, see
    /// [`Annotation::pixel_offset`].
    pub(crate) fn annotation_at(&self, position: Point) -> Option<AnnotationKey> {
        let converter = self.position_converter.as_ref()?;
        self.annotation_info
            .get_iterator()
            .rev()
            .find(|(_, annotation)| {
                let position = position - annotation.pixel_offset();
                let mercator = converter.get_mercator_for_pixel_point(position);
                let bounds = annotation.cull_bounds();
                converter.is_pixel_point_in_mercator(position, bounds)
                    && match annotation.closest_point(mercator) {
                        ClosestPoint::Inside => true,
                        ClosestPoint::Nearest(nearest) => {
                            converter.get_pixel_distance_between(mercator, nearest)
                                <= bounds.pixel_padding
                        }
                    }
            })
            .map(|(index, _)| index)
    }

    /// The hover target at `position` in widget coordinates: the annotation under it,
    /// with the anchor of its description resolved for this cursor position, together
    /// with the cursor position in latitude, longitude.
    pub(crate) fn hover_target_at(&self, position: Point) -> Option<HoverHit> {
        let key = self.annotation_at(position)?;
        let annotation = self.annotation_info.get(&key)?;
        let converter = self.position_converter.as_ref()?;
        let cursor_pos = converter.get_latitude_longitude_for_pixel_point(position);
        let anchor = match annotation.label_anchor(cursor_pos) {
            LabelPosition::AtMousePosition => cursor_pos,
            LabelPosition::FixGeoLocation(position) => position,
        };
        Some(HoverHit {
            target: HoverTarget { key, anchor },
            cursor: cursor_pos,
        })
    }

    /// The annotations and the direction arrows. Cached, because they only change
    /// with the annotation snapshot or the focal point, never with the cursor.
    ///
    /// Drawn in the order of the snapshot, regions and paths below the way points;
    /// the spoke lines of anchored way points go in between, so they run under every
    /// symbol, the anchor's included.
    pub(crate) fn draw_annotation_symbols(
        &self,
        renderer: &Renderer,
        bounds: Rectangle,
    ) -> Geometry<Renderer> {
        self.annotation_cache
            .draw(renderer, bounds.size(), |frame| {
                let Some(converter) = &self.position_converter else {
                    return;
                };
                let is_symbol = |annotation: &dyn Annotation| {
                    matches!(
                        annotation.get_render_information(),
                        RenderingInformation::Image(_) | RenderingInformation::Cross(_)
                    )
                };
                let annotations = || self.annotation_info.get_iterator().map(|(_, a)| a);
                for annotation in annotations().filter(|a| !is_symbol(*a)) {
                    draw_shape(frame, converter, annotation);
                }
                for annotation in annotations() {
                    draw_spoke(frame, converter, annotation);
                }
                for annotation in annotations().filter(|a| is_symbol(*a)) {
                    draw_symbol(frame, converter, annotation);
                }
            })
    }

    /// What lies on top of the symbols: the badges, then the direction arrows. Drawn
    /// into a canvas above the annotations (see `MarksOverlay`), as their shapes are
    /// meshes, which iced renders under every image of the same layer: in the
    /// annotation canvas a badge would hide under its own symbol, an arrow under the
    /// symbols around its target.
    pub(crate) fn draw_annotation_marks(
        &self,
        renderer: &Renderer,
        bounds: Rectangle,
    ) -> Geometry<Renderer> {
        self.marks_cache.draw(renderer, bounds.size(), |frame| {
            if let Some(converter) = &self.position_converter {
                for (_, annotation) in self.annotation_info.get_iterator() {
                    draw_badge_of(frame, converter, annotation);
                }
            }
            for arrow in &self.arrows {
                draw_arrow(frame, arrow.placement, arrow.color);
            }
        })
    }

    /// Everything that depends on the overlay interaction state. Deliberately *not*
    /// cached, so a changed state shows up on the next redraw without anyone having
    /// to invalidate a cache.
    pub(crate) fn draw_annotation_interaction(
        &self,
        renderer: &Renderer,
        bounds: Rectangle,
        state: &AnnotationInteractionState,
        cursor: Option<Point>,
    ) -> Geometry<Renderer> {
        let mut frame = Frame::new(renderer, bounds.size());

        if let Some(target) = state.description_target()
            && let Some(annotation) = self.annotation_info.get(&target.key)
            && let Some(converter) = self.position_converter.as_ref()
            && let Some(cursor_pos) =
                cursor.map(|x| converter.get_latitude_longitude_for_pixel_point(x))
            && let Some(description) = annotation.description(cursor_pos)
        {
            let label_pos =
                converter.get_drawing_position(target.anchor) + annotation.pixel_offset();
            let padding = annotation.cull_bounds().pixel_padding();
            fill_text_with_halo(
                &mut frame,
                Text {
                    content: description,
                    position: Point::new(label_pos.x + padding + DESCRIPTION_GAP, label_pos.y),
                    color: TEXT_COLOR,
                    size: FONT_SIZE.into(),
                    ..Default::default()
                },
            );
        }

        frame.into_geometry()
    }

    /// The copyright overlay. Cached, it only depends on the widget size.
    pub(crate) fn draw_copyright(
        &self,
        renderer: &Renderer,
        bounds: Rectangle,
    ) -> Geometry<Renderer> {
        self.overlay_cache.draw(renderer, bounds.size(), |frame| {
            self.print_copyright_text(bounds, frame);
        })
    }

    /// The scale bar, measured at the latitude of the centre of the view.
    pub(crate) fn draw_scale(&self, renderer: &Renderer, bounds: Rectangle) -> Geometry<Renderer> {
        self.scale_cache.draw(renderer, bounds.size(), |frame| {
            if let Some(bar) = scale_bar(
                self.focal_point.position.latitude,
                self.focal_point.continuous_zoom_level,
                self.distance_units,
            ) {
                draw_scale_bar(frame, bounds.size(), &bar);
            }
        })
    }
}

/// Draws a region or a path; symbols are left to [`draw_symbol`].
fn draw_shape(
    frame: &mut Frame<Renderer>,
    converter: &DrawingPositionConverter,
    annotation: &dyn Annotation,
) {
    let to_point = |position: &LatitudeLongitude| {
        let pos = converter.get_drawing_position(*position);
        Point::new(pos.x, pos.y)
    };
    match annotation.get_render_information() {
        RenderingInformation::Polygon(poly_info) => {
            // One sub-path per ring, the holes run the other way round, so the
            // non-zero rule leaves them empty.
            let outline = Path::new(|builder| {
                for ring in std::iter::once(&poly_info.positions_ccw).chain(&poly_info.holes_cw) {
                    let mut drawing_points = ring.iter().map(to_point);
                    let Some(first_point) = drawing_points.next() else {
                        continue;
                    };
                    builder.move_to(first_point);
                    for point in drawing_points {
                        builder.line_to(point);
                    }
                    builder.close();
                }
            });
            frame.fill(&outline, poly_info.core_color);
            frame.stroke(
                &outline,
                Stroke {
                    width: 1.5,
                    style: stroke::Style::Solid(poly_info.border_color),
                    ..Stroke::default()
                },
            );
        }
        RenderingInformation::Line {
            positions,
            color,
            width,
        } => {
            let mut drawing_points = positions.iter().map(to_point);
            let Some(first_point) = drawing_points.next() else {
                return;
            };
            let line = Path::new(|builder| {
                builder.move_to(first_point);
                for point in drawing_points {
                    builder.line_to(point);
                }
            });
            frame.stroke(
                &line,
                Stroke {
                    width,
                    style: stroke::Style::Solid(color),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                },
            );
        }
        RenderingInformation::Image(_) | RenderingInformation::Cross(_) => {}
    }
}

/// Draws the line from the anchor to an anchored way point, see
/// [`Annotation::pixel_offset`]. It ends at the edge of the symbol, so it does not
/// show through a cross.
fn draw_spoke(
    frame: &mut Frame<Renderer>,
    converter: &DrawingPositionConverter,
    annotation: &dyn Annotation,
) {
    let offset = annotation.pixel_offset();
    let length = offset.x.hypot(offset.y);
    let padding = annotation.cull_bounds().pixel_padding();
    if length <= padding {
        return;
    }
    let anchor = Point::ORIGIN + converter.get_drawing_position(annotation.get_center());
    let end = anchor + offset * (1.0 - padding / length);
    let line = Path::line(anchor, end);
    for (width, color) in [(SPOKE_WIDTH + 2.0, HALO_COLOR), (SPOKE_WIDTH, SPOKE_COLOR)] {
        frame.stroke(
            &line,
            Stroke {
                width,
                style: stroke::Style::Solid(color),
                line_cap: LineCap::Round,
                ..Stroke::default()
            },
        );
    }
}

/// Draws a way point symbol where it stands; its badge comes with
/// [`draw_badge_of`].
fn draw_symbol(
    frame: &mut Frame<Renderer>,
    converter: &DrawingPositionConverter,
    annotation: &dyn Annotation,
) {
    let draw_pos =
        converter.get_drawing_position(annotation.get_center()) + annotation.pixel_offset();
    let padding = annotation.cull_bounds().pixel_padding();
    match annotation.get_render_information() {
        RenderingInformation::Image(handle) => {
            // Centred on the position, with the same extent as the cross.
            frame.draw_image(
                Rectangle {
                    x: draw_pos.x - padding,
                    y: draw_pos.y - padding,
                    width: padding * 2.0,
                    height: padding * 2.0,
                },
                Image::new(handle),
            );
        }
        RenderingInformation::Cross(color) => {
            let mut draw_cross = |stroke: Stroke| {
                frame.stroke(
                    &Path::line(
                        Point::new(-padding, -padding) + draw_pos,
                        Point::new(padding, padding) + draw_pos,
                    ),
                    stroke,
                );
                frame.stroke(
                    &Path::line(
                        Point::new(-padding, padding) + draw_pos,
                        Point::new(padding, -padding) + draw_pos,
                    ),
                    stroke,
                )
            };
            draw_cross(Stroke {
                width: 4.0,
                style: stroke::Style::Solid(HALO_COLOR),
                ..Stroke::default()
            });
            draw_cross(Stroke {
                width: 2.0,
                style: stroke::Style::Solid(color),
                ..Stroke::default()
            });
        }
        RenderingInformation::Polygon(_) | RenderingInformation::Line { .. } => {}
    }
}

/// Draws the badge of a way point symbol, if it has one, at the symbol's top right
/// corner.
fn draw_badge_of(
    frame: &mut Frame<Renderer>,
    converter: &DrawingPositionConverter,
    annotation: &dyn Annotation,
) {
    let Some(badge) = annotation.badge() else {
        return;
    };
    let draw_pos =
        converter.get_drawing_position(annotation.get_center()) + annotation.pixel_offset();
    let padding = annotation.cull_bounds().pixel_padding();
    draw_badge(
        frame,
        Point::new(padding, -padding) + draw_pos,
        padding,
        badge,
    );
}

/// Draws `text` as a badge centred on `corner`, sized for a symbol of half size
/// `half_size`: light text on a dark rounded background.
fn draw_badge(frame: &mut Frame<Renderer>, corner: Point, half_size: f32, text: &str) {
    let font_size = half_size * BADGE_FONT_SHARE;
    // Not measured, estimated from the character count.
    let width = (text.chars().count() as f32 * 0.6 + 0.6) * font_size;
    let height = font_size * 1.3;
    let size = Size::new(width.max(height), height);
    let top_left = corner - Vector::new(size.width * 0.5, size.height * 0.5);
    let background = Path::rounded_rectangle(top_left, size, (height * 0.5).into());
    frame.fill(&background, BADGE_BACKGROUND);
    frame.stroke(
        &background,
        Stroke {
            width: 1.0,
            style: stroke::Style::Solid(HALO_COLOR),
            ..Stroke::default()
        },
    );
    frame.fill_text(Text {
        content: text.to_string(),
        position: corner,
        color: BADGE_TEXT_COLOR,
        size: font_size.into(),
        align_x: text::Alignment::Center,
        align_y: alignment::Vertical::Center,
        ..Default::default()
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_system::LatitudeLongitude;

    fn trier() -> FocalPoint {
        FocalPoint {
            position: LatitudeLongitude::new(49.75, 6.63),
            continuous_zoom_level: 12.0,
        }
    }

    fn bounds(width: f32, height: f32) -> Rectangle {
        Rectangle {
            x: 0.0,
            y: 0.0,
            width,
            height,
        }
    }

    #[test]
    fn area_focus_before_the_first_layout_waits_for_the_size() {
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        let dom = LatitudeLongitude::new(49.7554, 6.6436);
        let target = FocusTarget::around(dom, 1_000.0);
        widget.jump_to(&target);
        // Nothing resolved yet, the view is still the start one.
        assert_eq!(widget.focal_point.continuous_zoom_level, 12.0);

        // Every event before the first application publishes, here two of them, and
        // both carry the fitted view.
        let size = Size::new(594.0, 492.0);
        let first = widget.focal_point_to_publish(bounds(size.width, size.height));
        let second = widget.focal_point_to_publish(bounds(size.width, size.height));
        widget.apply_focal_point(first, bounds(size.width, size.height));
        widget.apply_focal_point(second, bounds(size.width, size.height));
        let expected = resolve_target(&target, trier(), size);
        assert_eq!(
            widget.focal_point.continuous_zoom_level,
            expected.continuous_zoom_level
        );
        assert_ne!(expected.continuous_zoom_level, 12.0);

        // Resolved once: what gets published next is the view as it is.
        let published = widget.focal_point_to_publish(bounds(size.width, size.height));
        assert_eq!(
            published.continuous_zoom_level,
            widget.focal_point.continuous_zoom_level
        );
    }

    #[test]
    fn radius_changes_the_fitted_zoom() {
        let size = Size::new(594.0, 492.0);
        let fitted_zoom = |radius| {
            let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
            widget.jump_to(&FocusTarget::around(trier().position, radius));
            widget
                .focal_point_to_publish(bounds(size.width, size.height))
                .continuous_zoom_level
        };
        let wide = fitted_zoom(1_000.0);
        let close = fitted_zoom(300.0);
        // Both stay below MAXIMUM_AREA_ZOOM_LEVEL, so the zoom follows the radius
        // exactly: log2 of the ratio.
        let expected = (1_000.0f32 / 300.0).log2();
        assert!((close - wide - expected).abs() < 0.01, "{wide} vs {close}");
    }

    #[test]
    fn position_focus_drops_a_waiting_area() {
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        widget.jump_to(&FocusTarget::around(trier().position, 1_000.0));
        widget.jump_to(&FocusTarget::Position(trier().position));
        let published = widget.focal_point_to_publish(bounds(594.0, 492.0));
        assert_eq!(published.continuous_zoom_level, 12.0);
    }

    #[test]
    fn annotation_reset_keeps_a_waiting_target() {
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        widget.jump_to(&FocusTarget::around(trier().position, 1_000.0));
        widget.request_focal_reset();
        let published = widget.focal_point_to_publish(bounds(594.0, 492.0));
        assert_ne!(published.continuous_zoom_level, 12.0);
    }

    /// A widget that has been laid out once at 594 x 492 after `target`.
    fn fitted_widget(target: &FocusTarget) -> MapWidget {
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        widget.jump_to(target);
        let start = bounds(594.0, 492.0);
        widget.apply_focal_point(widget.focal_point_to_publish(start), start);
        widget
    }

    #[test]
    fn fitted_targets_follow_a_resize() {
        for target in [
            FocusTarget::CompleteMap,
            FocusTarget::around(trier().position, 1_000.0),
        ] {
            let widget = fitted_widget(&target);
            let before = widget.focal_point.continuous_zoom_level;
            // Twice the size in both directions is one level closer.
            let after = widget
                .focal_point_to_publish(bounds(1188.0, 984.0))
                .continuous_zoom_level;
            assert!(
                (after - before - 1.0).abs() < 1e-4,
                "{target:?}: {before} -> {after}"
            );
        }
    }

    #[test]
    fn user_move_ends_the_fit() {
        let mut widget = fitted_widget(&FocusTarget::CompleteMap);
        let before = widget.focal_point.continuous_zoom_level;
        widget.release_fit();
        let after = widget.focal_point_to_publish(bounds(1188.0, 984.0));
        assert_eq!(after.continuous_zoom_level, before);
    }

    #[test]
    fn position_jump_ends_the_fit() {
        let mut widget = fitted_widget(&FocusTarget::CompleteMap);
        widget.jump_to(&FocusTarget::Position(trier().position));
        let start = bounds(594.0, 492.0);
        widget.apply_focal_point(widget.focal_point_to_publish(start), start);
        let before = widget.focal_point.continuous_zoom_level;
        let after = widget.focal_point_to_publish(bounds(1188.0, 984.0));
        assert_eq!(after.continuous_zoom_level, before);
    }

    #[test]
    fn running_animation_is_not_cut_short_by_its_fit() {
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        widget.apply_focal_point(trier(), bounds(594.0, 492.0));
        widget.animate_to(&FocusTarget::CompleteMap);
        // An annotation change during the animation republishes the current view.
        widget.request_focal_reset();
        let published = widget.focal_point_to_publish(bounds(594.0, 492.0));
        assert_eq!(published.continuous_zoom_level, 12.0);
        // Once over, the fit takes over again.
        widget.cancel_animation();
        let fitted = widget
            .fitted_view(Size::new(594.0, 492.0))
            .expect("fit kept");
        assert_ne!(fitted.continuous_zoom_level, 12.0);
    }

    #[test]
    fn animation_starts_from_a_waiting_cut() {
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        widget.apply_focal_point(trier(), bounds(594.0, 492.0));
        // Cut to Mertert, then move on to Köln.
        let mertert = LatitudeLongitude::new(49.7031, 6.4797);
        let koeln = LatitudeLongitude::new(50.9413, 6.9583);
        let earlier = Instant::now();
        widget.jump_to(&FocusTarget::Position(mertert));
        widget.animate_to(&FocusTarget::Position(koeln));
        assert!(!widget.focus_request.is_pending());
        let animation = widget.animation.as_ref().expect("animation started");
        let (begin, finished) = animation.sample(earlier);
        assert!(!finished);
        assert!((begin.position.latitude - mertert.latitude).abs() < 1e-9);
        assert!((begin.position.longitude - mertert.longitude).abs() < 1e-9);
    }

    /// A widget laid out at 600 x 400 around Trier with the way points of `system`
    /// as snapshot, anchors resolved.
    fn widget_with(
        system: &mut crate::annotation_system::annotation_compound::AnnotationSystem,
    ) -> MapWidget {
        system.resolve_anchors();
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        widget.apply_focal_point(trier(), bounds(600.0, 400.0));
        let snapshot = || {
            HashmapStable::new(
                system
                    .get_complete_render_list()
                    .map(|(key, annotation)| (key, annotation.clone_box())),
            )
        };
        widget.set_annotation_info(snapshot(), snapshot());
        widget
    }

    #[test]
    fn anchored_way_point_is_hit_on_its_spoke() {
        use crate::annotation_system::waypoint_system::{
            WAYPOINT_HALF_SIZE, WaypointSymbol, spoke_offset,
        };
        let mut system = crate::annotation_system::annotation_compound::AnnotationSystem::default();
        let symbol = WaypointSymbol::cross(iced::Color::WHITE);
        let site = trier().position;
        let anchor = system
            .waypoint_system
            .add_way_point(symbol.clone(), site, None);
        let car = system.waypoint_system.add_way_point(symbol, site, None);
        system
            .waypoint_system
            .set_anchor(car, Some(anchor.into()))
            .unwrap();
        let widget = widget_with(&mut system);

        let centre = Point::new(300.0, 200.0);
        assert_eq!(widget.annotation_at(centre), Some(anchor.into()));
        let on_spoke = centre + spoke_offset(0, WAYPOINT_HALF_SIZE, None);
        assert_eq!(widget.annotation_at(on_spoke), Some(car.into()));
    }

    #[test]
    fn staying_arrow_points_down_onto_a_visible_target() {
        use crate::annotation_system::annotation_support::DirectionFlag;
        use crate::annotation_system::waypoint_system::WaypointSymbol;
        let mut system = crate::annotation_system::annotation_compound::AnnotationSystem::default();
        let symbol = WaypointSymbol::cross(iced::Color::WHITE);
        let staying = system
            .waypoint_system
            .add_way_point(symbol.clone(), trier().position, None);
        let vanishing = system
            .waypoint_system
            .add_way_point(symbol, trier().position, None);
        let flag = DirectionFlag::new(iced::Color::WHITE, 0);
        system
            .waypoint_system
            .set_flag(staying, Some(flag.with_stay_when_visible(true)))
            .unwrap();
        system
            .waypoint_system
            .set_flag(vanishing, Some(flag))
            .unwrap();
        let widget = widget_with(&mut system);

        assert_eq!(widget.arrows.len(), 1);
        let arrow = widget.arrows[0];
        assert_eq!(arrow.key, staying.into());
        assert_eq!(arrow.placement.direction, Vector::new(0.0, 1.0));
        assert!(arrow.placement.tip.y < 200.0, "above the symbol");
        let on_arrow = arrow.placement.tip - Vector::new(0.0, 5.0);
        assert_eq!(widget.arrow_at(on_arrow), Some(staying.into()));
    }

    #[test]
    fn staying_arrow_turns_north_once_attached() {
        use crate::annotation_system::annotation_support::DirectionFlag;
        use crate::annotation_system::waypoint_system::WaypointSymbol;
        let mut system = crate::annotation_system::annotation_compound::AnnotationSystem::default();
        let target = system.waypoint_system.add_way_point(
            WaypointSymbol::cross(iced::Color::WHITE),
            trier().position,
            None,
        );
        let flag = DirectionFlag::new(iced::Color::WHITE, 0).with_stay_when_visible(true);
        system.waypoint_system.set_flag(target, Some(flag)).unwrap();
        let snapshot = || {
            HashmapStable::new(
                system
                    .get_complete_render_list()
                    .map(|(key, annotation)| (key, annotation.clone_box())),
            )
        };
        let mut widget = MapWidget::new(0, String::new(), trier(), DistanceUnits::Metric);
        // Far west of the target: the arrow sits on the east edge, pointing east.
        let west = FocalPoint {
            position: LatitudeLongitude::new(49.75, 6.0),
            ..trier()
        };
        widget.apply_focal_point(west, bounds(600.0, 400.0));
        widget.set_annotation_info(snapshot(), snapshot());
        assert_eq!(widget.arrows[0].placement.direction, Vector::new(1.0, 0.0));

        // In view without a soft focus: above the symbol, pointing down, whatever the
        // direction it came in with.
        widget.apply_focal_point(trier(), bounds(600.0, 400.0));
        widget.set_annotation_info(snapshot(), snapshot());
        let arrow = widget.arrows[0].placement;
        assert_eq!(arrow.direction, Vector::new(0.0, 1.0));
        assert!(arrow.tip.y < 200.0, "above the symbol, pointing at it");
    }
}
