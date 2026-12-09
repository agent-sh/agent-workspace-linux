//! Workspace pixels and COSMIC's logical layout.
//!
//! Workspace coordinates are physical pixels, with the outputs side by side at
//! their own pixel size. COSMIC places windows and the pointer in logical
//! units, and each output has its own scale. Every conversion between the two
//! goes through [`Layout`], built from the outputs the compositor has now.
use crate::workspace::WorkspaceOutput;
use anyhow::{bail, Context, Result};

/// COSMIC reports the pointer on the output that holds its position rounded
/// to a whole logical unit. Within half a unit of an output's right or bottom
/// edge that is the next output, or none. Input stays this far inside.
const POINTER_EDGE: f64 = 0.5 + 1.0 / 64.0;

/// COSMIC tiles a floating window that is dropped with the pointer this near
/// an edge of the output under it, in logical units, instead of placing it:
/// 31 units from the right or bottom edge tiles, 32 does not, at scale 2 and
/// at 1.5.
pub(crate) const EDGE_TILE: f64 = 32.0;

/// How far from an output's edges a move keeps the pointer where the window
/// leaves it the choice.
const EDGE_CLEAR: f64 = 48.0;

/// Size of an output in the compositor's logical layout, rounded as COSMIC does.
pub(crate) fn logical_size(mode: (i32, i32), scale: f64) -> (i32, i32) {
    (
        (f64::from(mode.0) / scale).round() as i32,
        (f64::from(mode.1) / scale).round() as i32,
    )
}

/// A window in the logical layout: left, top, width, height.
pub(crate) type LogicalRect = (f64, f64, f64, f64);

/// Which part of a window the pointer may hold for a drag.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Hold {
    /// Anywhere in the window: the middle of what can be held, moved as far
    /// as needed to end clear of the edges of the output the drag ends on.
    Anywhere,
    /// In the bottom-right quarter, as near that corner as possible: COSMIC
    /// resizes the corner of the quarter the pointer is in.
    BottomRight,
}

pub(crate) struct Layout {
    outputs: Vec<WorkspaceOutput>,
}

impl Layout {
    pub(crate) fn new(outputs: Vec<WorkspaceOutput>) -> Result<Self> {
        if outputs.is_empty() {
            bail!("COSMIC has no enabled output");
        }
        if outputs
            .iter()
            .any(|o| !o.scale.is_finite() || o.scale <= 0.)
        {
            bail!("invalid COSMIC output scale");
        }
        Ok(Self { outputs })
    }

    /// A session with one output, which lists none: the whole workspace at
    /// the session scale.
    pub(crate) fn single(width: u32, height: u32, scale: f64) -> Result<Self> {
        Self::new(vec![WorkspaceOutput {
            name: String::new(),
            x: 0,
            y: 0,
            width,
            height,
            scale,
            logical_x: 0,
            logical_y: 0,
        }])
    }

    /// Left, top, right and bottom of an output in logical units.
    fn logical_bounds(output: &WorkspaceOutput) -> (f64, f64, f64, f64) {
        let (width, height) =
            logical_size((output.width as i32, output.height as i32), output.scale);
        (
            f64::from(output.logical_x),
            f64::from(output.logical_y),
            f64::from(output.logical_x + width),
            f64::from(output.logical_y + height),
        )
    }

    fn pixel_output(&self, x: i32, y: i32) -> Option<usize> {
        self.outputs.iter().position(|o| {
            (o.x..o.x + o.width as i32).contains(&x) && (o.y..o.y + o.height as i32).contains(&y)
        })
    }

    /// The output nearest to a pixel that is on none.
    fn nearest_pixel_output(&self, x: i32, y: i32) -> usize {
        let distance = |o: &WorkspaceOutput| {
            let dx = (o.x - x).max(x - (o.x + o.width as i32 - 1)).max(0) as i64;
            let dy = (o.y - y).max(y - (o.y + o.height as i32 - 1)).max(0) as i64;
            dx * dx + dy * dy
        };
        (0..self.outputs.len())
            .min_by_key(|index| distance(&self.outputs[*index]))
            .unwrap_or(0)
    }

