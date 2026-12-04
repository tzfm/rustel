//! Audio-reactive and video visual widgets: scope, fscope, spectrum, spectrogram, and video.

use std::collections::VecDeque;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::Widget;

use rustel_runtime::ui_analysis::UI_SPECTRUM_BINS;
#[cfg(feature = "video")]
use rustel_runtime::ui_events::UiScheduledEvent;
#[cfg(feature = "video")]
use rustel_runtime::video::VideoThumbnails;

use super::canvas::{BRAILLE_BITS, Canvas, Raster, braille_dot};
use super::roll::{VisualRequest, note, widget_color, widget_color_override};
use super::{
    AnalyserBands, SPECTROGRAM_BANDS, Theme, hsv, luminance, mix, spectrum_level, true_rgb, wash,
};
#[cfg(feature = "video")]
use super::{HeldFrame, VideoEntry, clip_position};
/// The oscilloscope: the post-mix waveform as a single Braille line.
/// `scope` and `tscope` are one widget, as on strudel.cc: the trace is
/// aligned (`align`, on by default) to the first falling crossing of
/// `-trigger`, so a steady tone stands still instead of sliding across the
/// pane; `align: 0` shows the buffer as it came. `pos` places the centre
/// line, `scale` the amplitude.
pub(super) struct Scope<'a, 'b> {
    request: &'a VisualRequest<'b>,
    align: bool,
    trigger: f32,
    scale: f32,
    /// Fill the rows whatever the level: the window's peak is brought up
    /// to the edge, up to [`FIT_MOST`].
    fit: bool,
    /// Amplitude in decibels rather than straight: a quiet tail is
    /// visible without a loud passage leaving the pane.
    log: bool,
    pos: f32,
    color: Option<Color>,
}

impl<'a, 'b> Scope<'a, 'b> {
    pub(super) fn new(request: &'a VisualRequest<'b>) -> Self {
        let options = request.options;
        // Strudel's default of 0.25 leaves a terminal-sized scope a couple
        // of rows tall, so a score that names no scale gets the trace
        // brought up to the pane instead; naming one turns that off, and
        // `fit` says either outright.
        let scale = options.number("scale");
        Self {
            request,
            align: options.flag("align").unwrap_or(true),
            trigger: options.number("trigger").unwrap_or(0.0).clamp(-1.0, 1.0) as f32,
            scale: scale.unwrap_or(1.0).clamp(0.01, 8.0) as f32,
            fit: options.flag("fit").unwrap_or(scale.is_none()),
            log: options.flag("log").or(options.flag("db")).unwrap_or(false),
            pos: options.number("pos").unwrap_or(0.5).clamp(0.0, 1.0) as f32,
            color: options.color("color"),
        }
    }
}

impl Widget for Scope<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let theme = self.request.theme;
        let Some(audio) = self.request.state.audio_for(self.request.slot) else {
            note(self.request, buffer, area, "waiting for audio");
            return;
        };
        let samples = &audio.scope;
        let start = if self.align {
            falling_crossing(samples, self.trigger)
        } else {
            0
        };
        let window = &samples[start..];
        let scale = if self.fit {
            fit_scale(window)
        } else {
            self.scale
        };
        render_trace(
            window,
            samples.len(),
            scale,
            self.pos,
            self.log,
            widget_color(self.request, self.color),
            theme,
            area,
            buffer,
        );
    }
}

/// Frequency-domain oscilloscope (`fscope` / `_fscope`), matching strudel.cc's
/// `drawFrequencyScope`: vertical magnitude bars across frequency bins anchored
/// at `pos` with symmetry controlled by `lean` (`0.5` symmetric, `1` upward,
/// `0` downward).
pub(super) struct Fscope<'a, 'b> {
    request: &'a VisualRequest<'b>,
    scale: f32,
    pos: f32,
    lean: f32,
    min_db: f32,
    max_db: f32,
    color: Option<Color>,
}

impl<'a, 'b> Fscope<'a, 'b> {
    pub(super) fn new(request: &'a VisualRequest<'b>) -> Self {
        let options = request.options;
        let min_db = options.number("min").unwrap_or(-100.0).clamp(-180.0, -1.0) as f32;
        let max_db = options
            .number("max")
            .unwrap_or(0.0)
            .clamp(f64::from(min_db) + 1.0, 24.0) as f32;
        Self {
            request,
            // Default to filling inline rows cleanly, while honoring explicit `scale`.
            scale: options.number("scale").unwrap_or(1.0).clamp(0.01, 4.0) as f32,
            pos: options.number("pos").unwrap_or(0.5).clamp(0.0, 1.0) as f32,
            lean: options.number("lean").unwrap_or(0.5).clamp(0.0, 1.0) as f32,
            min_db,
            max_db,
            color: options.color("color"),
        }
    }
}

