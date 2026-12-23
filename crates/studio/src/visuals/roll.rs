//! Timeline and pitch-space visual widgets: piano roll, spiral, pitch wheel, and print.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;
use unicode_width::UnicodeWidthStr;

use rustel_runtime::ui_events::UiScheduledEvent;

#[cfg(feature = "video")]
use super::audio::Video;
use super::audio::{
    Fscope, Scope, Spectrum, brighten, dim, frequency_to_midi, note_name, note_to_midi,
    parse_fraction, readable_over,
};
use super::canvas::{Canvas, Raster};
use super::{Theme, VisualOptions, VisualState, is_preview, onset_cycle, parse_color, wash};
/// Everything a renderer needs: the live state, the palette, and the options
/// the score wrote inside its `_visual(...)` call.
pub struct VisualRequest<'a> {
    pub kind: &'a str,
    pub slot: Option<u8>,
    pub options: &'a VisualOptions,
    pub state: &'a VisualState,
    pub theme: &'a Theme,
    /// Pane colour behind the widget, used where only half a cell is lit.
    pub background: Color,
    /// Whether the painter draws in its own band of rows rather than on the
    /// stage behind the score. Only an inline painter writes a note when it
    /// has nothing to draw.
    pub inline: bool,
}

impl VisualRequest<'_> {
    /// The colour a pattern asked for, if it asked for one. Everything else
    /// is a renderer default, which is what makes `active`/`inactive` options
    /// and the theme meaningful.
    fn event_color(&self, event: &UiScheduledEvent) -> Option<Color> {
        event.color.as_deref().and_then(parse_color)
    }
}

pub(super) fn widget_color(request: &VisualRequest<'_>, option: Option<Color>) -> Color {
    widget_color_override(request, option).unwrap_or(request.theme.accent)
}

/// The pattern's `.color()` takes precedence over the widget's `color` option.
pub(super) fn widget_color_override(
    request: &VisualRequest<'_>,
    option: Option<Color>,
) -> Option<Color> {
    request
        .state
        .events()
        .filter(|event| {
            request
                .slot
                .is_none_or(|slot| event.ui_visuals & (1_u64 << slot) != 0)
        })
        .filter_map(|event| request.event_color(event))
        .last()
        .or(option)
}

/// strudel.cc draws a hap at `velocity * gain` alpha. The event's gain is
/// the voice's, superdough's 0.8 default included, so it is read against
/// that default: a note nobody turned down is drawn in full, a quiet one
/// faintly - never invisibly.
fn gain_alpha(event: &UiScheduledEvent) -> f32 {
    event.gain.map_or(1.0, |gain| (gain / 0.8).clamp(0.25, 1.0))
}

/// Draw any supported visualization. Unknown kinds say so rather than
/// leaving an unexplained blank rectangle.
pub fn render(request: VisualRequest<'_>, area: Rect, buffer: &mut Buffer) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    match request.kind {
        "pianoroll" | "punchcard" => {
            PianoRoll::new(&request, RollPreset::PianoRoll).render(area, buffer)
        }
        "wordfall" => PianoRoll::new(&request, RollPreset::Wordfall).render(area, buffer),
        "spiral" => Spiral::new(&request).render(area, buffer),
        "pitchwheel" => PitchWheel::new(&request).render(area, buffer),
        "scope" | "tscope" => Scope::new(&request).render(area, buffer),
        "fscope" => Fscope::new(&request).render(area, buffer),
        "spectrum" => Spectrum::new(&request).render(area, buffer),
        #[cfg(feature = "video")]
        "video" => Video::new(&request).render(area, buffer),
        "print" => render_print(&request, area, buffer),
        kind => note(
            &request,
            buffer,
            area,
            &format!("no terminal renderer for _{kind}()"),
        ),
    }
}

/// Say in the painter's own band why it drew nothing. A stage painter
/// writes nothing: its note would sit behind the score.
pub(super) fn note(request: &VisualRequest<'_>, buffer: &mut Buffer, area: Rect, message: &str) {
    if !request.inline {
        return;
    }
    buffer.set_stringn(
        area.x,
        area.y,
        message,
        usize::from(area.width),
        Style::default()
            .fg(request.theme.muted)
            .add_modifier(Modifier::ITALIC),
    );
}

/// One event placed on a time axis, in cycles.
pub(super) struct PlacedEvent<'a> {
    pub(super) event: &'a UiScheduledEvent,
    begin: f64,
    end: f64,
    active: bool,
}

/// Events overlapping `[begin, end)` on the cycle timeline.
///
/// Each event ends at `begin + duration_cycles` so `clip`, `legato`, and
/// `duration` control the drawn length, matching `Hap::end_clipped`.
pub(super) fn placed_events<'a>(
    state: &'a VisualState,
    slot: Option<u8>,
    begin: f64,
    end: f64,
    now_seconds: f64,
) -> Vec<PlacedEvent<'a>> {
    state
        .timeline_events()
        .filter(|entry| slot.is_none_or(|slot| entry.event.ui_visuals & (1_u64 << slot) != 0))
        .filter_map(|entry| {
            let event = &entry.event;
            let event_begin =
                parse_fraction(&event.whole_begin).or_else(|| parse_fraction(&event.part_begin))?;
            let event_end = if entry.duration_cycles.is_finite() {
                event_begin + entry.duration_cycles.max(0.0)
            } else {
                parse_fraction(&event.whole_end)
                    .or_else(|| parse_fraction(&event.part_end))
                    .unwrap_or(event_begin)
            };
            (event_end >= begin && event_begin <= end).then(|| PlacedEvent {
                event,
                begin: event_begin,
                end: event_end.max(event_begin),
                active: is_active(event, now_seconds),
            })
        })
        .collect()
}