    fn pixel_to_logical(output: &WorkspaceOutput, x: i32, y: i32) -> (f64, f64) {
        (
            f64::from(output.logical_x) + f64::from(x - output.x) / output.scale,
            f64::from(output.logical_y) + f64::from(y - output.y) / output.scale,
        )
    }

    /// Where the pointer goes for a workspace pixel. The pixel must be on an
    /// output. On an output's last column or row the pointer stays just
    /// inside the edge, where COSMIC still reports it on that output.
    pub(crate) fn pointer(&self, x: i32, y: i32) -> Result<(f64, f64)> {
        let output = &self.outputs[self
            .pixel_output(x, y)
            .with_context(|| format!("workspace point {x},{y} is on no output"))?];
        let (px, py) = Self::pixel_to_logical(output, x, y);
        let (_, _, right, bottom) = Self::logical_bounds(output);
        Ok((px.min(right - POINTER_EDGE), py.min(bottom - POINTER_EDGE)))
    }

    /// The logical position of a workspace pixel, for a window corner, and
    /// the output it was converted by: the one the pixel is on, or the
    /// nearest one, continued past its edge, for a pixel on none.
    pub(crate) fn logical(&self, x: i32, y: i32) -> ((f64, f64), usize) {
        let index = self
            .pixel_output(x, y)
            .unwrap_or_else(|| self.nearest_pixel_output(x, y));
        (Self::pixel_to_logical(&self.outputs[index], x, y), index)
    }

    /// Where a window's corner goes for a workspace pixel, and the output
    /// that pixel belongs to. Windows sit on whole logical units; the nearest
    /// one that is still on the pixel's output.
    pub(crate) fn corner(&self, x: i32, y: i32) -> ((f64, f64), usize) {
        let ((logical_x, logical_y), index) = self.logical(x, y);
        let (left, top, right, bottom) = Self::logical_bounds(&self.outputs[index]);
        let whole = |value: f64, low: f64, high: f64| {
            let rounded = value.round();
            if (low..high).contains(&value) && rounded >= high {
                high - 1.0
            } else {
                rounded
            }
        };
        (
            (whole(logical_x, left, right), whole(logical_y, top, bottom)),
            index,
        )
    }

    /// Workspace geometry of a window: x, y, width and height in pixels.
    /// COSMIC keeps a window on one output and draws it only there, so
    /// `rect`, the window in the logical layout, converts by that output
    /// alone. The part past the output's edge is not drawn anywhere, as at
    /// the edge of the workspace.
    pub(crate) fn window_geometry(
        &self,
        rect: (i32, i32, i32, i32),
        output: usize,
    ) -> (i32, i32, u32, u32) {
        let o = &self.outputs[output.min(self.outputs.len() - 1)];
        let pixels = |units: i32| (f64::from(units) * o.scale).round() as i32;
        (
            o.x + pixels(rect.0 - o.logical_x),
            o.y + pixels(rect.1 - o.logical_y),
            pixels(rect.2).max(0) as u32,
            pixels(rect.3).max(0) as u32,
        )
    }

    /// The scale of the output a window is on.
    pub(crate) fn scale(&self, output: usize) -> f64 {
        self.outputs[output.min(self.outputs.len() - 1)].scale
    }

    /// How far a logical point on `output` is from the nearest edge of it.
    pub(crate) fn edge_distance(&self, point: (f64, f64), output: usize) -> f64 {
        let (left, top, right, bottom) =
            Self::logical_bounds(&self.outputs[output.min(self.outputs.len() - 1)]);
        (point.0 - left)
            .min(right - point.0)
            .min(point.1 - top)
            .min(bottom - point.1)
    }