impl Widget for Fscope<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let theme = self.request.theme;
        let Some(audio) = self.request.state.audio_for(self.request.slot) else {
            note(self.request, buffer, area, "waiting for audio");
            return;
        };
        let bins = &audio.spectrum;
        let mut grid = Canvas::bars(area);
        let (width, height) = (grid.width(), grid.height());
        if width == 0 || height == 0 || bins.is_empty() {
            return;
        }
        let color = widget_color(self.request, self.color);
        let baseline = ((self.pos * (height - 1) as f32).round() as usize).min(height - 1);
        for x in (0..width).step_by(3) {
            grid.set(x, baseline, theme.rule);
        }
        let span = (self.max_db - self.min_db).max(1.0);
        for x in 0..width {
            let start = x * bins.len() / width;
            let end = ((x + 1) * bins.len() / width)
                .max(start + 1)
                .min(bins.len());
            let db = bins[start..end]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);
            let normalized = ((db - self.min_db) / span).clamp(0.0, 1.0);
            let v = (normalized * self.scale).clamp(0.0, 1.0);
            if v <= 0.004 {
                continue;
            }
            let bar_h = v * (height - 1) as f32;
            let top = ((self.pos - v * self.lean) * (height - 1) as f32)
                .round()
                .clamp(0.0, (height - 1) as f32) as usize;
            let bottom = ((top as f32 + bar_h).round() as usize).min(height - 1);
            for y in top..=bottom {
                grid.set(x, y, color);
            }
        }
        grid.paint(buffer, theme.background);
    }
}

/// The most a fitted trace is brought up by: past this a room's hiss
/// fills the pane and reads as music.
pub(super) const FIT_MOST: f32 = 12.0;
/// A fitted trace stops just short of the edge, so its peaks are seen to
/// be peaks rather than a line along the top.
pub(super) const FIT_HEADROOM: f32 = 0.92;
/// Quieter than this the window is silence, and silence is drawn flat
/// rather than magnified into a picture of the noise floor.
const FIT_FLOOR: f32 = 0.002;
/// The dynamic range a logarithmic trace spans: at -60 dB the trace is on
/// the centre line, at full scale it reaches the edge.
const LOG_FLOOR_DB: f32 = -60.0;

/// The gain that brings a window's peak up to the pane, within reason.
pub(super) fn fit_scale(window: &[f32]) -> f32 {
    let peak = window
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    if peak > FIT_FLOOR {
        (FIT_HEADROOM / peak).min(FIT_MOST)
    } else {
        1.0
    }
}

/// An amplitude in decibels, as a fraction of the pane: full scale at the
/// edge, [`LOG_FLOOR_DB`] and quieter on the centre line, the sign kept so
/// the wave still reads as a wave.
pub(super) fn decibel_amplitude(sample: f32) -> f32 {
    let magnitude = sample.abs().min(1.0);
    if magnitude <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * magnitude.log10();
    let fraction = 1.0 - (db / LOG_FLOOR_DB).clamp(0.0, 1.0);
    fraction.copysign(sample)
}

/// One waveform as a Braille polyline across `area`, with a dotted centre
/// line at `pos`. `span` samples fill the width, so a trace that starts
/// late (aligned to a trigger) keeps its time scale and ends before the
/// right edge rather than stretching, as on strudel.cc. Shared by the
/// inline scope and the footer's master scope.
#[allow(clippy::too_many_arguments)]
fn render_trace(
    samples: &[f32],
    span: usize,
    scale: f32,
    pos: f32,
    log: bool,
    color: Color,
    theme: &Theme,
    area: Rect,
    buffer: &mut Buffer,
) {
    let mut grid = Canvas::lines(area);
    let (width, height) = (grid.width(), grid.height());
    if width < 2 || height < 2 {
        return;
    }
    let centre = (pos * (height - 1) as f32).round() as usize;
    for x in (0..width).step_by(4) {
        grid.set(x, centre, theme.grid);
    }
    if samples.len() >= 2 {
        let to_y = |sample: f32| {
            let scaled = if log {
                decibel_amplitude(sample * scale)
            } else {
                (sample * scale).clamp(-1.0, 1.0)
            };
            let half = (height - 1) as f32 / 2.0;
            (centre as f32 - scaled * half)
                .round()
                .clamp(0.0, (height - 1) as f32) as isize
        };
        let span = span.max(2);
        let mut previous: Option<(isize, isize)> = None;
        for x in 0..width {
            let index = x * (span - 1) / (width - 1).max(1);
            if index >= samples.len() {
                break;
            }
            let point = (x as isize, to_y(samples[index]));
            match previous {
                Some(from) => grid.line(from, point, color),
                None => grid.set(x, point.1.max(0) as usize, color),
            }
            previous = Some(point);
        }
    }
    grid.paint(buffer, theme.background);
}