/// Whether an event is sounding now. A preview never is: by the time its
/// onset sounds, the real trace stands for it.
pub(super) fn is_active(event: &UiScheduledEvent, now_seconds: f64) -> bool {
    !is_preview(event)
        && event.target_time <= now_seconds
        && now_seconds < event.target_time + event.duration_seconds.max(MIN_ACTIVE_SECONDS)
}

/// Shortest time an onset stays lit, so a percussive hit is still visible at
/// sixty frames a second.
const MIN_ACTIVE_SECONDS: f64 = 0.035;

/// The text on a labelled note: its `note`, else its sound with
/// `:n` when there is one - never the whole control dump.
pub(super) fn short_value(event: &UiScheduledEvent) -> String {
    if let Some(label) = event.label.as_ref().filter(|label| !label.is_empty()) {
        return label.clone();
    }
    let value = event.value.as_deref().unwrap_or_default();
    let field = |key: &str| {
        value
            .split_whitespace()
            .find_map(|token| token.strip_prefix(key).map(str::to_owned))
    };
    if let Some(note) = field("note:") {
        return note;
    }
    if let Some(sound) = field("s:") {
        return match field("n:").filter(|n| n != "0" && !n.is_empty()) {
            Some(n) => format!("{sound}:{n}"),
            None => sound,
        };
    }
    value.chars().take(12).collect()
}

/// Row identity for the piano roll: a pitch when the event has one, and the
/// value text otherwise, so a drum pattern gets one lane per sound.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Lane {
    Pitch(f32),
    Named(String),
}

impl Lane {
    pub(super) fn of(event: &UiScheduledEvent) -> Self {
        // The audio route supplies a synth's default frequency after its
        // preview was drawn. That is not a pitch written in the pattern:
        // s("sine") must keep the same named lane before and after onset.
        if let Some(value) = event.value.as_deref() {
            let sound = value
                .split_whitespace()
                .any(|field| field.starts_with("s:"));
            let pitch = value
                .split_whitespace()
                .any(|field| field.starts_with("note:") || field.starts_with("freq:"));
            if sound && !pitch {
                return Self::Named(short_value(event));
            }
        }
        match event.frequency_hz.filter(|hertz| hertz.is_finite()) {
            Some(hertz) => Self::Pitch(frequency_to_midi(hertz)),
            None => Self::Named(short_value(event)),
        }
    }

    fn label(&self) -> String {
        match self {
            Self::Pitch(midi) => note_name(*midi),
            Self::Named(name) => name.clone(),
        }
    }

    /// Total order over lanes: named sounds first in name order, then
    /// pitches ascending. `f32` has no `Ord`, so the comparison is spelled
    /// out rather than derived.
    pub(super) fn compare(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Named(left), Self::Named(right)) => left.cmp(right),
            (Self::Named(_), Self::Pitch(_)) => std::cmp::Ordering::Less,
            (Self::Pitch(_), Self::Named(_)) => std::cmp::Ordering::Greater,
            (Self::Pitch(left), Self::Pitch(right)) => left.total_cmp(right),
        }
    }
}

/// The piano roll, its `punchcard` twin and the vertical `wordfall`.
///
/// One renderer, as on strudel.cc (`__pianoroll`): time runs along one axis
/// over `cycles` cycles with the playhead pinned at `playhead`, and the
/// score glides underneath it; values occupy lanes across the other axis -
/// one lane per value on screen (`fold: 1`), or a pitch axis (`fold: 0`).
/// `vertical: 1` turns it on its side, time falling down the pane, which is
/// what `wordfall` is.
pub(super) struct PianoRoll<'a, 'b> {
    request: &'a VisualRequest<'b>,
    cycles: f64,
    playhead: f64,
    labels: bool,
    fold: bool,
    vertical: bool,
    flip_time: bool,
    flip_values: bool,
    hide_inactive: bool,
    background: Color,
    playhead_color: Color,
    active_color: Option<Color>,
    inactive_color: Option<Color>,
    colorize_inactive: bool,
}

/// Which spelling asked for the roll. `wordfall` is strudel.cc's
/// `punchcard({ vertical: 1, labels: 1, stroke: 0, fillActive: 1, active:
/// 'white' })`: the same painter with those folded in as defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RollPreset {
    PianoRoll,
    Wordfall,
}

impl<'a, 'b> PianoRoll<'a, 'b> {
    fn new(request: &'a VisualRequest<'b>, preset: RollPreset) -> Self {
        let options = request.options;
        let theme = request.theme;
        let wordfall = preset == RollPreset::Wordfall;
        Self {
            request,
            cycles: options.number("cycles").unwrap_or(4.0).clamp(0.25, 64.0),
            playhead: options.number("playhead").unwrap_or(0.5).clamp(0.0, 1.0),
            labels: options.flag("labels").unwrap_or(wordfall),
            fold: options.flag("fold").unwrap_or(true),
            vertical: options.flag("vertical").unwrap_or(wordfall),
            flip_time: options.flag("fliptime").unwrap_or(false),
            flip_values: options.flag("flipvalues").unwrap_or(false),
            hide_inactive: options.flag("hideinactive").unwrap_or(false),
            background: options.color("background").unwrap_or(request.background),
            playhead_color: options.color("playheadcolor").unwrap_or(theme.playhead),
            active_color: options.color("active").or(wordfall.then_some(Color::White)),
            inactive_color: options.color("inactive"),
            colorize_inactive: options.flag("colorizeinactive").unwrap_or(true),
        }
    }

