# Requirements from the blackout game

Written on 2026-12-01 from `../blackout/planning/DesignTreatment3.md` (sections 13 and 20), the design of the
blackout game *Dark Grid*, which uses map_iced as its map. Each requirement is checked against the code of map_iced
0.3.0; the file and line references point there. **The features stay generic:** nothing in map_iced may know about
the game. The examples come from the game only to show the use.

Order of work (suggestion): 1 → 4 → 3 → 2. The non-convex region is needed first (the districts are the base of the
map); the arrow and the badge are small; the star is the largest change.

## 1. Non-convex regions

**Use:** every district of the game is a region with a fill colour (its trust) and a click that selects it. Districts
are not convex; a district enclosed by another one needs a hole in the outer one.

**Today:** `RegionShape` (`src/annotation_system/region_system.rs`) has `Circle`, `ConvexHull` and `Sector`. Each
gives an open counter-clockwise ring, drawn as one closed path and hit-tested as a `geo::Polygon` in Mercator space.

**Click test: already solved by geo.** `Region::closest_point` calls `geo::ClosestPoint` on the Mercator polygon
(`region_system.rs:64`). For a `Polygon`, geo first checks `self.intersects(p)` and returns `Closest::Intersection`
for a point inside (`geo-0.33.1/src/algorithm/closest_point.rs:122`); `intersects` uses `coordinate_position`
(`algorithm/intersects/polygon.rs:13`), a point-in-polygon test that is correct for non-convex rings and for holes.
Outside, the nearest point is taken over the exterior and every hole. So the hit test needs no change; it only gets a
polygon with interiors.

**Requirements:**
- **A new variant** `RegionShape::Polygon { exterior: Vec<LatitudeLongitude>, holes: Vec<Vec<LatitudeLongitude>> }`.
  `RegionShape` is `#[non_exhaustive]`, so the new variant breaks no caller.
- **Orientation:** the caller may pass the rings in either direction; map_iced brings the exterior to
  counter-clockwise and the holes to clockwise (`geo::Orient`), as `RenderingClosedShape` promises counter-clockwise
  rings. Open rings; a repeated closing point is dropped.
- **Validation:** fewer than three points, or no area, gives `RegionError::DegenerateShape` (as for the hull). A ring
  that crosses itself, or a hole outside the exterior, gives a new error, e.g. `RegionError::InvalidShape`, checked
  with `geo::Validation::is_valid`. *Why reject:* for a self-crossing ring the fill rule of the drawing and the
  point-in-polygon test of geo can disagree, so a click would select a region where none is drawn.
  `RegionError` is not `#[non_exhaustive]`, so the new variant is a breaking change (0.4.0); mark it
  `#[non_exhaustive]` at the same time.
- **Drawing with holes:** `RenderingClosedShape` gets the holes, and the drawing (`map_widget_core.rs:475`) adds one
  sub-path per hole and fills with `fill::Rule::EvenOdd` (or keeps `NonZero` with the holes clockwise). Today it
  fills one path with the default rule, which already handles a non-convex ring without holes.
- **The centre must lie inside.** A region reports the centre of its bounds as its centre (`region_system.rs:193`);
  for a U-shaped district that point can lie outside. The game uses the centre as the target of arrows. *Changed
  (2026-12-01): no longer as the anchor of a star; the information drive now anchors to a district centre place of
  its own (a waypoint, section 2).* Default for `Polygon`: `geo::InteriorPoint`, a point guaranteed inside. *Option:* an
  explicit `center: Option<LatitudeLongitude>` in the variant for a hand-placed centre.
- **Projection as today:** the rings are projected vertex by vertex to Mercator and drawn with straight edges, the
  same way for drawing and hit test (`region_system.rs:177`).

**Not in map_iced:** shared borders of neighbouring districts (no gaps, no overlaps) and the neighbour relation are
the game's business (its scenario editor); map_iced draws whatever rings it gets.

**Note on overlapping regions:** a click picks the topmost annotation (`map_widget_core.rs:381`); among regions that
is the iteration order of the slot map, which after deletions is not the insertion order. With holes, districts never
overlap, so this needs no change.

## 2. Star: waypoints anchored to another annotation

**Use:** several cars working at one site are drawn spread around it, one per spoke (`blackout/planning/UI_Sketches/
Star.png`). Cars on an information drive are anchored to the district centre, a place of its own (a market square), so a waypoint
like every other site. *Changed (2026-12-01): was a region's centre.* Anchoring to a region stays possible but the
game no longer needs it.

**Today:** a waypoint has its own position only (`waypoint_system.rs:92`); it is drawn centred on it, culled and
hit-tested by its Mercator rectangle with a pixel padding (`WAYPOINT_HALF_SIZE`).