/// The footer's master scope: the mix leaving the machine, as a small trace
/// beside the level meter.
pub struct MasterScope<'a> {
    pub audio: Option<&'a rustel_runtime::ui_analysis::UiAudioAnalysisFrame>,
    pub theme: &'a Theme,
    pub playing: bool,
}

impl Widget for MasterScope<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let samples = match self.audio {
            Some(audio) if self.playing => audio.scope.as_slice(),
            _ => &[],
        };
        // A few periods from a rising zero crossing, scaled so the trace
        // fills its rows whatever the level: a scope that reads as a
        // waveform, not as a flat dotted line under a quiet mix.
        let start = rising_zero_crossing(samples);
        let span = (samples.len() / 4)
            .clamp(64, 768)
            .min(samples.len().saturating_sub(start));
        let window = &samples[start..start + span];
        render_trace(
            window,
            window.len(),
            fit_scale(window),
            0.5,
            false,
            self.theme.accent,
            self.theme,
            area,
            buffer,
        );
    }
}

/// strudel.cc's scope trigger: the first sample at or under `-trigger`
/// whose predecessor was above it - a falling crossing - within the first
/// half of the buffer, so at least half a window is always drawn.
pub(super) fn falling_crossing(samples: &[f32], trigger: f32) -> usize {
    let limit = samples.len() / 2;
    for index in 1..limit {
        if samples[index - 1] > -trigger && samples[index] <= -trigger {
            return index;
        }
    }
    0
}

/// First rising zero crossing in the first half of the buffer, so a triggered
/// trace starts at the same phase every frame.
pub(crate) fn rising_zero_crossing(samples: &[f32]) -> usize {
    let limit = samples.len() / 2;
    for index in 1..limit {
        if samples[index - 1] <= 0.0 && samples[index] > 0.0 {
            return index;
        }
    }
    0
}

/// A spectrogram's shape, shared by the two the studio draws: time across
/// with the newest frame at the right edge and older ones scrolling away
/// to the left, frequency up the rows, low at the bottom, log-spaced.
///
/// A row pools every band that falls in it and keeps the loudest, so a
/// narrow harmonic never falls between two rows and never disappears
/// because the pane is a cell narrower than it was.
pub(crate) struct SpectrogramGrid<'a> {
    columns: &'a VecDeque<[f32; SPECTROGRAM_BANDS]>,
    width: usize,
    height: usize,
    /// Point columns one frame occupies: a wider column is a slower scroll.
    speed: usize,
    min_db: f32,
    max_db: f32,
}

/// The bottom of a spectrogram's window: quieter than this is the ground.
/// The dock's other analyser styles measure from here too, so a band that
/// half fills a bar half lights the waterfall.
pub(crate) const SPECTROGRAM_FLOOR_DB: f32 = -80.0;

/// How the dB window is bent before it becomes brightness. Ordinary
/// material sits around -45 to -6 dBFS a band, which over an 80 dB window
/// is 0.44 to 0.93 - a bright wash with no contrast in it, and a noise
/// floor still painted at an eighth of the ramp. Bending it sinks the
/// floor under the drawing threshold and stretches the octaves the music
/// is actually in across the whole ramp.
const SPECTROGRAM_GAMMA: f32 = 1.6;

/// Under this a point is silence rather than quiet, and a glyph cell is
/// left alone so whatever was drawn under it survives. A pixel is not: an
/// unset pixel is a transparent hole, and a spectrogram with holes in it
/// is not a darker spectrogram.
const SPECTROGRAM_SILENCE: f32 = 0.008;

impl<'a> SpectrogramGrid<'a> {
    pub(crate) fn new(
        columns: &'a VecDeque<[f32; SPECTROGRAM_BANDS]>,
        width: usize,
        height: usize,
        speed: usize,
        min_db: f32,
        max_db: f32,
    ) -> Self {
        Self {
            columns,
            width,
            height,
            speed: speed.max(1),
            min_db,
            max_db: max_db.max(min_db + 1.0),
        }
    }