    /// The colour policy: a pattern's own `.color()` wins, otherwise
    /// sounding events take the `active` colour and the rest the `inactive`
    /// one. `colorizeInactive: 0` forces every silent event to the same
    /// inactive colour even when its pattern named one. strudel.cc then
    /// draws the bar at `velocity * gain` alpha; a quiet note is a faint one
    /// here too - never an invisible one.
    fn color_of(&self, placed: &PlacedEvent<'_>) -> Color {
        let theme = self.request.theme;
        let named = self.request.event_color(placed.event);
        let colour = if placed.active {
            brighten(named.or(self.active_color).unwrap_or(theme.event))
        } else {
            let base = if self.colorize_inactive { named } else { None };
            dim(
                base.or(self.inactive_color).unwrap_or(theme.event_inactive),
                theme,
            )
        };
        let alpha = gain_alpha(placed.event);
        if alpha >= 0.999 {
            colour
        } else {
            wash(self.background, colour, alpha)
        }
    }
}

/// A label waiting for the bars to be painted: where it starts, in cells,
/// and which cells of its row the bar itself covers.
struct RollLabel {
    cell_x: usize,
    row: usize,
    bar_cells: std::ops::Range<usize>,
    text: String,
    color: Color,
}

impl Widget for PianoRoll<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let state = self.request.state;
        let theme = self.request.theme;
        let options = self.request.options;
        let Some((now_seconds, cycle_now, _)) = state.current_clock() else {
            note(self.request, buffer, area, "waiting for the first beat");
            return;
        };
        if area.is_empty() {
            return;
        }
        let begin = cycle_now - self.cycles * self.playhead;
        let end = begin + self.cycles;
        let mut placed = placed_events(state, self.request.slot, begin, end, now_seconds);
        // Later events draw over earlier ones, and sounding ones over both, so
        // overlapping bars from clip > 1 keep active notes visible.
        placed.sort_by(|left, right| {
            left.active
                .cmp(&right.active)
                .then(left.begin.total_cmp(&right.begin))
        });
        let mut lanes = placed
            .iter()
            .map(|entry| Lane::of(entry.event))
            .collect::<Vec<_>>();
        lanes.sort_by(Lane::compare);
        lanes.dedup();
        let lane_count = lanes.len().max(1);

        // With only one lane, spend the basic block glyphs' extra half-cell
        // on time instead of pitch. These are old Block Elements, supported
        // by console fonts that cannot draw quadrants, sextants or Braille.
        // Multiple lanes keep their existing half-row pitch resolution.
        let mut grid = if !self.vertical
            && lane_count == 1
            && crate::graphics::tier() == crate::graphics::Tier::Cells
        {
            Canvas::with_raster(area, Raster::HorizontalHalfBlocks)
        } else {
            Canvas::bars(area)
        };
        let (width, height) = (grid.width(), grid.height());
        let pixel_timing = matches!(grid.raster(), Raster::Pixels { .. });
        let glyph_timing = !self.vertical && lane_count == 1 && !pixel_timing;
        let (points_across, points_down) = grid.raster().points_per_cell();
        let (points_across, points_down) = (points_across.max(1), points_down.max(1));
        let vertical = self.vertical;
        // The two axes, in points: time runs along one, values across the
        // other.
        let (time_len, value_len) = if vertical {
            (height, width)
        } else {
            (width, height)
        };
        // A cycle's place along the time axis: left to right, or - on its
        // side - falling from the top, as on strudel.cc. `flipTime` turns
        // either around.
        let time_point = |cycle: f64| -> isize {
            let t = ((cycle - begin) / self.cycles * time_len as f64).round() as isize;
            if vertical != self.flip_time {
                time_len as isize - 1 - t
            } else {
                t
            }
        };
        // A value's place across the value axis, from its height above the
        // lowest: bottom up, or - on its side - left to right. `flipValues`
        // turns either around.
        let value_point = |from_low: usize| -> usize {
            if vertical == self.flip_values {
                value_len.saturating_sub(1 + from_low)
            } else {
                from_low.min(value_len.saturating_sub(1))
            }
        };

        // Without folding the pitched range is spread over the whole value
        // axis, which keeps a melody's contour readable instead of
        // quantising it onto however many notes happen to be on screen.
        let pitches = placed
            .iter()
            .filter_map(|entry| match Lane::of(entry.event) {
                Lane::Pitch(midi) => Some(midi),
                Lane::Named(_) => None,
            })
            .collect::<Vec<_>>();
        let span = pitch_span(&pitches, options);

        // The look: a silent note is a thin stroke through the middle of
        // its lane, the sounding one fills the lane and lights up - the
        // roll reads as lines with one bar alive on it, not as a wall of
        // slabs. Thickness is in the tier's points, so a lane one cell wide
        // still tells the two apart (half a cell against a whole one).
        let lane_size = (value_len / lane_count).max(1);
        let cell_points = if vertical { points_across } else { points_down };
        let thin = (lane_size / 3).max(1);
        let thick = (lane_size * 2 / 3)
            .max(cell_points.min(lane_size))
            .max(thin + 1)
            .min(lane_size);
        let event_gap = ((if vertical { points_down } else { points_across }) / 2).max(1);
        let mut labelled: Vec<RollLabel> = Vec::new();
        // Extremely dense onsets cannot have a raster gap. An ASCII stem
        // has its own side bearings, so adjacent hits still read as ticks.
        let mut ticks = Vec::new();
        for entry in &placed {
            if self.hide_inactive && !entry.active {
                continue;
            }
            let lane = Lane::of(entry.event);
            let color = self.color_of(entry);
            let thickness = if entry.active { thick } else { thin };
            // The lane's centre line, from which the bar grows both ways.
            let centre = match (&lane, self.fold, span) {
                (Lane::Pitch(midi), false, Some((low, high))) => {
                    let normal = ((midi - low) / (high - low)).clamp(0.0, 1.0);
                    (normal * value_len.saturating_sub(1) as f32).round() as usize
                }
                _ => {
                    let index = lanes
                        .iter()
                        .position(|candidate| *candidate == lane)
                        .unwrap_or(0);
                    index * lane_size + lane_size / 2
                }
            };
            let mut low = centre.saturating_sub(thickness / 2);
            if thickness % cell_points == 0 {
                // A bar as tall as whole cells sits on cell boundaries: one
                // solid glyph, not two halves astride a seam.
                low = ((low + cell_points / 2) / cell_points * cell_points)
                    .min(value_len.saturating_sub(thickness));
            }
            let high = (low + thickness.saturating_sub(1)).min(value_len.saturating_sub(1));
            let (v0, v1) = (
                value_point(low).min(value_point(high)),
                value_point(low).max(value_point(high)),
            );
            let (onset, release) = (time_point(entry.begin), time_point(entry.end));
            let (mut t0, mut t1) = (onset.min(release), onset.max(release));
            t1 = t1.max(t0 + 1);
            let compressed = t1 - t0 <= event_gap as isize;
            // A gap after each note, so a run of hits reads as hits - taken
            // from the note's end, whichever way time runs, so the onset
            // edge is exact where the playhead crosses it.
            if t1 - t0 > event_gap as isize * if pixel_timing { 2 } else { 1 } {
                if release > onset {
                    t1 -= event_gap as isize;
                } else {
                    t0 += event_gap as isize;
                }
            }
            // Clip after taking the gap from the real release, so a note
            // entering from outside the viewport keeps its sustained body.
            t0 = t0.clamp(0, time_len as isize);
            t1 = t1.clamp(0, time_len as isize);
            if t0 >= t1 {
                continue;
            }
            if glyph_timing && compressed && onset >= 0 && onset < time_len as isize {
                let attack = if release < onset { onset - 1 } else { onset };
                if attack >= t0 && attack < t1 {
                    ticks.push((
                        entry.active,
                        attack as usize / points_across,
                        v0 / points_down..=v1 / points_down,
                        color,
                    ));
                }
            }
            for t in t0..t1 {
                for v in v0..=v1 {
                    if vertical {
                        grid.set(v, t as usize, color);
                    } else {
                        grid.set(t as usize, v, color);
                    }
                }
            }
            if self.labels {
                // strudel.cc: the pattern's `.activeLabel()` while the note
                // sounds, else its `.label()`, else the note name or the
                // sound.
                let named =
                    |label: &Option<String>| label.clone().filter(|label| !label.is_empty());
                let text = entry
                    .active
                    .then(|| named(&entry.event.active_label))
                    .flatten()
                    .or_else(|| named(&entry.event.label))
                    .unwrap_or_else(|| lane.label());
                let (t0, t1) = (t0 as usize, t1 as usize);
                let (cell_x, row, bar_cells) = if vertical {
                    (
                        v0 / points_across,
                        t0 / points_down,
                        v0 / points_across..(v1 + 1).div_ceil(points_across),
                    )
                } else {
                    (
                        t0 / points_across,
                        ((v0 + v1) / 2) / points_down,
                        t0 / points_across..t1.div_ceil(points_across),
                    )
                };
                labelled.push(RollLabel {
                    cell_x,
                    row,
                    bar_cells,
                    text,
                    color,
                });
            }
        }

        // On its side the playhead is a one-point line across the lanes,
        // over the bars, where the falling notes land.
        if vertical {
            let t = time_point(cycle_now);
            if t >= 0 && (t as usize) < time_len {
                for x in 0..width {
                    grid.set(x, t as usize, self.playhead_color);
                }
            }
        }
        grid.paint(buffer, self.background);
        // Sounding hits win when several onsets collapse onto one cell.
        // Labels and the playhead are painted afterwards and keep priority.
        ticks.sort_by_key(|(active, _, _, _)| *active);
        for (_, column, rows, color) in ticks {
            for row in rows {
                if let Some(cell) = buffer.cell_mut((area.x + column as u16, area.y + row as u16)) {
                    cell.set_symbol("|").set_fg(color).set_bg(self.background);
                }
            }
        }

        // Cycle lines: a faint rule where nothing is drawn, never through a
        // note.
        for cycle in begin.floor() as i64..=end.ceil() as i64 {
            let t = time_point(cycle as f64);
            if t < 0 || t as usize >= time_len {
                continue;
            }
            if vertical {
                let cell_y = area.y + (t as usize / points_down) as u16;
                for x in area.x..area.right() {
                    if let Some(cell) = buffer.cell_mut((x, cell_y))
                        && cell.symbol() == " "
                    {
                        cell.set_char('▔');
                        cell.set_fg(theme.grid);
                    }
                }
            } else {
                let cell_x = area.x + (t as usize / points_across) as u16;
                for y in area.y..area.bottom() {
                    if let Some(cell) = buffer.cell_mut((cell_x, y))
                        && cell.symbol() == " "
                    {
                        cell.set_symbol(crate::terminal::symbol("▏"));
                        cell.set_fg(theme.grid);
                    }
                }
            }
        }

        // The label starts in the bar, in the bar's own colour, and runs on
        // past it in that colour when the bar is shorter than the word -
        // the way the browser writes it over the rectangle.
        for label in labelled {
            let y = area.y + label.row as u16;
            let room = usize::from(area.width).saturating_sub(label.cell_x);
            if y >= area.bottom() || room == 0 {
                continue;
            }
            let x = area.x + label.cell_x as u16;
            uncover(buffer, area, x, y);
            let style = Style::default()
                .fg(label.color)
                .add_modifier(Modifier::BOLD);
            let (end, _) = buffer.set_stringn(x, y, &label.text, room, style);
            for x in x..end {
                if label.bar_cells.contains(&usize::from(x - area.x))
                    && let Some(cell) = buffer.cell_mut((x, y))
                {
                    cell.set_fg(readable_over(label.color, theme));
                    cell.set_bg(label.color);
                }
            }
        }

        // The playhead stays put while the music moves under it. It is drawn
        // over the painted cells as a thin glyph line: on the point canvas it
        // shares cells with the note bars and loses the colour vote where it
        // crosses one, which cuts the line.
        if !vertical {
            let playhead_x = time_point(cycle_now);
            if playhead_x >= 0 && (playhead_x as usize) < time_len {
                let cell_x = area.x + (playhead_x as usize / points_across) as u16;
                for y in area.y..area.bottom() {
                    uncover(buffer, area, cell_x, y);
                    if let Some(cell) = buffer.cell_mut((cell_x, y)) {
                        cell.set_symbol(crate::terminal::symbol("▏"));
                        cell.set_fg(self.playhead_color);
                    }
                }
            }
        }
    }
}