    /// How far into a window of `size` the pointer can hold it while the
    /// window's corner goes from `from` to `to`. The held point starts on
    /// output `start`, the one the window is on: no other output shows the
    /// window, so the pointer would not find it there. It ends on output
    /// `end`, or on any output when `end` is `None`. `None` when the window
    /// has no such point.
    pub(crate) fn hold(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        size: (f64, f64),
        hold: Hold,
        (start, end): (usize, Option<usize>),
    ) -> Option<(f64, f64)> {
        let (low, high) = match hold {
            Hold::Anywhere => ((0.0, 0.0), (size.0 - 1.0, size.1 - 1.0)),
            Hold::BottomRight => (
                (size.0 / 2.0 + 1.0, size.1 / 2.0 + 1.0),
                (size.0 - 2.0, size.1 - 2.0),
            ),
        };
        let start = Self::logical_bounds(self.outputs.get(start)?);
        let mut best: Option<(f64, (f64, f64))> = None;
        for (index, output) in self.outputs.iter().enumerate() {
            if end.is_some_and(|end| end != index) {
                continue;
            }
            let end = Self::logical_bounds(output);
            // The offsets that keep the held point on `start` at `from` and
            // on this output at `to`, along one axis.
            let range = |low: f64, high: f64, from: f64, to: f64, a: (f64, f64), b: (f64, f64)| {
                (
                    low.max(a.0 - from).max(b.0 - to),
                    high.min(a.1 - POINTER_EDGE - from)
                        .min(b.1 - POINTER_EDGE - to),
                )
            };
            let x = range(
                low.0,
                high.0,
                from.0,
                to.0,
                (start.0, start.2),
                (end.0, end.2),
            );
            let y = range(
                low.1,
                high.1,
                from.1,
                to.1,
                (start.1, start.3),
                (end.1, end.3),
            );
            if x.0 > x.1 || y.0 > y.1 {
                continue;
            }
            let room = (x.1 - x.0).min(y.1 - y.0);
            if best.is_none_or(|(most, _)| room > most) {
                // The offset in `range` that ends the drag clear of the
                // output's edges: the nearest such to the middle, or the one
                // farthest from an edge when none is clear.
                let clear = |range: (f64, f64), to: f64, bounds: (f64, f64)| {
                    let low = range.0.max(bounds.0 + EDGE_CLEAR - to);
                    let high = range.1.min(bounds.1 - EDGE_CLEAR - to);
                    if low <= high {
                        ((range.0 + range.1) / 2.0).clamp(low, high)
                    } else {
                        ((bounds.0 + bounds.1) / 2.0 - to).clamp(range.0, range.1)
                    }
                };
                let point = match hold {
                    Hold::Anywhere => (
                        clear(x, to.0, (end.0, end.2)),
                        clear(y, to.1, (end.1, end.3)),
                    ),
                    Hold::BottomRight => (x.1, y.1),
                };
                best = Some((room, point));
            }
        }
        best.map(|(_, point)| point)
    }
}

#[cfg(test)]
mod tests {
    use super::{logical_size, Hold, Layout, EDGE_TILE};
    use crate::workspace::WorkspaceOutput;

    fn output(index: i32, x: i32, size: (u32, u32), scale: f64, logical_x: i32) -> WorkspaceOutput {
        WorkspaceOutput {
            name: format!("WINIT-{index}"),
            x,
            y: 0,
            width: size.0,
            height: size.1,
            scale,
            logical_x,
            logical_y: 0,
        }
    }

    /// 1920x1080 at scale 2 beside 1280x1920 at scale 1.5: logical 960x540
    /// at 0,0 and 853x1280 at 960,0.
    fn layout() -> Layout {
        Layout::new(vec![
            output(0, 0, (1920, 1080), 2.0, 0),
            output(1, 1920, (1280, 1920), 1.5, 960),
        ])
        .unwrap()
    }

    /// The output COSMIC reports a pointer on: the one holding its position
    /// rounded to whole logical units.
    fn reported_on(layout: &Layout, point: (f64, f64)) -> Option<usize> {
        let (x, y) = (point.0.round(), point.1.round());
        layout.outputs.iter().position(|o| {
            let (left, top, right, bottom) = Layout::logical_bounds(o);
            (left..right).contains(&x) && (top..bottom).contains(&y)
        })
    }