    /// The canvas a spectrogram wants. Continuous tone needs two colours a
    /// cell, which only half blocks give among the glyph rasters - a
    /// sextant cell keeps one colour by majority and a Braille cell one by
    /// accident - so both glyph tiers take half blocks and the picture
    /// gets finer only where there are real pixels to get finer with.
    pub(crate) fn canvas(area: Rect) -> Canvas {
        match crate::graphics::tier() {
            crate::graphics::Tier::Pixels => Canvas::bars(area),
            _ => Canvas::with_raster(area, Raster::HalfBlocks),
        }
    }

    /// The level at a point, 0 through 1, or `None` where the ring does not
    /// reach back that far: the picture hugs the right edge and leaves the
    /// rest of the pane alone until it has something to say there.
    pub(super) fn level(&self, x: usize, y: usize) -> Option<f32> {
        if self.width == 0 || self.height == 0 || x >= self.width || y >= self.height {
            return None;
        }
        let back = (self.width - 1 - x) / self.speed;
        let column = self.columns.len().checked_sub(back + 1)?;
        let column = self.columns.get(column)?;
        let decibels = if self.height > SPECTROGRAM_BANDS {
            // More rows than bands - a pixel raster - so read between the
            // band centres: pooling there would stamp every band as a slab
            // two or three points tall and the picture would stair-step.
            let place =
                (self.height - 1 - y) as f32 * SPECTROGRAM_BANDS as f32 / self.height as f32 - 0.5;
            let below = place.floor().clamp(0.0, (SPECTROGRAM_BANDS - 1) as f32) as usize;
            let above = (below + 1).min(SPECTROGRAM_BANDS - 1);
            let blend = (place - below as f32).clamp(0.0, 1.0);
            column[below] + (column[above] - column[below]) * blend
        } else {
            // Fewer rows than bands: a row pools every band that falls in
            // it and keeps the loudest, so a narrow harmonic never falls
            // between two rows.
            let first = ((self.height - 1 - y) * SPECTROGRAM_BANDS / self.height)
                .min(SPECTROGRAM_BANDS - 1);
            let last = ((self.height - y) * SPECTROGRAM_BANDS / self.height)
                .clamp(first + 1, SPECTROGRAM_BANDS);
            column[first..last]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max)
        };
        let level = ((decibels - self.min_db) / (self.max_db - self.min_db)).clamp(0.0, 1.0);
        Some(level.powf(SPECTROGRAM_GAMMA))
    }

    /// Fill a half-block or pixel canvas, asking `shade` for the colour of
    /// every point it reaches - the quiet ones included, so the picture
    /// reads as a ground with light on it rather than as light alone.
    /// Silence is skipped on a glyph raster, where an untouched cell keeps
    /// whatever was drawn under it, and painted on a pixel one, where an
    /// untouched point is a transparent hole.
    pub(crate) fn paint(&self, grid: &mut Canvas, shade: impl Fn(usize, usize, f32) -> Color) {
        let silence = if matches!(grid.raster(), Raster::Pixels { .. }) {
            -1.0
        } else {
            SPECTROGRAM_SILENCE
        };
        for y in 0..self.height {
            for x in 0..self.width {
                let Some(level) = self.level(x, y) else {
                    continue;
                };
                if level < silence {
                    continue;
                }
                grid.set(x, y, shade(x, y, level));
            }
        }
    }

    /// Draw as Braille dots straight into the buffer: two columns of time
    /// and four rows of frequency a cell, the level as dot density by an
    /// ordered dither. A Braille cell carries one colour whatever is asked
    /// of it, so the shading has to come out of the dots and the colour
    /// says only how loud the loudest dot in the cell is.
    #[allow(clippy::needless_range_loop)]
    pub(crate) fn paint_braille(
        &self,
        buffer: &mut Buffer,
        area: Rect,
        background: Color,
        shade: impl Fn(usize, usize, f32) -> Color,
    ) {
        for row in 0..area.height {
            for column in 0..area.width {
                let mut bits = 0u8;
                let mut loudest = 0.0f32;
                let mut reached = false;
                for dy in 0..4 {
                    for dx in 0..2 {
                        let x = usize::from(column) * 2 + dx;
                        let y = usize::from(row) * 4 + dy;
                        let Some(level) = self.level(x, y) else {
                            continue;
                        };
                        reached = true;
                        loudest = loudest.max(level);
                        if braille_dot(level, dx, dy) {
                            bits |= BRAILLE_BITS[dx][dy];
                        }
                    }
                }
                if !reached {
                    continue;
                }
                let position = (area.x + column, area.y + row);
                let symbol = char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ');
                if let Some(cell) = buffer.cell_mut(position) {
                    cell.set_char(symbol).set_style(
                        Style::default()
                            .fg(shade(
                                usize::from(column) * 2,
                                usize::from(row) * 4,
                                loudest,
                            ))
                            .bg(background),
                    );
                }
            }
        }
    }
}

