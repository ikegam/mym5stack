//! Turning the picture on the Tab5's portrait panel, by hand or following
//! the accelerometer.

use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;

/// How far the picture is turned counterclockwise from the panel's native
/// portrait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    Native,
    /// 90°: the picture's top is along the panel's left edge.
    Left,
    Half,
    /// 90° clockwise.
    Right,
}

/// How the Tab5 sits in its keyboard; also used until the accelerometer says
/// otherwise. `Turn::Right` if the picture is upside down there.
pub const KEYBOARD: Turn = Turn::Left;

impl Turn {
    fn sideways(self) -> bool {
        matches!(self, Turn::Left | Turn::Right)
    }

    /// Size of the turned picture on a panel of (native) size `panel`.
    pub fn size(self, panel: Size) -> Size {
        if self.sideways() { Size::new(panel.height, panel.width) } else { panel }
    }

    /// Panel pixel of picture pixel `p`.
    pub fn to_panel(self, p: Point, panel: Size) -> Point {
        let (right, bottom) = (panel.width as i32 - 1, panel.height as i32 - 1);
        match self {
            Turn::Native => p,
            Turn::Left => Point::new(p.y, bottom - p.x),
            Turn::Half => Point::new(right - p.x, bottom - p.y),
            Turn::Right => Point::new(right - p.y, p.x),
        }
    }

    /// Picture pixel of panel pixel `p` (touch).
    pub fn from_panel(self, p: Point, panel: Size) -> Point {
        let (right, bottom) = (panel.width as i32 - 1, panel.height as i32 - 1);
        match self {
            Turn::Native => p,
            Turn::Left => Point::new(bottom - p.y, p.x),
            Turn::Half => Point::new(right - p.x, bottom - p.y),
            Turn::Right => Point::new(p.y, right - p.x),
        }
    }

    /// The panel area holding picture area `r`.
    pub fn area_to_panel(self, r: &Rectangle, panel: Size) -> Rectangle {
        match r.bottom_right() {
            Some(br) => Rectangle::with_corners(self.to_panel(r.top_left, panel), self.to_panel(br, panel)),
            None => Rectangle::zero(),
        }
    }
}

/// Draws on a target of the panel's shape in the turned picture's coordinates.
pub struct Turned<'a, D>(pub &'a mut D, pub Turn);

impl<D: OriginDimensions> OriginDimensions for Turned<'_, D> {
    fn size(&self) -> Size {
        self.1.size(self.0.size())
    }
}

impl<D: DrawTarget + OriginDimensions> DrawTarget for Turned<'_, D> {
    type Color = D::Color;
    type Error = D::Error;

    fn draw_iter<I: IntoIterator<Item = Pixel<D::Color>>>(&mut self, pixels: I) -> Result<(), D::Error> {
        let (area, panel, turn) = (self.bounding_box(), self.0.size(), self.1);
        self.0.draw_iter(
            pixels
                .into_iter()
                .filter(|Pixel(p, _)| area.contains(*p))
                .map(|Pixel(p, c)| Pixel(turn.to_panel(p, panel), c)),
        )
    }

    /// Kept a fill, so that large areas stay fast.
    fn fill_solid(&mut self, area: &Rectangle, color: D::Color) -> Result<(), D::Error> {
        let area = area.intersection(&self.bounding_box());
        let panel = self.0.size();
        self.0.fill_solid(&self.1.area_to_panel(&area, panel), color)
    }
}

// ---------------------------------------------------------------- automatic

/// Accelerometer axes along the panel: +1 or -1 for x pointing left and y
/// up, seen from the front in native portrait. From M5Stack's axis drawing
/// and demo source, not confirmed on hardware. If the picture turns the
/// wrong way when sideways, flip `X_LEFT`; if when upright, flip `Y_UP`.
const X_LEFT: i64 = 1;
const Y_UP: i64 = 1;
/// Reading for 1 g.
const G: i64 = 16384;
/// A new direction must last this long.
const STABLE_MS: u64 = 500;

/// Picks the turn that keeps the picture upright.
pub struct AutoTurn {
    turn: Turn,
    /// Another direction, and since when it has been seen.
    candidate: Option<(Turn, u64)>,
}

impl AutoTurn {
    pub fn new(turn: Turn) -> Self {
        Self { turn, candidate: None }
    }

    pub fn turn(&self) -> Turn {
        self.turn
    }

    /// Holds a turn, e.g. while the keyboard is attached.
    pub fn lock(&mut self, turn: Turn) {
        *self = Self::new(turn);
    }

    /// Takes a reading of the accelerometer, which at rest points up.
    pub fn update(&mut self, [x, y, z]: [i16; 3], now: u64) -> Turn {
        let (x, y, z) = (x as i64 * X_LEFT, y as i64 * Y_UP, z as i64);
        let squared = x * x + y * y + z * z;
        // Shaken: says little about where up is, so it doesn't count at all.
        if squared < G * G / 2 || squared > G * G * 3 / 2 {
            return self.turn;
        }
        match upright(x, y).filter(|&t| t != self.turn) {
            None => self.candidate = None,
            Some(t) => match self.candidate {
                Some((c, since)) if c == t => {
                    if now >= since + STABLE_MS {
                        self.lock(t);
                    }
                }
                _ => self.candidate = Some((t, now)),
            },
        }
        self.turn
    }
}

