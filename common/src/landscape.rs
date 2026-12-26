//! The Tab5's portrait panel used sideways.

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;

/// Which way the picture is turned on the panel. true: 90° counterclockwise,
/// its top along the panel's left edge, as the Tab5 sits in its keyboard;
/// false: clockwise. Flip it if the picture comes out upside down.
pub const TURN_LEFT: bool = true;

/// Panel pixel of landscape pixel `p`; `panel` is the portrait size.
pub fn to_panel(p: Point, panel: Size) -> Point {
    if TURN_LEFT {
        Point::new(p.y, panel.height as i32 - 1 - p.x)
    } else {
        Point::new(panel.width as i32 - 1 - p.y, p.x)
    }
}

/// Landscape pixel of panel pixel `p` (touch).
pub fn from_panel(p: Point, panel: Size) -> Point {
    if TURN_LEFT {
        Point::new(panel.height as i32 - 1 - p.y, p.x)
    } else {
        Point::new(p.y, panel.width as i32 - 1 - p.x)
    }
}

/// The panel area holding landscape area `r`.
pub fn area_to_panel(r: &Rectangle, panel: Size) -> Rectangle {
    match r.bottom_right() {
        Some(br) => Rectangle::with_corners(to_panel(r.top_left, panel), to_panel(br, panel)),
        None => Rectangle::zero(),
    }
}

/// Draws on a portrait target in landscape coordinates.
pub struct Landscape<'a, D>(pub &'a mut D);

impl<D: OriginDimensions> OriginDimensions for Landscape<'_, D> {
    fn size(&self) -> Size {
        let s = self.0.size();
        Size::new(s.height, s.width)
    }
}

impl<D: DrawTarget + OriginDimensions> DrawTarget for Landscape<'_, D> {
    type Color = D::Color;
    type Error = D::Error;

    fn draw_iter<I: IntoIterator<Item = Pixel<D::Color>>>(&mut self, pixels: I) -> Result<(), D::Error> {
        let (area, panel) = (self.bounding_box(), self.0.size());
        self.0.draw_iter(
            pixels.into_iter().filter(|Pixel(p, _)| area.contains(*p)).map(|Pixel(p, c)| Pixel(to_panel(p, panel), c)),
        )
    }

    /// Kept a fill, so that large areas stay fast.
    fn fill_solid(&mut self, area: &Rectangle, color: D::Color) -> Result<(), D::Error> {
        let area = area.intersection(&self.bounding_box());
        let panel = self.0.size();
        self.0.fill_solid(&area_to_panel(&area, panel), color)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL: Size = Size::new(720, 1280);

    #[test]
    fn corners_turn_counterclockwise() {
        // Top left goes to the bottom left, top right to the top left.
        let want = if TURN_LEFT { [(0, 1279), (0, 0)] } else { [(719, 0), (719, 1279)] };
        for (p, (x, y)) in [Point::zero(), Point::new(1279, 0)].into_iter().zip(want) {
            assert_eq!(to_panel(p, PANEL), Point::new(x, y));
        }
    }

    #[test]
    fn touch_is_the_reverse_of_drawing() {
        for p in [Point::zero(), Point::new(1279, 719), Point::new(100, 30)] {
            assert_eq!(from_panel(to_panel(p, PANEL), PANEL), p);
        }
    }

    #[test]
    fn areas_keep_their_pixels() {
        let r = Rectangle::new(Point::new(10, 20), Size::new(300, 40));
        let turned = area_to_panel(&r, PANEL);
        assert_eq!(turned.size, Size::new(40, 300));
        assert!(r.points().all(|p| turned.contains(to_panel(p, PANEL))));
        assert_eq!(area_to_panel(&Rectangle::zero(), PANEL).size, Size::zero());
    }
}