/// A colour's hue, saturation and value, when it has knowable ones. A
/// theme that defers to the terminal's palette has none, and nothing may
/// be invented for it.
pub(super) fn hsv_parts(color: Color) -> Option<(f32, f32, f32)> {
    let (red, green, blue) = true_rgb(color)?;
    let (red, green, blue) = (
        f32::from(red) / 255.0,
        f32::from(green) / 255.0,
        f32::from(blue) / 255.0,
    );
    let top = red.max(green).max(blue);
    let span = top - red.min(green).min(blue);
    let hue = if span <= f32::EPSILON {
        0.0
    } else if top == red {
        60.0 * (((green - blue) / span) % 6.0)
    } else if top == green {
        60.0 * ((blue - red) / span + 2.0)
    } else {
        60.0 * ((red - green) / span + 4.0)
    };
    let saturation = if top <= 0.0 { 0.0 } else { span / top };
    Some(((hue + 360.0) % 360.0, saturation, top))
}

/// A spectrogram's colour ramp: four stops away from the ground, climbing
/// in hue as well as in light.
///
/// One colour faded into the background reads as a smear however carefully
/// it is faded - a terminal eye resolves a step of hue far more easily
/// than a step of brightness inside one hue - so the widget's own colour
/// becomes the middle of a ramp that starts colder and darker than it and
/// ends warmer and brighter, and the level chooses where along that a
/// point sits.
pub(crate) struct SpectrogramRamp {
    ground: Color,
    stops: [Color; 4],
}

impl SpectrogramRamp {
    pub(crate) fn new(theme: &Theme, ground: Color, tint: Color) -> Self {
        let stops = match hsv_parts(tint) {
            Some((hue, saturation, value)) => [
                hsv(hue - 30.0, (saturation * 1.15).min(1.0), value * 0.45),
                tint,
                hsv(hue + 20.0, saturation * 0.70, (value * 1.2).min(1.0)),
                hsv(hue + 28.0, saturation * 0.20, 1.0),
            ],
            // A theme that defers to the terminal's palette has no RGB to
            // take apart, and a blend against it snaps rather than invent
            // one. Its own meter colours are four steps it has already
            // chosen, and stepping through those beats fading between two.
            None => [
                theme.meter.low,
                theme.meter.mid,
                theme.meter.high,
                theme.meter.peak,
            ],
        };
        // The quiet end of the picture is painted, not left blank: on a
        // pixel raster an untouched point is a hole, so the ground fills
        // it. A ground the terminal owns has no pixel value - the raster
        // would paint it black and a glyph cell would draw the default
        // foreground - so the palette's muted colour stands in. The ramp
        // then starts at a grey the terminal can show.
        let ground = if true_rgb(ground).is_some() {
            ground
        } else if matches!(theme.muted, Color::Reset) {
            stops[0]
        } else {
            theme.muted
        };
        Self { ground, stops }
    }

    /// The colour of a point at `level`, 0 through 1.
    pub(crate) fn at(&self, level: f32) -> Color {
        let level = level.clamp(0.0, 1.0);
        let ramp = [
            (0.0, self.ground),
            (0.30, self.stops[0]),
            (0.62, self.stops[1]),
            (0.86, self.stops[2]),
            (1.0, self.stops[3]),
        ];
        for pair in ramp.windows(2) {
            let ((low, from), (high, to)) = (pair[0], pair[1]);
            if level <= high {
                return mix(from, to, ((level - low) / (high - low)).clamp(0.0, 1.0));
            }
        }
        self.stops[3]
    }
}

/// Theme colours across frequency, from low on the left to high on the right.
pub(crate) fn spectrum_color(theme: &Theme, column: usize, columns: usize) -> Color {
    if columns <= 1 {
        return theme.accent;
    }
    let stops = [
        theme.syntax.punctuation,
        theme.accent,
        theme.syntax.string,
        theme.syntax.number,
        theme.meter.peak,
    ];
    let position = column.min(columns - 1) as f32 / (columns - 1) as f32 * (stops.len() - 1) as f32;
    let index = (position as usize).min(stops.len() - 2);
    mix(stops[index], stops[index + 1], position - index as f32)
}