/// The turn for a clear direction: at least 30° from lying flat and within
/// about 34° of an edge. In between, the picture stays as it is.
fn upright(x: i64, y: i64) -> Option<Turn> {
    let (long, short) = (x.abs().max(y.abs()), x.abs().min(y.abs()));
    if long * 2 < G || short * 3 > long * 2 {
        return None;
    }
    Some(match (x.abs() > y.abs(), x > 0, y > 0) {
        (true, true, _) => Turn::Left,
        (true, false, _) => Turn::Right,
        (false, _, true) => Turn::Native,
        (false, _, false) => Turn::Half,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL: Size = Size::new(720, 1280);
    const ALL: [Turn; 4] = [Turn::Native, Turn::Left, Turn::Half, Turn::Right];

    #[test]
    fn where_the_top_left_corner_goes() {
        let corners = ALL.map(|t| t.to_panel(Point::zero(), PANEL));
        assert_eq!(corners, [(0, 0), (0, 1279), (719, 1279), (719, 0)].map(|(x, y)| Point::new(x, y)));
        // Turned left, the top edge runs up along the panel's left side.
        assert_eq!(Turn::Left.to_panel(Point::new(1279, 0), PANEL), Point::zero());
    }

    #[test]
    fn touch_is_the_reverse_of_drawing() {
        for t in ALL {
            let s = t.size(PANEL);
            for p in [Point::zero(), Point::new(s.width as i32 - 1, s.height as i32 - 1), Point::new(100, 30)] {
                assert_eq!(t.from_panel(t.to_panel(p, PANEL), PANEL), p);
                assert!(Rectangle::new(Point::zero(), PANEL).contains(t.to_panel(p, PANEL)));
            }
        }
    }

    #[test]
    fn areas_keep_their_pixels() {
        let r = Rectangle::new(Point::new(10, 20), Size::new(300, 40));
        for t in ALL {
            let turned = t.area_to_panel(&r, PANEL);
            assert_eq!(turned.size, t.size(Size::new(300, 40)));
            assert!(r.points().all(|p| turned.contains(t.to_panel(p, PANEL))));
            assert_eq!(t.area_to_panel(&Rectangle::zero(), PANEL).size, Size::zero());
        }
    }

    /// A reading at rest, held `tilt` degrees up from flat and turned
    /// `angle` degrees clockwise from native portrait.
    fn held(angle: f64, tilt: f64) -> [i16; 3] {
        let (a, t) = (angle.to_radians(), tilt.to_radians());
        let g = 16384.0;
        [
            (g * t.sin() * a.sin()) as i16 * X_LEFT as i16,
            (g * t.sin() * a.cos()) as i16 * Y_UP as i16,
            (-g * t.cos()) as i16,
        ]
    }

    /// Samples every 100 ms over `ms` from `from`.
    fn hold(a: &mut AutoTurn, reading: [i16; 3], from: u64, ms: u64) -> Turn {
        (from..=from + ms).step_by(100).map(|now| a.update(reading, now)).last().unwrap()
    }

    #[test]
    fn all_four_directions() {
        // Turning the device clockwise turns the picture back.
        for (angle, turn) in [(0.0, Turn::Native), (90.0, Turn::Left), (180.0, Turn::Half), (270.0, Turn::Right)] {
            for start in ALL {
                for tilt in [40.0, 90.0, 130.0] {
                    assert_eq!(hold(&mut AutoTurn::new(start), held(angle, tilt), 0, 500), turn, "{angle} {tilt}");
                }
            }
        }
    }

    #[test]
    fn needs_half_a_second() {
        let mut a = AutoTurn::new(Turn::Left);
        assert_eq!(hold(&mut a, held(0.0, 80.0), 0, 400), Turn::Left);
        hold(&mut a, held(90.0, 80.0), 500, 0);
        assert_eq!(hold(&mut a, held(0.0, 80.0), 600, 400), Turn::Left);
        assert_eq!(hold(&mut a, held(0.0, 80.0), 1100, 0), Turn::Native);
    }

    #[test]
    fn flat_and_diagonal_change_nothing() {
        for start in ALL {
            let mut a = AutoTurn::new(start);
            assert_eq!(hold(&mut a, held(0.0, 0.0), 0, 5000), start);
            assert_eq!(hold(&mut a, held(180.0, 20.0), 5000, 5000), start);
            for angle in [40.0, 45.0, 50.0, 135.0, 225.0, 315.0] {
                assert_eq!(hold(&mut a, held(angle, 90.0), 10_000, 5000), start);
            }
        }
    }

    #[test]
    fn shaking_is_ignored() {
        let mut a = AutoTurn::new(Turn::Left);
        assert_eq!(hold(&mut a, [0, 32767, 0], 0, 5000), Turn::Left);
        assert_eq!(hold(&mut a, [0; 3], 5000, 5000), Turn::Left);
        // A jolt doesn't restart the half second.
        hold(&mut a, held(0.0, 80.0), 10_000, 200);
        a.update([0, 32767, 0], 10_300);
        assert_eq!(hold(&mut a, held(0.0, 80.0), 10_400, 100), Turn::Native);
    }
}