/// Blank the character left of a cell when it is two cells wide: it would
/// hide what is written into the cell.
fn uncover(buffer: &mut Buffer, area: Rect, x: u16, y: u16) {
    if x > area.x
        && let Some(cell) = buffer.cell_mut((x - 1, y))
        && cell.symbol().width() > 1
    {
        cell.set_symbol(" ");
    }
}

/// The pitch range when the roll is not folded.
///
/// strudel.cc pins it to `minMidi`..`maxMidi` (10..90) unless `autorange`
/// is set. A pane a few rows tall cannot spread eighty semitones, so when
/// none of the three is named the range follows the notes on screen;
/// naming `minMidi`, `maxMidi` or `autorange: 0` pins it as on strudel.cc.
pub(super) fn pitch_span(pitches: &[f32], options: &VisualOptions) -> Option<(f32, f32)> {
    if pitches.is_empty() {
        return None;
    }
    let autorange = options.flag("autorange");
    let pinned = autorange == Some(false)
        || options.number("minmidi").is_some()
        || options.number("maxmidi").is_some();
    if pinned && autorange != Some(true) {
        let low = options.number("minmidi").unwrap_or(10.0) as f32;
        let high = options.number("maxmidi").unwrap_or(90.0) as f32;
        if high > low {
            return Some((low, high));
        }
    }
    let mut sorted = pitches.to_vec();
    sorted.sort_by(f32::total_cmp);
    let (low, high) = (sorted[0], sorted[sorted.len() - 1]);
    if high - low >= 1.0 {
        Some((low - 2.0, high + 2.0))
    } else {
        Some((low - 12.0, low + 12.0))
    }
}