    #[test]
    fn logical_sizes_round_like_the_compositor() {
        assert_eq!(logical_size((3840, 2160), 2.0), (1920, 1080));
        assert_eq!(logical_size((1280, 1920), 1.5), (853, 1280));
        assert_eq!(logical_size((1600, 1000), 1.5), (1067, 667));
    }

    #[test]
    fn one_output_divides_by_the_session_scale() {
        let layout = Layout::single(1200, 900, 1.5).unwrap();
        assert_eq!(layout.pointer(600, 450).unwrap(), (400.0, 300.0));
        assert!(layout.pointer(1200, 0).is_err());
        assert_eq!(
            layout.window_geometry((100, 50, 400, 300), 0),
            (150, 75, 600, 450)
        );
        // Partly off screen.
        assert_eq!(
            layout.window_geometry((-100, -50, 400, 300), 0),
            (-150, -75, 600, 450)
        );
        assert_eq!(layout.logical(-150, -75), ((-100.0, -50.0), 0));
    }

    #[test]
    fn each_output_converts_pixels_with_its_own_scale() {
        let layout = layout();
        assert_eq!(layout.pointer(1918, 1078).unwrap(), (959.0, 539.0));
        // The first pixel of the second output is its logical origin.
        assert_eq!(layout.pointer(1920, 0).unwrap(), (960.0, 0.0));
        assert_eq!(layout.pointer(1920 + 300, 150).unwrap(), (1160.0, 100.0));
        assert_eq!(layout.logical(1920 + 300, 150), ((1160.0, 100.0), 1));
        // Below the shorter output there is no screen.
        assert!(layout.pointer(500, 1500).is_err());
        assert!(layout.pointer(3200, 0).is_err());
        assert!(layout.pointer(-1, 0).is_err());
        // A window corner there continues the output above it.
        assert_eq!(layout.logical(500, 1500), ((250.0, 750.0), 0));
        assert_eq!(layout.logical(3300, -30), ((1880.0, -20.0), 1));
    }

    #[test]
    fn a_window_corner_is_a_whole_unit_on_the_output_of_its_pixel() {
        let layout = layout();
        assert_eq!(layout.corner(100, 900), ((50.0, 450.0), 0));
        assert_eq!(layout.corner(901, 333), ((451.0, 167.0), 0));
        assert_eq!(layout.corner(1920 + 100, 100), ((1027.0, 67.0), 1));
        // The last pixel of the first output is not the second output's first unit.
        assert_eq!(layout.corner(1919, 1079), ((959.0, 539.0), 0));
        // Off every output: the nearest one, past its edge.
        assert_eq!(layout.corner(-201, -60), ((-101.0, -30.0), 0));
        assert_eq!(layout.corner(100, 1500), ((50.0, 750.0), 0));
    }

    // PR 237 review: a pointer on an output's last column or row was reported
    // on the next output or on none.
    #[test]
    fn the_last_column_and_row_of_an_output_stay_reportable() {
        let layout = layout();
        for (x, y, screen) in [
            (3199, 1919, 1),
            (3199, 0, 1),
            (1920, 1919, 1),
            (1919, 1000, 0),
            (1919, 1079, 0),
            (0, 1079, 0),
            (1918, 1078, 0),
        ] {
            let point = layout.pointer(x, y).unwrap();
            assert_eq!(
                reported_on(&layout, point),
                Some(screen),
                "{x},{y} -> {point:?}"
            );
            // The pointer stays within one logical unit of the pixel asked for.
            let (exact, _) = layout.logical(x, y);
            assert!((exact.0 - point.0).abs() < 1.0 && (exact.1 - point.1).abs() < 1.0);
        }
        let single = Layout::single(1920, 1080, 2.0).unwrap();
        let point = single.pointer(1919, 1079).unwrap();
        assert_eq!(reported_on(&single, point), Some(0), "{point:?}");
    }