/// The spectrum, as a terminal can show it: an analyser. Log-spaced bars
/// fill the pane's width, each the loudest band in its slice of the
/// octaves, rising at once and falling smoothly, with a peak mark that
/// holds a moment; frequency marks sit under them when there is a row to
/// spare. `min`/`max` are the dB window, `color` the bars' colour (the
/// pattern's own `.color()` wins).
///
/// strudel.cc's spectrum is a spectrogram - time scrolling across a canvas,
/// level as brightness - and `scroll: 1` draws that instead: the newest
/// frame at the right edge, frequency up the rows, `speed` columns a frame.
pub(super) struct Spectrum<'a, 'b> {
    request: &'a VisualRequest<'b>,
    min_db: f32,
    max_db: f32,
    speed: usize,
    scroll: bool,
    color: Option<Color>,
}

impl<'a, 'b> Spectrum<'a, 'b> {
    pub(super) fn new(request: &'a VisualRequest<'b>) -> Self {
        let options = request.options;
        let min_db = options.number("min").unwrap_or(-80.0) as f32;
        let max_db = options.number("max").unwrap_or(0.0) as f32;
        Self {
            request,
            min_db,
            max_db: max_db.max(min_db + 1.0),
            // Columns per frame; a fraction is one column every few frames,
            // which the ring's own pace already gives, so it floors at one.
            speed: (options.number("speed").unwrap_or(1.0).round().max(1.0) as usize).min(16),
            scroll: options.flag("scroll").unwrap_or(false),
            color: options.color("color"),
        }
    }

    fn level(&self, db: f32) -> f32 {
        ((db - self.min_db) / (self.max_db - self.min_db)).clamp(0.0, 1.0)
    }

    /// The analyser: bars across the width, marks underneath.
    fn render_bars(&self, bands: &AnalyserBands, area: Rect, buffer: &mut Buffer) {
        let theme = self.request.theme;
        let color_override = widget_color_override(self.request, self.color);
        let marks = area.height >= 5;
        let bars_area = Rect::new(area.x, area.y, area.width, area.height - u16::from(marks));
        let mut grid = Canvas::lines(bars_area);
        let (points_across, _) = grid.raster().points_per_cell();
        let (width, height) = (grid.width(), grid.height());
        if width == 0 || height == 0 {
            return;
        }
        let bars = usize::from(bars_area.width);
        for bar in 0..bars {
            let color = color_override.unwrap_or_else(|| spectrum_color(theme, bar, bars));
            let peak_color = wash(self.request.background, color, 0.6);
            let crest = brighten(color);
            let level = self.level(spectrum_level(&bands.levels, bar, bars));
            let peak = self.level(spectrum_level(&bands.peaks, bar, bars));
            let x0 = bar * points_across;
            let x1 = ((bar + 1) * points_across).min(width);
            let lit = (level * height as f32).round() as usize;
            for x in x0..x1 {
                for y in height.saturating_sub(lit)..height {
                    let shade = if y == height - lit { crest } else { color };
                    grid.set(x, y, shade);
                }
                let peak_row = (peak * height as f32).round() as usize;
                if peak_row > lit + 1 && peak_row <= height {
                    grid.set(x, height - peak_row, peak_color);
                }
            }
        }
        grid.paint(buffer, self.request.background);

        if marks {
            let y = area.bottom() - 1;
            let bins = UI_SPECTRUM_BINS as f32;
            let nyquist = self.request.state.audio_sample_rate() as f32 / 2.0;
            for (hertz, text) in [(100.0, "100"), (1_000.0, "1k"), (10_000.0, "10k")] {
                if hertz >= nyquist {
                    continue;
                }
                let bin = hertz / nyquist * bins;
                let bar = ((bin + 1.0).ln() / (bins + 1.0).ln() * bars as f32) as usize;
                let x = area.x + bar.min(bars - 1) as u16;
                if x + text.len() as u16 <= area.right() {
                    buffer.set_stringn(x, y, text, text.len(), Style::default().fg(theme.muted));
                }
            }
        }
    }

    /// strudel.cc's picture: each audio frame a column, the newest at the
    /// right edge, frequency up the rows, level as the widget's colour
    /// over the ground.
    fn render_scroll(
        &self,
        columns: &VecDeque<[f32; SPECTROGRAM_BANDS]>,
        area: Rect,
        buffer: &mut Buffer,
    ) {
        let mut grid = SpectrogramGrid::canvas(area);
        let (width, height) = (grid.width(), grid.height());
        if width == 0 || height == 0 {
            return;
        }
        let background = self.request.background;
        let ramp = SpectrogramRamp::new(
            self.request.theme,
            background,
            widget_color(self.request, self.color),
        );
        SpectrogramGrid::new(columns, width, height, self.speed, self.min_db, self.max_db)
            .paint(&mut grid, |_, _, level| ramp.at(level));
        grid.paint(buffer, background);
    }
}