/// The spiral, as strudel.cc draws it: an Archimedean spiral of `stretch`
/// turns per cycle with the present sitting `inset` cycles out from the
/// centre. What has already played winds inward, what is about to play
/// lies outside, and every event is an arc along the track - its own
/// colour while it sounds, the `inactiveColor` before and after unless
/// `colorizeInactive`, and fading with its distance from now (`fade`).
/// With `steady` the track turns under a playhead that stays put; `steady:
/// 0` orbits the playhead over a still track. A legend beside the spiral
/// names the events sounding right now, because a two-dot arc cannot.
pub(super) struct Spiral<'a, 'b> {
    request: &'a VisualRequest<'b>,
    /// Turns per cycle.
    stretch: f64,
    /// Cycles from the centre to the playhead.
    inset: f64,
    /// How much of the clock's rotation the track follows: 1 keeps every
    /// event where it was drawn, 0 keeps the playhead where it is.
    steady: f64,
    fade: bool,
    /// Cycles taken off the end of every arc.
    padding: f64,
    active_color: Option<Color>,
    inactive_color: Option<Color>,
    colorize_inactive: bool,
    playhead_color: Color,
}

/// Cycles of upcoming music drawn outside the playhead - strudel.cc's
/// draw window, which also bounds the fade.
const SPIRAL_LOOKAHEAD_CYCLES: f64 = 2.0;

