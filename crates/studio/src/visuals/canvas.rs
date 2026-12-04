//! Cell-native raster canvas: half-blocks, sextants, Braille, and pixel grids.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
/// Which glyphs a canvas becomes: the drawing is the same in points, the
/// rasterisation follows the terminal's tier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Raster {
    /// 1×2 points per cell, `▀▄█`: filled areas, everywhere.
    HalfBlocks,
    /// 2×1 points per cell, `▌▐█`: finer timing in a single-lane roll.
    HorizontalHalfBlocks,
    /// 2×3 points per cell, the Unicode sextants: filled areas, finer.
    Sextants,
    /// 2×4 dots per cell, Braille: lines and dots, everywhere.
    Braille,
    /// Real pixels, this many per cell, shipped as an image.
    Pixels { cell_width: u16, cell_height: u16 },
}

impl Raster {
    /// This raster, coarsened if drawing `area` with it would cost more
    /// points than a frame can afford.
    ///
    /// On the pixel raster a point is one screen pixel, so a painter over
    /// the editor of a large window is several million points. Every frame
    /// rasterises them, converts them to RGBA, compresses them and writes
    /// them to the terminal. Past the budget the raster coarsens and the
    /// terminal scales the picture into the cells it named. The picture is
    /// a little softer, and the frame arrives in time. The budget is the
    /// one the renderer measured, so a terminal that keeps up keeps the
    /// fine raster. Glyph rasters are already coarse and come back
    /// unchanged.
    pub(super) fn within_budget(self, area: Rect) -> Self {
        let budget = crate::graphics::canvas_budget();
        let Self::Pixels {
            cell_width,
            cell_height,
        } = self
        else {
            return self;
        };
        let points = u64::from(area.width)
            * u64::from(cell_width)
            * u64::from(area.height)
            * u64::from(cell_height);
        if points <= budget {
            return self;
        }
        let scale = (budget as f64 / points as f64).sqrt();
        let shrink = |side: u16| ((f64::from(side) * scale) as u16).max(1);
        Self::Pixels {
            cell_width: shrink(cell_width),
            cell_height: shrink(cell_height),
        }
    }

    pub fn points_per_cell(self) -> (usize, usize) {
        match self {
            Self::HalfBlocks => (1, 2),
            Self::HorizontalHalfBlocks => (2, 1),
            Self::Sextants => (2, 3),
            Self::Braille => (2, 4),
            Self::Pixels {
                cell_width,
                cell_height,
            } => (
                usize::from(cell_width.max(1)),
                usize::from(cell_height.max(1)),
            ),
        }
    }
}

/// A canvas of points over an area of cells. Painters draw in points -
/// `width()` × `height()` of them - and never learn what a point is; the
/// tier chose that when the canvas was made. A filled canvas keeps every
/// point's colour; the glyph rasters reduce a cell to what they can show.
pub struct Canvas {
    area: Rect,
    raster: Raster,
    columns: usize,
    rows: usize,
    /// One entry per point, row-major.
    points: Vec<Option<Color>>,
}

/// The half-block canvas by its old name, for painters that fill areas.
pub type BlockGrid = Canvas;
/// The Braille canvas by its old name, for painters that draw lines.
pub type BrailleGrid = Canvas;