    #[test]
    fn a_window_has_the_scale_of_the_output_it_is_on() {
        let layout = layout();
        assert_eq!(
            layout.window_geometry((50, 50, 360, 240), 0),
            (100, 100, 720, 480)
        );
        assert_eq!(
            layout.window_geometry((1160, 100, 360, 240), 1),
            (2220, 150, 540, 360)
        );
        // On the first output and past its right edge: all in its pixels.
        // The second output does not draw it.
        assert_eq!(
            layout.window_geometry((850, 75, 360, 240), 0),
            (1700, 150, 720, 480)
        );
        // On the second output and past its left edge.
        assert_eq!(
            layout.window_geometry((898, 99, 360, 240), 1),
            (1827, 149, 540, 360)
        );
        assert_eq!((layout.scale(0), layout.scale(1)), (2.0, 1.5));
    }

    // PR 237 review: the grab point was chosen against the combined canvas,
    // so it could fall below the shorter output and the move was refused.
    #[test]
    fn a_held_point_is_on_an_output_at_both_ends_of_the_drag() {
        let layout = layout();
        let size = (360.0, 240.0);
        // 720x480 pixels at 100,100 moved to 100,900: the window's lower part
        // ends below the first output, its top 90 logical units stay on it.
        let (from, (to, on)) = ((50.0, 50.0), layout.logical(100, 900));
        assert_eq!((to, on), ((50.0, 450.0), 0));
        let hold = layout
            .hold(from, to, size, Hold::Anywhere, (0, Some(on)))
            .unwrap();
        assert_eq!(
            reported_on(&layout, (from.0 + hold.0, from.1 + hold.1)),
            Some(0)
        );
        assert_eq!(
            reported_on(&layout, (to.0 + hold.0, to.1 + hold.1)),
            Some(0),
            "{hold:?}"
        );
        // Partly above the screen: held lower down.
        let hold = layout
            .hold(from, (50.0, -100.0), size, Hold::Anywhere, (0, Some(0)))
            .unwrap();
        assert!(hold.1 >= 100.0);
        // Nothing of the window would stay on an output.
        for to in [(50.0, 600.0), (2000.0, 0.0)] {
            assert_eq!(layout.hold(from, to, size, Hold::Anywhere, (0, None)), None);
        }
    }

    // PR 237 review: the corner was converted by the output under the grab
    // point. COSMIC puts a dropped window on the output under the pointer and
    // draws it only there, so the pointer has to end on the corner's output.
    #[test]
    fn a_drag_ends_on_the_output_of_the_requested_corner() {
        let layout = layout();
        let (from, size) = ((200.0, 150.0), (360.0, 240.0));
        // Corner at pixel 1700,150 of the first output; most of the window
        // is past that output's right edge.
        let (to, on) = layout.logical(1700, 150);
        assert_eq!((to, on), ((850.0, 75.0), 0));
        let hold = layout
            .hold(from, to, size, Hold::Anywhere, (0, Some(on)))
            .unwrap();
        assert_eq!(
            reported_on(&layout, (to.0 + hold.0, to.1 + hold.1)),
            Some(0),
            "{hold:?}"
        );
        // Without that the widest choice ends on the second output.
        let anywhere = layout
            .hold(from, to, size, Hold::Anywhere, (0, None))
            .unwrap();
        assert_eq!(
            reported_on(&layout, (to.0 + anywhere.0, to.1 + anywhere.1)),
            Some(1)
        );
        // Across to the second output: 300,150 pixels into it.
        let (to, on) = layout.logical(1920 + 300, 150);
        let hold = layout
            .hold(from, to, size, Hold::Anywhere, (0, Some(on)))
            .unwrap();
        assert_eq!(
            reported_on(&layout, (from.0 + hold.0, from.1 + hold.1)),
            Some(0)
        );
        assert_eq!(
            reported_on(&layout, (to.0 + hold.0, to.1 + hold.1)),
            Some(1)
        );
        // A window on the second output that reaches left past its edge is
        // held on the second output, where it is drawn.
        let from = (898.0, 99.0);
        let hold = layout
            .hold(from, (1160.0, 100.0), size, Hold::Anywhere, (1, Some(1)))
            .unwrap();
        assert_eq!(
            reported_on(&layout, (from.0 + hold.0, from.1 + hold.1)),
            Some(1)
        );
    }