impl<'a, 'b> Spiral<'a, 'b> {
    fn new(request: &'a VisualRequest<'b>) -> Self {
        let options = request.options;
        Self {
            request,
            stretch: options.number("stretch").unwrap_or(1.0).clamp(0.1, 4.0),
            inset: options.number("inset").unwrap_or(3.0).clamp(0.5, 12.0),
            steady: options
                .number("steady")
                .or_else(|| options.flag("steady").map(f64::from))
                .unwrap_or(1.0)
                .clamp(-4.0, 4.0),
            fade: options.flag("fade").unwrap_or(true),
            padding: options.number("padding").unwrap_or(0.0).clamp(0.0, 1.0),
            active_color: options.color("activecolor"),
            inactive_color: options.color("inactivecolor"),
            colorize_inactive: options.flag("colorizeinactive").unwrap_or(false),
            playhead_color: options
                .color("playheadcolor")
                .unwrap_or(request.theme.playhead),
        }
    }
}

impl Widget for Spiral<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let state = self.request.state;
        let theme = self.request.theme;
        let Some((now_seconds, cycle_now, _)) = state.current_clock() else {
            note(self.request, buffer, area, "waiting for the first beat");
            return;
        };
        let mut grid = Canvas::lines(area);
        let (width, height) = (grid.width(), grid.height());
        if width < 8 || height < 8 {
            return;
        }
        // A Braille cell is twice as tall as it is wide, so a round spiral
        // spans equal numbers of dots in both directions.
        let side = width.min(height);
        let centre = (side as f64 / 2.0, height as f64 / 2.0);
        let radius_max = side as f64 / 2.0 - 1.0;
        let total_turns = (self.inset + SPIRAL_LOOKAHEAD_CYCLES) * self.stretch;
        // strudel.cc: `rotate = steady * time`, in cycles, then stretched.
        let rotation = self.steady * cycle_now * self.stretch;
        let turn_of = |cycle: f64| (cycle - cycle_now + self.inset) * self.stretch;
        let point_at = |turn: f64, offset: f64| {
            let radius = (radius_max * turn / total_turns + offset).max(0.0);
            let angle = std::f64::consts::TAU * (turn + rotation) - std::f64::consts::FRAC_PI_2;
            (
                (centre.0 + radius * angle.cos()).round() as isize,
                (centre.1 + radius * angle.sin()).round() as isize,
            )
        };

        // The track, as a sparse dotted guide so the events stay legible.
        let steps = (total_turns * 48.0) as usize;
        for step in (0..=steps).step_by(2) {
            let (x, y) = point_at(total_turns * step as f64 / steps as f64, 0.0);
            if x >= 0 && y >= 0 {
                grid.set(x as usize, y as usize, theme.grid);
            }
        }

        let begin = cycle_now - self.inset;
        let end = cycle_now + SPIRAL_LOOKAHEAD_CYCLES;
        let mut placed = placed_events(state, self.request.slot, begin, end, now_seconds);
        // Later events draw over earlier ones, and sounding ones over both.
        placed.sort_by(|left, right| {
            left.active
                .cmp(&right.active)
                .then(left.begin.total_cmp(&right.begin))
        });
        let ring = radius_max / total_turns;
        let thickness = (ring * 0.3).clamp(1.0, 3.0) as isize;
        for entry in &placed {
            let named = self.request.event_color(entry.event);
            let own = named.or(self.active_color).unwrap_or(theme.event);
            let color = if entry.active {
                brighten(own)
            } else if self.colorize_inactive {
                dim(own, theme)
            } else {
                dim(self.inactive_color.unwrap_or(theme.event_inactive), theme)
            };
            // strudel.cc fades an arc to nothing two cycles from now.
            let opacity = if self.fade {
                1.0 - ((entry.begin - cycle_now).abs() / SPIRAL_LOOKAHEAD_CYCLES) as f32
            } else {
                1.0
            };
            if opacity <= 0.0 {
                continue;
            }
            let color = if opacity >= 0.999 {
                color
            } else {
                wash(self.request.background, color, opacity)
            };
            // `entry.end` already reflects `duration` and `clip`/`legato`.
            let clipped_end = entry.end - self.padding;
            let from = turn_of(entry.begin).clamp(0.0, total_turns);
            let to = turn_of(clipped_end)
                .clamp(0.0, total_turns)
                .max(from + 1.0 / 96.0);
            let arc_steps = (((to - from) * 96.0).ceil() as usize).clamp(1, 512);
            for layer in -thickness / 2..=thickness / 2 {
                let mut previous: Option<(isize, isize)> = None;
                for step in 0..=arc_steps {
                    let turn = from + (to - from) * step as f64 / arc_steps as f64;
                    let point = point_at(turn, layer as f64);
                    match previous {
                        Some(last) => grid.line(last, point, color),
                        None if point.0 >= 0 && point.1 >= 0 => {
                            grid.set(point.0 as usize, point.1 as usize, color);
                        }
                        None => {}
                    }
                    previous = Some(point);
                }
            }
        }

        // The playhead crosses the track where the present is - a tick
        // across it rather than strudel.cc's short dash along it, which at
        // Braille size would be two dots.
        let playhead_turn = self.inset * self.stretch;
        let reach = (ring * 0.45).clamp(2.0, 6.0);
        grid.line(
            point_at(playhead_turn, -reach),
            point_at(playhead_turn, reach),
            self.playhead_color,
        );
        grid.paint(buffer, self.request.background);

        let legend_x = area.x.saturating_add((side / 2) as u16 + 1);
        render_now_playing(
            buffer,
            Rect::new(
                legend_x,
                area.y,
                area.right().saturating_sub(legend_x),
                area.height,
            ),
            placed
                .iter()
                .rev()
                .filter(|entry| entry.active)
                .map(|entry| {
                    (
                        Lane::of(entry.event).label(),
                        brighten(
                            self.request
                                .event_color(entry.event)
                                .or(self.active_color)
                                .unwrap_or(theme.event),
                        ),
                    )
                }),
            theme,
        );
    }
}

