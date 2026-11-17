//! Maps between screenshot pixels (what Claude sees and clicks) and
//! physical screen pixels.
//!
//! Screenshots are scaled down so the long edge is at most 1568 px and the
//! image at most about 1.15 megapixels. That fits every model's image
//! limits and matches the resolutions computer use is most accurate at.

use crate::action::Point;

pub const MAX_LONG_EDGE: f64 = 1568.0;
pub const MAX_PIXELS: f64 = 1_150_000.0;

/// Size an image of `width` × `height` is scaled to (never enlarged).
pub fn fit(width: u32, height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = 1f64.min(MAX_LONG_EDGE / w.max(h)).min((MAX_PIXELS / (w * h)).sqrt());
    (((w * scale).round() as u32).max(1), ((h * scale).round() as u32).max(1))
}

/// One display: where it sits on the virtual desktop and how screenshots of
/// it are scaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    /// Top-left corner of the display on the virtual desktop.
    pub origin: (i32, i32),
    /// Physical size in pixels.
    pub physical: (u32, u32),
    /// Size of the screenshots sent to Claude.
    pub shot: (u32, u32),
}

impl Geometry {
    pub fn new(origin: (i32, i32), physical: (u32, u32)) -> Self {
        Self { origin, physical, shot: fit(physical.0, physical.1) }
    }

    fn scale(&self) -> (f64, f64) {
        (
            f64::from(self.physical.0) / f64::from(self.shot.0),
            f64::from(self.physical.1) / f64::from(self.shot.1),
        )
    }

    /// Absolute virtual-desktop position for a screenshot point.
    pub fn to_physical(&self, (x, y): Point) -> Result<(i32, i32), String> {
        if x < 0 || y < 0 || x >= i64::from(self.shot.0) || y >= i64::from(self.shot.1) {
            return Err(format!(
                "({x}, {y}) is outside the screenshot, which is {} × {} pixels",
                self.shot.0, self.shot.1
            ));
        }
        let (sx, sy) = self.scale();
        let px = ((x as f64 + 0.5) * sx).floor() as i32;
        let py = ((y as f64 + 0.5) * sy).floor() as i32;
        Ok((
            self.origin.0 + px.min(self.physical.0 as i32 - 1),
            self.origin.1 + py.min(self.physical.1 as i32 - 1),
        ))
    }

    /// Screenshot point for an absolute virtual-desktop position, or `None`
    /// when it is on another display.
    pub fn to_shot(&self, (px, py): (i32, i32)) -> Option<Point> {
        let (rx, ry) = (px - self.origin.0, py - self.origin.1);
        if rx < 0 || ry < 0 || rx >= self.physical.0 as i32 || ry >= self.physical.1 as i32 {
            return None;
        }
        let (sx, sy) = self.scale();
        Some(((f64::from(rx) / sx).floor() as i64, (f64::from(ry) / sy).floor() as i64))
    }

    /// Physical rectangle `(x, y, width, height)` within the display for a
    /// screenshot region, clamped to the display.
    pub fn region_to_physical(
        &self,
        [x0, y0, x1, y1]: [i64; 4],
    ) -> Result<(u32, u32, u32, u32), String> {
        let clamp_x = |v: i64| v.clamp(0, i64::from(self.shot.0));
        let clamp_y = |v: i64| v.clamp(0, i64::from(self.shot.1));
        let (x0, y0, x1, y1) = (clamp_x(x0), clamp_y(y0), clamp_x(x1), clamp_y(y1));
        if x1 <= x0 || y1 <= y0 {
            return Err("the region is outside the screenshot".to_owned());
        }
        let (sx, sy) = self.scale();
        let left = (x0 as f64 * sx).floor() as u32;
        let top = (y0 as f64 * sy).floor() as u32;
        let right = ((x1 as f64 * sx).ceil() as u32).min(self.physical.0);
        let bottom = ((y1 as f64 * sy).ceil() as u32).min(self.physical.1);
        Ok((left, top, (right - left).max(1), (bottom - top).max(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_common_resolutions_within_limits() {
        for (w, h) in [
            (1920, 1080),
            (2560, 1440),
            (3840, 2160),
            (1366, 768),
            (1280, 720),
            (3440, 1440),
            (800, 600),
        ] {
            let (sw, sh) = fit(w, h);
            assert!(f64::from(sw.max(sh)) <= MAX_LONG_EDGE, "{w}x{h} -> {sw}x{sh}");
            assert!(f64::from(sw) * f64::from(sh) <= MAX_PIXELS * 1.001, "{w}x{h} -> {sw}x{sh}");
            let ratio = f64::from(w) / f64::from(h) - f64::from(sw) / f64::from(sh);
            assert!(ratio.abs() < 0.01, "aspect ratio changed for {w}x{h}");
        }
        assert_eq!(fit(1280, 720), (1280, 720), "small screens are not scaled");
        assert_eq!(fit(1920, 1080), (1430, 804));
    }

    #[test]
    fn maps_points_both_ways() {
        let geometry = Geometry::new((0, 0), (2560, 1440));
        let (sw, sh) = geometry.shot;
        assert_eq!(geometry.to_physical((0, 0)), Ok((0, 0)));
        let (px, py) =
            geometry.to_physical((i64::from(sw) - 1, i64::from(sh) - 1)).expect("corner");
        assert!(px <= 2559 && py <= 1439 && px > 2550 && py > 1430);
        let center = geometry.to_physical((i64::from(sw) / 2, i64::from(sh) / 2)).expect("center");
        assert!((center.0 - 1280).abs() <= 2 && (center.1 - 720).abs() <= 2, "{center:?}");
        assert_eq!(geometry.to_shot(center), Some((i64::from(sw) / 2, i64::from(sh) / 2)));
        assert!(geometry.to_physical((i64::from(sw), 0)).is_err());
        assert!(geometry.to_physical((-1, 0)).is_err());
    }

    #[test]
    fn offsets_by_the_display_origin() {
        let geometry = Geometry::new((-1920, 0), (1920, 1080));
        assert_eq!(geometry.to_physical((0, 0)), Ok((-1920, 0)));
        assert_eq!(geometry.to_shot((-1920, 0)), Some((0, 0)));
        assert_eq!(geometry.to_shot((10, 10)), None, "point on another display");
    }

    #[test]
    fn regions_map_to_physical_rectangles() {
        let geometry = Geometry::new((0, 0), (2560, 1440));
        let (x, y, w, h) = geometry.region_to_physical([0, 0, 100, 50]).expect("region");
        assert_eq!((x, y), (0, 0));
        assert!(w >= 179 && h >= 89, "{w}x{h}");
        let (_, _, w, h) = geometry.region_to_physical([0, 0, 99_999, 99_999]).expect("clamped");
        assert_eq!((w, h), (2560, 1440));
        assert!(geometry.region_to_physical([5000, 5000, 6000, 6000]).is_err());
    }
}