impl Widget for Spectrum<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let state = self.request.state;
        if self.scroll {
            match state
                .spectrogram(self.request.slot)
                .filter(|columns| !columns.is_empty())
            {
                Some(columns) => self.render_scroll(columns, area, buffer),
                None => note(self.request, buffer, area, "waiting for audio"),
            }
            return;
        }
        match state.analyser(self.request.slot) {
            Some(bands) => self.render_bars(bands, area, buffer),
            None => note(self.request, buffer, area, "waiting for audio"),
        }
    }
}

/// The video painter: a clip's own picture where its sound is. The frame
/// is the one the clock says is showing, so the picture plays with the
/// sample and holds when the transport holds.
#[cfg(feature = "video")]
pub(super) struct Video<'a, 'b> {
    request: &'a VisualRequest<'b>,
}

#[cfg(feature = "video")]
impl<'a, 'b> Video<'a, 'b> {
    pub(super) fn new(request: &'a VisualRequest<'b>) -> Self {
        Self { request }
    }

    /// The clip to show: the event sounding now, else the last that
    /// sounded, else the next to come. Among events of one tier, a clip
    /// the library answered with a strip outranks a newer one it has not:
    /// a stage painter sees every lane's events, and a plain sound must
    /// not take the picture from the clip beside it.
    fn clip(&self, now: f64) -> Option<(&UiScheduledEvent, String)> {
        let state = self.request.state;
        let slot = self.request.slot;
        struct Candidate<'a> {
            event: &'a UiScheduledEvent,
            name: String,
            ready: bool,
        }
        let ready = |name: &str| matches!(state.video_for(name), Some(VideoEntry::Ready(_)));
        // `forward` says the tier wants the newest event; `false`, the
        // soonest.
        let beats = |held: &Candidate<'_>, next: &Candidate<'_>, forward: bool| {
            if next.ready != held.ready {
                return next.ready;
            }
            if forward {
                held.event.target_time < next.event.target_time
            } else {
                held.event.target_time > next.event.target_time
            }
        };
        let mut active: Option<Candidate<'_>> = None;
        let mut past: Option<Candidate<'_>> = None;
        let mut future: Option<Candidate<'_>> = None;
        for event in state.events() {
            if !slot.is_none_or(|slot| event.ui_visuals & (1_u64 << slot) != 0) {
                continue;
            }
            let Some(name) = state.clip_name(event) else {
                continue;
            };
            // A sound with no picture leaves the lane's clip showing.
            if matches!(state.video_for(&name), Some(VideoEntry::NotVideo)) {
                continue;
            }
            let next = Candidate {
                event,
                ready: ready(&name),
                name,
            };
            let end = event.target_time + event.duration_seconds.max(0.035);
            if !now.is_finite() {
                // No clock yet: the first clip the score names will do.
                future.get_or_insert(next);
            } else if event.target_time <= now && now <= end {
                if active.as_ref().is_none_or(|held| beats(held, &next, true)) {
                    active = Some(next);
                }
            } else if event.target_time <= now {
                if past.as_ref().is_none_or(|held| beats(held, &next, true)) {
                    past = Some(next);
                }
            } else if future.as_ref().is_none_or(|held| beats(held, &next, false)) {
                future = Some(next);
            }
        }
        let chosen = active.or(past).or(future)?;
        Some((chosen.event, chosen.name))
    }
}

#[cfg(feature = "video")]
impl Video<'_, '_> {
    /// Draw `strip`'s frame at `position`, keeping its shape and centred.
    fn paint(
        &self,
        name: &str,
        strip: &VideoThumbnails,
        position: f32,
        area: Rect,
        buffer: &mut Buffer,
    ) {
        let Some(frame) = strip.frame_at(position) else {
            note(
                self.request,
                buffer,
                area,
                &format!("{name} decoded to no frames"),
            );
            return;
        };
        paint_video_frame(
            frame,
            strip.width() as usize,
            strip.height() as usize,
            area,
            self.request.background,
            buffer,
        );
    }
}