/// A column of labels naming what is sounding now, drawn to the right of a
/// round widget. Duplicates collapse so a four-voice chord of the same
/// sample is one line.
fn render_now_playing(
    buffer: &mut Buffer,
    area: Rect,
    entries: impl Iterator<Item = (String, Color)>,
    theme: &Theme,
) {
    if area.width < 3 || area.height == 0 {
        return;
    }
    let mut seen = Vec::<String>::new();
    let mut y = area.y;
    for (label, color) in entries {
        if label.is_empty() || seen.contains(&label) {
            continue;
        }
        if y >= area.bottom() {
            break;
        }
        buffer.set_stringn(
            area.x,
            y,
            format!("{} {label}", crate::terminal::symbol("▸")),
            usize::from(area.width),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        );
        seen.push(label);
        y += 1;
    }
    if seen.is_empty() {
        buffer.set_stringn(
            area.x,
            area.y,
            "▹ -",
            usize::from(area.width),
            Style::default().fg(theme.muted),
        );
    }
}

/// The events of one pattern as text, as `print()` logs them: each with its
/// time and values, the newest on the last line. The area sets how many
/// events show.
fn render_print(request: &VisualRequest<'_>, area: Rect, buffer: &mut Buffer) {
    let digits = |name, default| {
        request
            .options
            .number(name)
            .filter(|digits| digits.is_finite())
            .map_or(default, |digits| digits as u32)
    };
    let format = rustel_core::PrintFormat::new(
        1,
        digits("round", rustel_core::PrintFormat::DEFAULT_ROUND),
        digits("padding", rustel_core::PrintFormat::DEFAULT_PADDING),
    );
    let now = request.state.current_clock().map(|(seconds, _, _)| seconds);
    let mut sounded = request
        .state
        .events()
        .filter(|event| {
            request
                .slot
                .is_none_or(|slot| event.ui_visuals & (1_u64 << slot) != 0)
        })
        .filter(|event| !is_preview(event) && now.is_some_and(|now| event.target_time <= now))
        .filter_map(|event| Some((onset_cycle(event)?, event)))
        .collect::<Vec<_>>();
    if sounded.is_empty() {
        note(request, buffer, area, "waiting for the first event");
        return;
    }
    sounded.sort_by(|(_, a), (_, b)| a.target_time.total_cmp(&b.target_time));
    let first = sounded.len().saturating_sub(usize::from(area.height));
    for (y, (begin, event)) in (area.y..).zip(&sounded[first..]) {
        let color = request
            .event_color(event)
            .unwrap_or(request.theme.foreground);
        buffer.set_stringn(
            area.x,
            y,
            format.entry(*begin, event.value.as_deref().unwrap_or_default()),
            usize::from(area.width),
            Style::default().fg(color),
        );
    }
}

/// The pitch wheel: one octave folded onto a clock face, as strudel.cc
/// draws it. The `root` (a frequency in Hz, or a note name) sits at twelve
/// o'clock, pitch rises clockwise, and each of the `edo` divisions of the
/// octave is a dot. A sounding note is a disc at its place on the rim
/// (`hapcircles`) with, in `mode: 'flake'`, a hand from the centre to it -
/// or, in `mode: 'polygon'`, the sounding notes joined into a shape. There
/// is no outer ring unless `circle` asks for one. The note names sit
/// beside the wheel.
pub(super) struct PitchWheel<'a, 'b> {
    request: &'a VisualRequest<'b>,
    edo: usize,
    /// The frequency at twelve o'clock.
    root_hz: f64,
    hands: bool,
    polygon: bool,
    discs: bool,
    ring: bool,
}

impl<'a, 'b> PitchWheel<'a, 'b> {
    fn new(request: &'a VisualRequest<'b>) -> Self {
        let options = request.options;
        // strudel.cc's root is `midiToFreq(36)`: a C.
        let c2 = 440.0 * 2f64.powf((36.0 - 69.0) / 12.0);
        let root_hz = options
            .number("root")
            .filter(|hertz| hertz.is_finite() && *hertz > 0.0)
            .or_else(|| {
                options
                    .text("root")
                    .and_then(note_to_midi)
                    .map(|class| 440.0 * 2f64.powf((class + 36.0 - 69.0) / 12.0))
            })
            .unwrap_or(c2);
        let mode = options.text("mode").unwrap_or("flake");
        Self {
            request,
            edo: options.number("edo").unwrap_or(12.0).clamp(0.0, 96.0) as usize,
            root_hz,
            hands: mode == "flake",
            polygon: mode == "polygon",
            discs: options.flag("hapcircles").unwrap_or(true),
            ring: options.flag("circle").unwrap_or(false),
        }
    }
}