**Requirements:**
- **Anchor:** `WaypointSystem::set_anchor(key, Option<AnnotationKey>)`. An anchored waypoint ignores its own position
  and stands at the anchor's centre (`Annotation::get_center`), so a waypoint or a region can be an anchor. A deleted
  anchor drops the anchoring (the waypoint returns to its own position).
- **Spokes in pixel space:** the anchored waypoints of one anchor are drawn at a fixed pixel offset from the anchor,
  each on its own spoke, with a thin line from the anchor to the symbol. The spoke length stays the same at every zoom.
- **A waypoint keeps its spoke** from anchoring until it is unanchored; a new one takes the lowest free spoke, so no
  symbol jumps when another one leaves. Spoke angles fixed, e.g. 8 spokes at 45° starting at north; more than 8 go
  on a second, longer ring.
- **Always spread out:** no collapsing, no spiderfy. A single anchored waypoint also sits on a spoke, so the anchor's
  own symbol stays visible.
- **Hit test and culling at the drawn position:** today both use the Mercator rectangle around the waypoint's
  position plus the padding (`map_widget_core.rs:389`). An anchored waypoint must be hit and culled where it is
  drawn, i.e. at the anchor plus the pixel offset; otherwise a click on the spoke's symbol misses, and a click on the
  anchor hits every waypoint of the star.
- **Arrows and focus:** a flag on an anchored waypoint points at the drawn position; a soft focus on it focuses on
  the anchor.
- **Overlap at low zoom:** stars of nearby anchors may overlap. Accepted, no avoidance.
- **Optional, highlight per anchor:** a call that swaps the symbols of the anchor and all its anchored waypoints at
  once. The app can do the same with `update_waypoint_symbol` per waypoint, so this is a convenience only.

## 3. Count badge on a waypoint

**Use:** a lighthouse shows how many cars rest there ("×7"); the resting cars themselves are not drawn.

**Today:** nothing. The alternative on the app side, the count drawn into the icon, needs one image per count and per
highlight state, so the library feature is preferred.

**Requirements:**
- `WaypointSystem::set_badge(key, Option<String>)`: a short text drawn at a fixed corner of the symbol (e.g. top
  right), on a small filled background for contrast, scaled with the symbol size; `None` removes it.
- The badge is not part of the hit test; a click on it counts as a click on the waypoint if it lies within the
  padding.

## 4. Arrow that stays while the target is visible

**Use:** the game marks the location with the highest priority with a red arrow, and the destination of a selected
unit with a green one. Both must stay when the location comes into view.

**Today** (`map_widget_core.rs:286-297`): while the target is off screen the arrow sits at the map edge
(`radar_arrow`); while it is visible the arrow is drawn only during the animation of a soft focus, attached to the
symbol with the direction it carried in (`attached_arrow`); after the animation it vanishes (`return None`).

**Requirements:**
- **An option on the flag:** `DirectionFlag` gets a field, e.g. `stay_when_visible: bool`. With it, a visible target
  keeps an attached arrow after the animation too.
- **Direction:** an arrow that came in from the edge keeps that direction (the previous frame's arrow of the same key
  carries it, as during the animation today), so it does not turn when the target scrolls into view. A target that is
  already on screen when the flag is set gets the fixed default: **above the symbol, pointing down.** When the target
  leaves the screen, the arrow goes back to the edge as today.
- **Clicks** on the attached arrow give `MapEvent::ArrowClicked` as on the edge arrow.
- **API:** the fields of `DirectionFlag` are public, so adding one breaks every struct literal (the examples, the doc
  tests, callers). Add `DirectionFlag::new(color, priority)` with `false` as the default at the same time, so later
  fields break nothing; mark the struct `#[non_exhaustive]`.
- Update the doc of `set_flag` ("an arrow on the edge of every widget it is off screen in").

## 5. Already possible, notes for the app

- **Selected and highlighted symbols:** the game shows every icon in a normal, a selected and a highlighted variant,
  swapped with `update_waypoint_symbol`, and region colours with `update_style`. Note:
  `WaypointSymbol::image` calls `Handle::from_bytes`, which gives the image a new unique id each time
  (`iced_core-0.14/src/image.rs:136`), so the texture is uploaded anew. **Build each symbol once and clone it** for
  every swap; a clone keeps the id. Worth a sentence in the doc of `WaypointSymbol::image`.
- **Hover:** the description after a dwell time (`update_description`) fits as is; the game shows only a short
  description and highlights nothing on hover.
- **Click priority:** waypoints are drawn and hit-tested above paths and regions
  (`annotation_compound.rs:55`), so a click on a lighthouse inside a district selects the lighthouse, as the game
  needs.