    // PR 237 review: each end of a resize drag was converted with the scale
    // of the output under it.
    #[test]
    fn a_resize_holds_the_bottom_right_quarter_where_the_window_is_drawn() {
        let layout = layout();
        // A window at pixel 1300,100 of the first output, 720x480, reaching
        // 50 logical units past its right edge, grown to 900x480.
        let (corner, size) = ((650.0, 50.0), (360.0, 240.0));
        let grow = (900.0 / layout.scale(0) - size.0, 0.0);
        assert_eq!(grow, (90.0, 0.0));
        let hold = layout
            .hold(
                corner,
                (corner.0 + grow.0, corner.1 + grow.1),
                size,
                Hold::BottomRight,
                (0, None),
            )
            .unwrap();
        assert!(hold.0 > size.0 / 2.0 && hold.1 > size.1 / 2.0, "{hold:?}");
        assert!(hold.0 < size.0 && hold.1 < size.1);
        // It starts on the first output and ends on the second, the same
        // logical distance away.
        let start = (corner.0 + hold.0, corner.1 + hold.1);
        assert_eq!(reported_on(&layout, start), Some(0), "{hold:?}");
        assert_eq!(
            reported_on(&layout, (start.0 + grow.0, start.1 + grow.1)),
            Some(1)
        );
        // The corner itself is below the first output: hold higher up.
        let hold = layout
            .hold(
                (50.0, 350.0),
                (50.0, 350.0),
                size,
                Hold::BottomRight,
                (0, None),
            )
            .unwrap();
        assert!(350.0 + hold.1 < 540.0 && hold.1 > 120.0, "{hold:?}");
        // The whole bottom-right quarter is off the window's output.
        for corner in [(50.0, 450.0), (800.0, 50.0)] {
            assert_eq!(
                layout.hold(corner, corner, size, Hold::BottomRight, (0, None)),
                None
            );
        }
    }

    // PR 237 review: the middle of what can be held of a window near the
    // right or bottom edge is inside COSMIC's edge-tiling zone, so the drop
    // tiled the window while a point farther from the edge was free.
    #[test]
    fn a_move_drops_the_window_clear_of_the_tiling_edge_when_it_can() {
        let layout = layout();
        let (from, size) = ((300.0, 67.0), (360.0, 240.0));
        let drop = |to: (f64, f64), on: usize| {
            let hold = layout
                .hold(from, to, size, Hold::Anywhere, (0, Some(on)))
                .unwrap();
            layout.edge_distance((to.0 + hold.0, to.1 + hold.1), on)
        };
        // Pixels 1800,150 and 100,1000 on the first output; 3100,150 and
        // 2220,1850 on the second.
        for (to, on) in [
            ((900.0, 75.0), 0),
            ((50.0, 500.0), 0),
            ((1747.0, 100.0), 1),
            ((1160.0, 1233.0), 1),
        ] {
            assert!(drop(to, on) >= EDGE_TILE, "{to:?}: {}", drop(to, on));
        }
        // With room on every side the window is held in its middle.
        assert_eq!(
            layout.hold(from, (100.0, 100.0), size, Hold::Anywhere, (0, Some(0))),
            Some((179.5, 119.5))
        );
        // 32 units of the window on the output is the least that is placed.
        assert!(drop((928.0, 75.0), 0) >= EDGE_TILE);
        assert!(drop((929.0, 75.0), 0) < EDGE_TILE);
        assert!(drop((50.0, 508.0), 0) >= EDGE_TILE);
        assert!(drop((50.0, 509.0), 0) < EDGE_TILE);
        assert!(drop((1160.0, 1249.0), 1) < EDGE_TILE);
    }

    #[test]
    fn a_layout_needs_an_output_with_a_usable_scale() {
        assert!(Layout::new(Vec::new()).is_err());
        assert!(Layout::single(100, 100, 0.0).is_err());
    }
}