/// Blit an RGBA video frame centered with aspect preservation onto `buffer`.
#[cfg(feature = "video")]
pub(crate) fn paint_video_frame(
    frame: &[u8],
    frame_width: usize,
    frame_height: usize,
    area: Rect,
    background: Color,
    buffer: &mut Buffer,
) {
    let mut canvas = Canvas::bars(area);
    let (canvas_width, canvas_height) = (canvas.width(), canvas.height());
    // The frame keeps its shape inside the canvas points and sits centred,
    // however much larger or smaller it is than the slot.
    let scale = (canvas_width as f64 / frame_width.max(1) as f64)
        .min(canvas_height as f64 / frame_height.max(1) as f64);
    let fit = |frame_side: usize, canvas_side: usize| {
        (((frame_side as f64 * scale).round().max(1.0)) as usize).min(canvas_side)
    };
    let (draw_width, draw_height) = (
        fit(frame_width, canvas_width),
        fit(frame_height, canvas_height),
    );
    let (x0, y0) = (
        (canvas_width - draw_width) / 2,
        (canvas_height - draw_height) / 2,
    );
    for y in 0..draw_height {
        let source_row = (y * frame_height / draw_height) * frame_width;
        for x in 0..draw_width {
            let at = (source_row + x * frame_width / draw_width) * 4;
            if let [red, green, blue, ..] = frame.get(at..at + 3).unwrap_or_default() {
                canvas.set(x0 + x, y0 + y, Color::Rgb(*red, *green, *blue));
            }
        }
    }
    canvas.paint(buffer, background);
}

#[cfg(feature = "video")]
impl Widget for Video<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let state = self.request.state;
        let (now, _, _) = state.current_clock().unwrap_or((f64::NAN, 0.0, 0.0));
        let gap = match self.clip(now) {
            None => "no video event in this lane".to_owned(),
            Some((event, name)) => match state.video_for(&name) {
                Some(VideoEntry::Ready(strip)) => {
                    // Where the sound is inside the clip, from the event's
                    // own chain.
                    let position = clip_position(event, now, f64::from(strip.duration())) as f32;
                    self.paint(&name, strip, position, area, buffer);
                    state.held_videos.borrow_mut().insert(
                        self.request.slot,
                        HeldFrame {
                            name,
                            strip: std::sync::Arc::clone(strip),
                            position,
                        },
                    );
                    return;
                }
                Some(VideoEntry::Failed(message)) => {
                    note(self.request, buffer, area, &format!("{name}: {message}"));
                    return;
                }
                Some(VideoEntry::NotVideo) => format!("{name} has no picture"),
                Some(VideoEntry::Asking(_) | VideoEntry::ByNote(_)) | None => {
                    format!("waiting for {name}")
                }
            },
        };
        // Nothing newer to draw: the last frame stays, the way a player
        // holds its picture, rather than a blank between two takes.
        let held = state.held_videos.borrow().get(&self.request.slot).cloned();
        match held {
            Some(held) => self.paint(&held.name, &held.strip, held.position, area, buffer),
            None => note(self.request, buffer, area, &gap),
        }
    }
}

pub(super) fn parse_fraction(value: &str) -> Option<f64> {
    let (numerator, denominator) = value.split_once('/')?;
    let numerator = numerator.trim().parse::<f64>().ok()?;
    let denominator = denominator.trim().parse::<f64>().ok()?;
    (denominator != 0.0)
        .then_some(numerator / denominator)
        .filter(|value| value.is_finite())
}

pub(super) fn frequency_to_midi(frequency: f32) -> f32 {
    69.0 + 12.0 * (frequency.max(0.001) / 440.0).log2()
}

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
];

pub fn note_name(midi: f32) -> String {
    let rounded = midi.round() as i32;
    let octave = rounded.div_euclid(12) - 1;
    let name = NOTE_NAMES[rounded.rem_euclid(12) as usize];
    format!("{name}{octave}")
}

/// Pitch class of a note name such as `C`, `f#` or `Bb`.
pub(super) fn note_to_midi(name: &str) -> Option<f64> {
    let mut characters = name.chars();
    let letter = characters.next()?.to_ascii_uppercase();
    let base: i32 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let accidental: i32 = match characters.next() {
        Some('#' | 's') => 1,
        Some('b') => -1,
        None => 0,
        _ => return None,
    };
    Some(f64::from((base + accidental).rem_euclid(12)))
}

pub(super) fn dim(color: Color, theme: &Theme) -> Color {
    wash(theme.background, color, 0.45)
}

pub(super) fn brighten(color: Color) -> Color {
    mix(color, Color::Rgb(255, 255, 255), 0.25)
}

/// Text drawn over a filled bar has to survive both a bright and a dark fill.
pub(super) fn readable_over(fill: Color, theme: &Theme) -> Color {
    if luminance(fill) > 0.55 {
        theme.background
    } else {
        theme.foreground
    }
}