impl Widget for PitchWheel<'_, '_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        let state = self.request.state;
        let theme = self.request.theme;
        let Some((now_seconds, _, _)) = state.current_clock() else {
            note(self.request, buffer, area, "waiting for the first beat");
            return;
        };
        let mut grid = Canvas::lines(area);
        let (width, height) = (grid.width(), grid.height());
        if width < 8 || height < 8 {
            return;
        }
        let in_slot = |event: &&UiScheduledEvent| {
            self.request
                .slot
                .is_none_or(|slot| event.ui_visuals & (1_u64 << slot) != 0)
        };
        // strudel.cc reads the tuning `edoScale` wrote on the haps over the
        // widget's own options: a sounding note's first, else the latest.
        let scale = state
            .events()
            .filter(in_slot)
            .filter(|event| event.scale.is_some() && is_active(event, now_seconds))
            .last()
            .or_else(|| {
                state
                    .events()
                    .filter(in_slot)
                    .filter(|event| event.scale.is_some())
                    .last()
            })
            .and_then(|event| event.scale.as_ref());
        let edo = scale
            .map(|scale| usize::from(scale.edo).clamp(1, 96))
            .unwrap_or(self.edo);
        let root_hz = scale
            .map(|scale| f64::from(scale.root_hz))
            .filter(|hertz| hertz.is_finite() && *hertz > 0.0)
            .unwrap_or(self.root_hz);
        // Where a frequency sits on the wheel, in turns clockwise from the
        // root: strudel.cc's `freq2angle`, the octave fraction of the ratio.
        let turn_of = |hertz: f64| (hertz / root_hz).log2().rem_euclid(1.0);
        let in_scale = |division: usize| {
            scale.is_none_or(|scale| {
                u16::try_from(division)
                    .is_ok_and(|division| scale.degree_indexes.contains(&division))
            })
        };
        let side = width.min(height);
        // The wheel sits at the left of its row, with the labels beside it,
        // rather than floating in the middle of an otherwise empty band.
        let centre = (side as f64 / 2.0, height as f64 / 2.0);
        let radius = side as f64 / 2.0 - 3.0;
        let angle_of = |turn: f64| std::f64::consts::TAU * turn - std::f64::consts::FRAC_PI_2;
        let point_at = |angle: f64, radius: f64| {
            (
                (centre.0 + radius * angle.cos()).round() as isize,
                (centre.1 + radius * angle.sin()).round() as isize,
            )
        };

        if self.ring {
            let steps = ((radius * std::f64::consts::TAU * 1.5).ceil() as usize).max(8);
            for step in 0..steps {
                let (x, y) = point_at(angle_of(step as f64 / steps as f64), radius);
                if x >= 0 && y >= 0 {
                    grid.set(x as usize, y as usize, theme.grid);
                }
            }
        }
        // The hour marks, one per division of the octave - faint for the
        // divisions the event's scale leaves out, as on strudel.cc.
        let faint = wash(self.request.background, theme.grid, 0.15);
        for division in 0..edo {
            let (x, y) = point_at(angle_of(division as f64 / edo as f64), radius);
            if x >= 0 && y >= 0 {
                let color = if in_scale(division) {
                    theme.grid
                } else {
                    faint
                };
                grid.set(x as usize, y as usize, color);
            }
        }
        // Twelve o'clock is the root, and gets a slightly larger mark.
        if edo > 0 {
            grid.disc(point_at(angle_of(0.0), radius), 1, theme.rule);
        }

        let mut sounding = Vec::<(f64, String, Color)>::new();
        for event in state.events().filter(in_slot) {
            let Some(hertz) = event
                .frequency_hz
                .filter(|value| value.is_finite() && *value > 0.0)
            else {
                continue;
            };
            if !is_active(event, now_seconds) {
                continue;
            }
            let turn = turn_of(f64::from(hertz));
            let own = brighten(self.request.event_color(event).unwrap_or(theme.event));
            let alpha = gain_alpha(event);
            let color = if alpha >= 0.999 {
                own
            } else {
                wash(self.request.background, own, alpha)
            };
            // The scale's name for the note's degree, beside its name.
            let interval = scale.and_then(|scale| {
                let degree = ((turn * edo as f64).round() as usize) % edo;
                scale
                    .degree_indexes
                    .iter()
                    .position(|index| usize::from(*index) == degree)
                    .and_then(|position| scale.interval_labels.get(position))
                    .filter(|label| !label.is_empty())
            });
            let name = match interval {
                Some(interval) => format!("{} {interval}", note_name(frequency_to_midi(hertz))),
                None => note_name(frequency_to_midi(hertz)),
            };
            sounding.push((turn, name, color));
        }
        for (turn, _, color) in &sounding {
            let angle = angle_of(*turn);
            if self.hands {
                grid.line(
                    point_at(angle, 0.0),
                    point_at(angle, radius - 2.0),
                    dim(*color, theme),
                );
            }
            if self.discs {
                grid.disc(point_at(angle, radius), 2, *color);
            }
        }
        if self.polygon && sounding.len() >= 2 {
            let mut shape = sounding.clone();
            shape.sort_by(|left, right| left.0.total_cmp(&right.0));
            for index in 0..shape.len() {
                let (turn, _, color) = &shape[index];
                let (next_turn, _, _) = &shape[(index + 1) % shape.len()];
                grid.line(
                    point_at(angle_of(*turn), radius),
                    point_at(angle_of(*next_turn), radius),
                    *color,
                );
            }
        }
        grid.paint(buffer, self.request.background);

        let legend_x = area.x.saturating_add((side / 2) as u16 + 1);
        let legend = Rect::new(
            legend_x,
            area.y,
            area.right().saturating_sub(legend_x),
            area.height,
        );
        render_now_playing(
            buffer,
            legend,
            sounding
                .iter()
                .map(|(_, name, color)| (name.clone(), *color)),
            theme,
        );
        if edo != 12 && legend.height > 1 {
            buffer.set_stringn(
                legend.x,
                legend.bottom() - 1,
                format!("{edo} edo"),
                usize::from(legend.width),
                Style::default().fg(theme.muted),
            );
        }
    }
}