/// Braille dot bit for a point inside a cell: column 0 or 1, row 0..4.
pub(crate) const BRAILLE_BITS: [[u8; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];

/// Ordered thresholds for the eight dots of a Braille cell, eighths. A dot
/// lights when the level it stands for passes its own threshold, so the
/// dot count follows the level and two neighbouring cells at the same level
/// do not light identically: shading, out of glyphs that have none of their
/// own. Shared, so two Braille pictures on one screen dither alike.
pub(crate) const BRAILLE_DITHER: [[u8; 2]; 4] = [[0, 4], [6, 2], [1, 5], [7, 3]];

/// Whether the dot at `(dx, dy)` of a Braille cell lights for `level`,
/// 0 through 1.
pub(crate) fn braille_dot(level: f32, dx: usize, dy: usize) -> bool {
    level * 8.0 > f32::from(BRAILLE_DITHER[dy][dx]) + 0.5
}

impl Canvas {
    /// A canvas for filled shapes - bars, discs - at the current tier.
    pub fn bars(area: Rect) -> Self {
        let raster = match crate::graphics::tier() {
            crate::graphics::Tier::Cells => Raster::HalfBlocks,
            crate::graphics::Tier::Fine => Raster::Sextants,
            crate::graphics::Tier::Pixels => pixel_raster().unwrap_or(Raster::Sextants),
        };
        Self::with_raster(area, raster.within_budget(area))
    }

    /// A canvas for lines and dots at the current tier: Braille's 2x4 dots
    /// on both glyph tiers, an image on Pixels. Quadrant blocks give only
    /// two vertical levels per row, which turns a one-row scope into a
    /// toothed bar; Braille gives four. The glyph tiers differ in their
    /// bars.
    pub fn lines(area: Rect) -> Self {
        let raster = match crate::graphics::tier() {
            crate::graphics::Tier::Cells | crate::graphics::Tier::Fine => Raster::Braille,
            crate::graphics::Tier::Pixels => pixel_raster().unwrap_or(Raster::Braille),
        };
        Self::with_raster(area, raster.within_budget(area))
    }

    /// The bars canvas. `BlockGrid::new` and `BrailleGrid::new` both resolve
    /// here, so line painters call [`Canvas::lines`].
    pub fn new(area: Rect) -> Self {
        Self::bars(area)
    }

    /// A canvas on exactly the raster asked for. [`Canvas::bars`] and
    /// [`Canvas::lines`] bound theirs first; a caller that names its own
    /// raster - the minimap, whose whole geometry is one point per screen
    /// pixel - gets what it named.
    pub fn with_raster(area: Rect, raster: Raster) -> Self {
        let (across, down) = raster.points_per_cell();
        let columns = usize::from(area.width) * across;
        let rows = usize::from(area.height) * down;
        Self {
            area,
            raster,
            columns,
            rows,
            points: vec![None; columns * rows],
        }
    }

    pub fn raster(&self) -> Raster {
        self.raster
    }

    pub fn width(&self) -> usize {
        self.columns
    }

    pub fn height(&self) -> usize {
        self.rows
    }

    pub fn set(&mut self, x: usize, y: usize, color: Color) {
        if x >= self.columns || y >= self.rows {
            return;
        }
        self.points[y * self.columns + x] = Some(color);
    }

    pub fn get(&self, x: usize, y: usize) -> Option<Color> {
        if x >= self.columns || y >= self.rows {
            return None;
        }
        self.points[y * self.columns + x]
    }

    /// Fill an inclusive vertical span in one column.
    pub fn column(&mut self, x: usize, from: usize, to: usize, color: Color) {
        for y in from.min(to)..=from.max(to) {
            self.set(x, y, color);
        }
    }

    /// A straight line between two points, so a waveform or a spiral has no
    /// gaps where it moves faster than one point per column.
    pub fn line(&mut self, from: (isize, isize), to: (isize, isize), color: Color) {
        bresenham(from, to, |x, y| self.set(x, y, color));
    }

    /// A filled disc, for a note on the pitch wheel or a marker.
    pub fn disc(&mut self, centre: (isize, isize), radius: isize, color: Color) {
        let radius = radius.max(0);
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx * dx + dy * dy <= radius * radius {
                    let (x, y) = (centre.0 + dx, centre.1 + dy);
                    if x >= 0 && y >= 0 {
                        self.set(x as usize, y as usize, color);
                    }
                }
            }
        }
    }

    /// Write the canvas into a Ratatui buffer over `background`. Cells with
    /// nothing drawn are left untouched so text drawn beforehand survives.
    /// A pixel canvas leaves the cells alone and hands its image to the
    /// frame instead.
    pub fn paint(self, buffer: &mut Buffer, background: Color) {
        match self.raster {
            Raster::HalfBlocks => self.paint_half_blocks(buffer, background),
            Raster::HorizontalHalfBlocks => self.paint_horizontal_half_blocks(buffer, background),
            Raster::Sextants => self.paint_sextants(buffer, background),
            Raster::Braille => self.paint_braille(buffer, background),
            Raster::Pixels { .. } => self.paint_pixels(),
        }
    }

    fn paint_half_blocks(self, buffer: &mut Buffer, background: Color) {
        let width = self.columns;
        for row in 0..usize::from(self.area.height) {
            for column in 0..width {
                let top = self.points[row * 2 * width + column];
                let bottom = self.points[(row * 2 + 1) * width + column];
                let (symbol, style) = match (top, bottom) {
                    (None, None) => continue,
                    (Some(top), Some(bottom)) if top == bottom => ("█", Style::default().fg(top)),
                    (Some(top), Some(bottom)) => ("▀", Style::default().fg(top).bg(bottom)),
                    (Some(top), None) => ("▀", Style::default().fg(top).bg(background)),
                    (None, Some(bottom)) => ("▄", Style::default().fg(bottom).bg(background)),
                };
                let position = (self.area.x + column as u16, self.area.y + row as u16);
                if let Some(cell) = buffer.cell_mut(position) {
                    cell.set_symbol(symbol).set_style(style);
                }
            }
        }
    }

    fn paint_horizontal_half_blocks(self, buffer: &mut Buffer, background: Color) {
        for row in 0..usize::from(self.area.height) {
            for column in 0..usize::from(self.area.width) {
                let index = row * self.columns + column * 2;
                let (symbol, foreground, back) = match (self.points[index], self.points[index + 1])
                {
                    (None, None) => continue,
                    (Some(left), Some(right)) if left == right => ("█", left, background),
                    (Some(left), Some(right)) => ("▌", left, right),
                    (Some(left), None) => ("▌", left, background),
                    (None, Some(right)) => ("▐", right, background),
                };
                if let Some(cell) =
                    buffer.cell_mut((self.area.x + column as u16, self.area.y + row as u16))
                {
                    cell.set_symbol(symbol)
                        .set_style(Style::default().fg(foreground).bg(back));
                }
            }
        }
    }

    fn paint_sextants(self, buffer: &mut Buffer, background: Color) {
        let width = self.columns;
        for row in 0..usize::from(self.area.height) {
            for cell_x in 0..usize::from(self.area.width) {
                let mut bits = 0u8;
                let mut colors: Vec<(Color, usize)> = Vec::new();
                for dy in 0..3 {
                    for dx in 0..2 {
                        let point = self.points[(row * 3 + dy) * width + cell_x * 2 + dx];
                        if let Some(color) = point {
                            bits |= 1 << (dy * 2 + dx);
                            match colors.iter_mut().find(|(c, _)| *c == color) {
                                Some(entry) => entry.1 += 1,
                                None => colors.push((color, 1)),
                            }
                        }
                    }
                }
                if bits == 0 {
                    continue;
                }
                let color = colors
                    .iter()
                    .max_by_key(|(_, count)| *count)
                    .map(|(color, _)| *color)
                    .unwrap_or(background);
                let position = (self.area.x + cell_x as u16, self.area.y + row as u16);
                if let Some(cell) = buffer.cell_mut(position) {
                    cell.set_char(sextant(bits))
                        .set_style(Style::default().fg(color).bg(background));
                }
            }
        }
    }

    #[allow(clippy::needless_range_loop)]
    fn paint_braille(self, buffer: &mut Buffer, background: Color) {
        let width = self.columns;
        for row in 0..usize::from(self.area.height) {
            for cell_x in 0..usize::from(self.area.width) {
                let mut bits = 0u8;
                let mut color = None;
                for dy in 0..4 {
                    for dx in 0..2 {
                        if let Some(point) = self.points[(row * 4 + dy) * width + cell_x * 2 + dx] {
                            bits |= BRAILLE_BITS[dx][dy];
                            color = Some(point);
                        }
                    }
                }
                if bits == 0 {
                    continue;
                }
                let position = (self.area.x + cell_x as u16, self.area.y + row as u16);
                let symbol = char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ');
                if let Some(cell) = buffer.cell_mut(position) {
                    cell.set_char(symbol)
                        .set_style(Style::default().fg(color.unwrap_or(background)));
                }
            }
        }
    }

    fn paint_pixels(self) {
        let mut rgba = Vec::with_capacity(self.points.len() * 4);
        for point in &self.points {
            match point {
                Some(color) => {
                    let (r, g, b) = crate::graphics::rgb(*color);
                    rgba.extend_from_slice(&[r, g, b, 255]);
                }
                None => rgba.extend_from_slice(&[0, 0, 0, 0]),
            }
        }
        // The picture names the cells it covers rather than trusting its
        // own size to land right. At one point a screen pixel the two are
        // the same thing; when the raster has been coarsened to keep the
        // frame affordable, or when the terminal misreports how big a cell
        // is, this is what still puts the picture exactly where the widget
        // is instead of a fraction of the way across it.
        crate::graphics::push_image(crate::graphics::PixelImage {
            cells: Some((self.area.width, self.area.height)),
            ..crate::graphics::PixelImage::inline(
                self.area,
                self.columns as u32,
                self.rows as u32,
                rgba,
            )
        });
    }
}

/// The pixel raster for this terminal, when its cell size is known.
pub(super) fn pixel_raster() -> Option<Raster> {
    crate::graphics::cell_pixels().map(|(cell_width, cell_height)| Raster::Pixels {
        cell_width,
        cell_height,
    })
}

/// The sextant glyph for six point bits (column 0/1 × row 0..3, bit
/// `row * 2 + column`). The Unicode block leaves out the four patterns that
/// already exist as space, `▌`, `▐` and `█`.
pub fn sextant(bits: u8) -> char {
    match bits {
        0 => ' ',
        0b010101 => '▌',
        0b101010 => '▐',
        0b111111 => '█',
        n => {
            let mut index = u32::from(n) - 1;
            if n > 0b010101 {
                index -= 1;
            }
            if n > 0b101010 {
                index -= 1;
            }
            char::from_u32(0x1FB00 + index).unwrap_or('█')
        }
    }
}

pub(super) fn bresenham(
    from: (isize, isize),
    to: (isize, isize),
    mut plot: impl FnMut(usize, usize),
) {
    let (mut x, mut y) = from;
    let (target_x, target_y) = to;
    let step_x = (target_x - x).signum();
    let step_y = (target_y - y).signum();
    let span_x = (target_x - x).abs();
    let span_y = -(target_y - y).abs();
    let mut error = span_x + span_y;
    loop {
        if x >= 0 && y >= 0 {
            plot(x as usize, y as usize);
        }
        if x == target_x && y == target_y {
            break;
        }
        let doubled = error * 2;
        if doubled >= span_y {
            error += span_y;
            x += step_x;
        }
        if doubled <= span_x {
            error += span_x;
            y += step_y;
        }
    }
}
