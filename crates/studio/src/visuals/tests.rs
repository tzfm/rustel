use super::Raster;
use crate::engine::ClockStatus;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

/// A pixel canvas over a big pane is millions of points, every one of
/// them rasterised, compressed and pushed through the terminal on
/// every frame. Past the budget the raster coarsens and the terminal
/// scales the picture back into the cells it named.
#[test]
fn a_pixel_canvas_stays_inside_its_budget() {
    let fine = Raster::Pixels {
        cell_width: 18,
        cell_height: 36,
    };
    let small = Rect::new(0, 0, 20, 8);
    assert_eq!(fine.within_budget(small), fine, "a small pane is untouched");
    let pane = Rect::new(0, 0, 200, 60);
    let coarse = fine.within_budget(pane);
    assert_ne!(coarse, fine, "a whole-screen pane is coarsened");
    let budget = crate::graphics::canvas_budget();
    let (across, down) = coarse.points_per_cell();
    let points = (usize::from(pane.width) * across * usize::from(pane.height) * down) as u64;
    assert!(points <= budget, "{points} points is over the budget");
    assert!(
        points * 2 > budget,
        "{points} points gives up more than it had to"
    );
    // The glyph rasters are already coarse; the budget is not theirs.
    for raster in [
        Raster::HalfBlocks,
        Raster::HorizontalHalfBlocks,
        Raster::Sextants,
        Raster::Braille,
    ] {
        assert_eq!(raster.within_budget(pane), raster);
    }
}

#[test]
fn a_canvas_rasterises_the_same_points_four_ways() {
    let area = Rect::new(0, 0, 2, 1);
    // Half blocks: top point lit in column 0.
    let mut canvas = Canvas::with_raster(area, Raster::HalfBlocks);
    assert_eq!((canvas.width(), canvas.height()), (2, 2));
    canvas.set(0, 0, Color::Red);
    let mut buffer = Buffer::empty(area);
    canvas.paint(&mut buffer, Color::Black);
    assert_eq!(buffer.cell((0, 0)).unwrap().symbol(), "▀");
    // Sextants: 2×3 per cell; the left column lit is `▌`, one corner a
    // glyph from the legacy-computing block.
    let mut canvas = Canvas::with_raster(area, Raster::Sextants);
    assert_eq!((canvas.width(), canvas.height()), (4, 3));
    canvas.column(0, 0, 2, Color::Red);
    canvas.set(2, 0, Color::Blue);
    let mut buffer = Buffer::empty(area);
    canvas.paint(&mut buffer, Color::Black);
    assert_eq!(buffer.cell((0, 0)).unwrap().symbol(), "▌");
    assert_eq!(buffer.cell((1, 0)).unwrap().symbol(), "\u{1FB00}");
    assert_eq!(sextant(0b111111), '█');
    assert_eq!(sextant(0b101010), '▐');
    assert_eq!(sextant(0b000011), '\u{1FB02}');
    assert_eq!(sextant(0b111110), '\u{1FB3B}');
    // Braille: 2×4 dots, one colour per cell.
    let mut canvas = Canvas::with_raster(area, Raster::Braille);
    assert_eq!((canvas.width(), canvas.height()), (4, 4));
    canvas.set(0, 0, Color::Green);
    let mut buffer = Buffer::empty(area);
    canvas.paint(&mut buffer, Color::Black);
    assert_eq!(buffer.cell((0, 0)).unwrap().symbol(), "⠁");
    assert_eq!(buffer.cell((1, 0)).unwrap().symbol(), " ");
    // Pixels: nothing in the buffer, an image for the frame.
    let _ = super::super::graphics::take_images();
    let mut canvas = Canvas::with_raster(
        area,
        Raster::Pixels {
            cell_width: 3,
            cell_height: 2,
        },
    );
    assert_eq!((canvas.width(), canvas.height()), (6, 2));
    canvas.set(5, 1, Color::Rgb(1, 2, 3));
    let mut buffer = Buffer::empty(area);
    canvas.paint(&mut buffer, Color::Black);
    assert_eq!(buffer.cell((1, 0)).unwrap().symbol(), " ");
    let images = super::super::graphics::take_images();
    assert_eq!(images.len(), 1);
    assert_eq!((images[0].width, images[0].height), (6, 2));
    assert_eq!(&images[0].rgba[(6 + 5) * 4..], &[1, 2, 3, 255]);
    assert_eq!(&images[0].rgba[..4], &[0, 0, 0, 0]);
}

use super::*;
use rustel_runtime::ui_analysis::{UI_SCOPE_SAMPLES, UI_SPECTRUM_BINS};

fn theme() -> Theme {
    Theme::built_in_default()
}

fn event(onset_id: u64, begin: &str, end: &str, target_time: f64) -> UiScheduledEvent {
    let duration_seconds = match (parse_fraction(begin), parse_fraction(end)) {
        (Some(start), Some(stop)) if stop >= start => stop - start,
        _ => 0.5,
    };
    UiScheduledEvent {
        onset_id,
        generation: 1,
        whole_begin: begin.to_owned(),
        whole_end: end.to_owned(),
        part_begin: begin.to_owned(),
        part_end: end.to_owned(),
        target_time,
        duration_seconds,
        value: Some("bd".to_owned()),
        color: None,
        label: Some("bd".to_owned()),
        active_label: None,
        theme: None,
        group_update: false,
        scale: None,
        frequency_hz: None,
        gain: Some(1.0),
        sample: None,
        lane: None,
        score_part: None,
        sound: None,
        ui_visuals: 0,
        context: vec![(0, 4)],
    }
}

/// A mark lets go over the fade after its event: half a second past
/// the end it is halfway gone through a one-second fade, gone through
/// a shorter one, and never there with none.
#[test]
fn a_mark_fades_after_its_event() {
    let gone = event(1, "0/1", "1/2", 9.0);
    let state = playing("$: s(\"bd\")", vec![gone], 0.0);
    assert!(
        state.active_marks(Color::White).is_empty(),
        "ended half a second ago"
    );
    assert!(state.fading_marks(Color::White, 0.4).is_empty());
    let marks = state.fading_marks(Color::White, 1.0);
    assert_eq!(marks.len(), 1);
    assert!(
        (0.3..=0.6).contains(&marks[0].strength),
        "halfway through the fade: {}",
        marks[0].strength
    );
    assert_eq!((marks[0].from, marks[0].to), (0, 4));
    let sounding = event(2, "0/1", "1/2", 10.0);
    let state = playing("$: s(\"bd\")", vec![sounding], 0.0);
    assert_eq!(state.fading_marks(Color::White, 1.0)[0].strength, 1.0);
}

#[test]
fn timeline_visuals_select_only_events_tagged_for_their_receiver() {
    let mut first = event(1, "0/1", "1/2", 10.0);
    first.ui_visuals = 1_u64 << 0;
    let mut second = event(2, "0/1", "1/2", 10.0);
    second.ui_visuals = 1_u64 << 1;
    let state = playing(
        "stack(s('bd')._spiral(), s('sd')._pianoroll())",
        vec![first, second],
        0.0,
    );

    let selected = placed_events(&state, Some(1), 0.0, 1.0, 10.0);
    assert_eq!(
        selected
            .iter()
            .map(|placed| placed.event.onset_id)
            .collect::<Vec<_>>(),
        vec![2]
    );
    assert_eq!(
        placed_events(&state, None, 0.0, 1.0, 10.0)
            .iter()
            .map(|placed| placed.event.onset_id)
            .collect::<Vec<_>>(),
        vec![1, 2],
        "an all(...) timeline must remain global"
    );
}

/// A running state whose clock is anchored at cycle `cycle`, carrying
/// `events`.
impl VisualState {
    /// A look-ahead said to cover everything: what the engine sends
    /// while nothing has been redrawn behind the playhead.
    fn install_preview_from_zero(&mut self, batch: UiEventBatch) -> bool {
        self.install_preview(batch, 0.0)
    }
}

/// A preview batch of `events`, as the engine's look-ahead would send
/// it, on the same clock the tests' real batches use.
fn preview_batch(state: &VisualState, events: Vec<UiScheduledEvent>) -> UiEventBatch {
    let revision = state.layout().expect("layout").source_revision.clone();
    UiEventBatch::new(10.0, 0.0, 1.0, 1, revision, events, 0).expect("batch")
}

/// The engine looks ahead of the audio and sends previews of the notes
/// to come: the roll draws them, silent, beyond the real ones; each
/// preview replaces the last; the real trace of a previewed onset
/// retires it; a preview never highlights the source, never sounds,
/// and goes with the timeline it belongs to.
#[test]
fn a_preview_draws_ahead_is_replaced_retired_by_its_real_onset_and_never_sounds() {
    let real = event(1, "0/1", "1/2", 10.0);
    let mut state = playing("$: s(\"bd\")._pianoroll()", vec![real], 0.0);
    let coming = |onset_id: u64, begin: &str, end: &str| {
        let mut event = event(onset_id, begin, end, 10.0);
        event.value = Some("hh".to_owned());
        event.label = Some("hh".to_owned());
        event
    };
    // Its target_time says "now", so only its being a preview keeps it
    // from sounding.
    assert!(state.install_preview_from_zero(preview_batch(&state, vec![coming(0, "1/1", "3/2")])));
    assert_eq!(state.events().count(), 2);
    assert_eq!(state.events().filter(|event| is_preview(event)).count(), 1);
    let text = rows(&draw(
        "pianoroll",
        "{cycles: 2, playhead: 0.25}",
        &state,
        Rect::new(0, 0, 40, 4),
    ));
    let glyphs_at = |from: usize, to: usize, pick: fn(char) -> bool| {
        text.lines()
            .flat_map(|line| line.chars().skip(from).take(to - from).collect::<Vec<_>>())
            .filter(|glyph| pick(*glyph))
            .count()
    };
    assert!(
        glyphs_at(10, 20, |g| g == '█') > 0,
        "the real note sounds:\n{text}"
    );
    assert!(
        glyphs_at(30, 40, |g| matches!(g, '▀' | '▄')) > 0,
        "the preview is drawn ahead, as a stroke:\n{text}"
    );
    assert_eq!(
        glyphs_at(30, 40, |g| g == '█'),
        0,
        "a preview never fills its lane:\n{text}"
    );
    let marks = state.active_marks(Color::White);
    assert_eq!(marks.len(), 1, "only the real note highlights the source");
    assert!(
        marks
            .iter()
            .all(|mark| mark.onset_id & PREVIEW_ONSET_FLAG == 0)
    );

    // The next look-ahead replaces the last.
    assert!(state.install_preview_from_zero(preview_batch(&state, vec![coming(0, "2/1", "5/2")])));
    assert_eq!(state.events().count(), 2);
    assert!(state.events().any(|event| event.whole_begin == "2/1"));
    assert!(!state.events().any(|event| event.whole_begin == "1/1"));

    // The real trace of the previewed onset arrives: no duplicate.
    let revision = state.layout().expect("layout").source_revision.clone();
    let mut queued = coming(2, "2/1", "5/2");
    queued.target_time = 12.0;
    assert!(state.install_batch(
        UiEventBatch::new(10.0, 0.0, 1.0, 1, revision.clone(), vec![queued], 0).expect("batch")
    ));
    assert_eq!(state.events().count(), 2);
    assert_eq!(state.events().filter(|event| is_preview(event)).count(), 0);

    // A preview of an onset already queued is not taken at all.
    assert!(state.install_preview_from_zero(preview_batch(&state, vec![coming(0, "2/1", "5/2")])));
    assert_eq!(state.events().count(), 2);

    // A stop leaves the picture where it was, what was coming included;
    // the next start clears the look-ahead, as does a change of source.
    // The real events stay through both.
    assert!(state.install_preview_from_zero(preview_batch(&state, vec![coming(0, "3/1", "7/2")])));
    assert_eq!(state.events().filter(|event| is_preview(event)).count(), 1);
    state.stop();
    assert_eq!(
        state.events().filter(|event| is_preview(event)).count(),
        1,
        "the look-ahead stays on the frozen picture"
    );
    state.start();
    assert_eq!(state.events().filter(|event| is_preview(event)).count(), 0);
    assert_eq!(
        state.events().count(),
        2,
        "the real events stay in the picture"
    );
    state.start();
    assert!(
        state.install_batch(
            UiEventBatch::new(
                10.0,
                0.0,
                1.0,
                1,
                revision,
                vec![event(3, "0/1", "1/2", 10.0)],
                0
            )
            .expect("batch")
        )
    );
    assert!(state.install_preview_from_zero(preview_batch(&state, vec![coming(0, "3/1", "7/2")])));
    // The two that were there plus the new batch's own pair: the
    // picture stays until a new layout replaces it, below.
    assert_eq!(state.events().count(), 4);
    state.install_layout(
        rustel_runtime::ui_events::visual_layout("$: s(\"sd\")._pianoroll()", 1).expect("layout"),
    );
    assert_eq!(
        state.events().count(),
        0,
        "a new score starts with an empty timeline"
    );
}

/// strudel.cc's `activeLabel` names a note while it sounds; `label` the
/// rest of the time.
#[test]
fn the_roll_writes_the_active_label_only_while_the_note_sounds() {
    let mut sounding = event(1, "0/1", "1/2", 10.0);
    sounding.frequency_hz = Some(261.6);
    sounding.label = Some("a".to_owned());
    sounding.active_label = Some("!".to_owned());
    let mut later = event(2, "1/2", "1/1", 12.0);
    later.frequency_hz = Some(392.0);
    later.label = Some("b".to_owned());
    later.active_label = Some("?".to_owned());
    let state = playing(
        "$: note(\"c4 g4\")._pianoroll()",
        vec![sounding, later],
        0.25,
    );
    let text = rows(&draw(
        "pianoroll",
        "{cycles: 1, playhead: 0.25, labels: 1}",
        &state,
        Rect::new(0, 0, 40, 4),
    ));
    assert!(text.contains('!') && text.contains('b'), "{text}");
    assert!(!text.contains('a') && !text.contains('?'), "{text}");
}

/// A character two cells wide takes two cells of the roll, and one that
/// does not fit at the right edge is left out.
#[test]
fn a_wide_label_keeps_to_the_cells_of_the_roll() {
    let labelled = |sequence, begin, end, seconds| {
        let mut note = event(sequence, begin, end, seconds);
        note.label = Some("鐘声".to_owned());
        note
    };
    let state = playing(
        "$: s(\"bd\")._pianoroll()",
        vec![
            labelled(1, "0/1", "1/2", 10.0),
            labelled(2, "15/16", "1/1", 13.75),
        ],
        0.25,
    );
    let picture = draw(
        "pianoroll",
        "{cycles: 1, playhead: 0.25, labels: 1}",
        &state,
        Rect::new(0, 0, 40, 1),
    );
    let cell = |x| picture.cell((x, 0)).unwrap().symbol();
    assert_eq!([0, 1, 2, 3].map(cell), ["鐘", " ", "声", " "]);
    assert_eq!([37, 38].map(cell), ["鐘", " "]);
    assert_ne!(cell(39), "声");
}

/// An event ahead of the clock waits its turn, and the newest event
/// that sounded is on the last line.
#[test]
fn print_lists_the_newest_events_that_have_sounded() {
    let events = [
        ("0/1", "1/4"),
        ("1/4", "1/2"),
        ("1/2", "3/4"),
        ("3/4", "1/1"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (begin, end))| {
        let mut event = event(index as u64 + 1, begin, end, 9.0 + index as f64 * 0.4);
        event.value = Some(format!("s:hit{index}"));
        event
    })
    .chain([event(9, "2/1", "3/1", 60.0)])
    .collect();
    let state = playing("$: s(\"bd\")._print()", events, 1.0);
    let area = Rect::new(0, 0, 24, 2);
    let text = |options| rows(&draw("print", options, &state, area));
    assert_eq!(
        text("").lines().map(str::trim_end).collect::<Vec<_>>(),
        ["0.25    : s:hit1", "0.5     : s:hit2"]
    );
    assert!(text("{round: 1, padding: 1}").starts_with("0.3: s:hit1"));
}

/// The tuning `edoScale` wrote on the notes wins over the widget's
/// options: its divisions and root draw the wheel, the divisions the
/// scale leaves out are faint, and a sounding note is named with its
/// interval.
#[test]
fn the_pitch_wheel_draws_the_events_scale_faint_where_the_scale_is_not() {
    let theme = theme();
    let scale = rustel_runtime::ui_events::UiEdoScale {
        edo: 12,
        root_hz: 261.63,
        degree_indexes: vec![0, 2, 4, 5, 7, 9, 11],
        interval_labels: ["P1", "M2", "M3", "P4", "P5", "M6", "M7"]
            .iter()
            .map(|label| (*label).to_owned())
            .collect(),
    };
    let chord = [261.63, 329.63, 392.0]
        .iter()
        .enumerate()
        .map(|(index, hertz)| {
            let mut note = pitched(index as u64 + 1, "0/1", "1/1", *hertz, 10.0);
            note.scale = Some(scale.clone());
            note
        })
        .collect();
    let state = playing("$: note(\"c4 e4 g4\")._pitchwheel()", chord, 0.0);
    let area = Rect::new(0, 0, 60, 12);
    // Options that would draw a five-division wheel rooted on A.
    let picture = draw("pitchwheel", "{edo: 5, root: 440}", &state, area);
    let faint = wash(theme.background, theme.grid, 0.15);
    assert!(
        cells_in(&picture, faint).len() >= 3,
        "the five divisions outside C major are faint:\n{}",
        rows(&picture)
    );
    assert!(
        !cells_in(&picture, theme.grid).is_empty(),
        "the scale's own marks stay"
    );
    let text = rows(&picture);
    assert!(
        !text.contains("edo"),
        "twelve divisions, from the event:\n{text}"
    );
    assert!(text.contains("C4 P1") && text.contains("G4 P5"), "{text}");
    // Without a scale on the events the options decide.
    let plain = playing(
        "$: note(\"c4 e4 g4\")._pitchwheel()",
        [261.63, 329.63, 392.0]
            .iter()
            .enumerate()
            .map(|(index, hertz)| pitched(index as u64 + 1, "0/1", "1/1", *hertz, 10.0))
            .collect(),
        0.0,
    );
    let picture = draw("pitchwheel", "{edo: 5, root: 440}", &plain, area);
    assert!(cells_in(&picture, faint).is_empty());
    assert!(rows(&picture).contains("5 edo"));
}

fn playing(source: &str, events: Vec<UiScheduledEvent>, cycle: f64) -> VisualState {
    let envelope = rustel_runtime::ui_events::visual_layout(source, 1).expect("layout");
    let revision = envelope.ui_layout.source_revision.clone();
    let mut state = VisualState::default();
    state.install_layout(envelope);
    state.start();
    let batch = UiEventBatch::new(10.0, cycle, 1.0, 1, revision, events, 0).expect("batch");
    assert!(state.install_batch(batch));
    // The picture stays at `cycle`, however long the other tests hold this one.
    state.frozen_at = Some(Instant::now());
    state
}

fn audio(state: &mut VisualState, scope: [f32; UI_SCOPE_SAMPLES]) {
    let metadata = UiAudioMetadata {
        sequence: 1,
        generation: 1,
        device_time: 0.5,
        stream_id: 1,
        epoch: 1,
        end_frame: 24_000,
        sample_rate: 48_000,
    };
    assert!(state.install_audio(
        metadata,
        UiAudioAnalysisSet {
            master: UiAudioAnalysisFrame {
                scope,
                spectrum: [-120.0; UI_SPECTRUM_BINS],
            },
            visuals: Vec::new(),
            sides: Vec::new(),
        },
    ));
}

fn symbols(buffer: &Buffer) -> String {
    buffer.content.iter().map(|cell| cell.symbol()).collect()
}

/// Rows of glyphs, for looking at a render.
fn rows(buffer: &Buffer) -> String {
    let width = usize::from(buffer.area.width);
    let all = symbols(buffer);
    let chars: Vec<char> = all.chars().collect();
    chars
        .chunks(width)
        .map(|row| row.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A silent note is a thin stroke and the sounding note fills its lane.
/// The cycle rule never crosses a note, and a label sits inside its bar.
#[test]
fn a_silent_note_is_a_stroke_and_the_sounding_one_fills_its_lane() {
    let mut events = Vec::new();
    for (index, (midi, name)) in [(60.0, "c4"), (67.0, "g4")].iter().enumerate() {
        let mut event = event(
            index as u64,
            &format!("{index}/2"),
            &format!("{}/2", index + 1),
            10.0 + index as f64,
        );
        event.frequency_hz = Some(440.0 * 2f32.powf((midi - 69.0) / 12.0));
        event.label = Some((*name).to_owned());
        event.value = Some((*name).to_owned());
        events.push(event);
    }
    let state = playing("$: note(\"c4 g4\")._pianoroll()", events, 0.25);
    let text = rows(&draw(
        "pianoroll",
        "{cycles: 1, playhead: 0.25}",
        &state,
        Rect::new(0, 0, 40, 4),
    ));
    let lines: Vec<&str> = text.lines().collect();
    // Lane of c4 (bottom, sounding at device time 10): a full block.
    assert!(
        lines[2].contains("███") || lines[3].contains("███"),
        "{text}"
    );
    // Lane of g4 (top, silent): a half-height stroke, no full block.
    assert!(
        lines[0].contains("▄▄▄") || lines[1].contains("▄▄▄") || lines[0].contains("▀▀▀"),
        "{text}"
    );
    assert!(
        !lines[0].contains("███") && !lines[1].contains("███"),
        "{text}"
    );
    // Cycle rules are drawn only where nothing else is.
    assert!(text.contains('▏'), "{text}");

    let labelled = rows(&draw(
        "pianoroll",
        "{cycles: 1, playhead: 0.25, labels: 1}",
        &state,
        Rect::new(0, 0, 40, 4),
    ));
    // The pattern's own label wins, as on strudel.cc; a note without
    // one is written by name.
    let c4_row = labelled
        .lines()
        .position(|line| line.contains("c4"))
        .expect("c4 labelled");
    let g4_row = labelled
        .lines()
        .position(|line| line.contains("g4"))
        .expect("g4 labelled");
    assert!(
        c4_row > g4_row,
        "labels sit in their own lanes:\n{labelled}"
    );
    let c4_col = labelled.lines().nth(c4_row).unwrap().find("c4").unwrap();
    assert!(
        c4_col < 20,
        "the label sits on the bar, not off to the right:\n{labelled}"
    );
}

fn repeated_roll_events(count: usize, two_lanes: bool) -> Vec<UiScheduledEvent> {
    (0..count)
        .map(|index| {
            let mut hit = event(
                index as u64,
                &format!("{index}/{count}"),
                &format!("{}/{count}", index + 1),
                10.0 + index as f64 / count as f64,
            );
            hit.duration_seconds = 1.0 / count as f64;
            hit.frequency_hz = Some(if two_lanes && index % 2 == 1 {
                880.0
            } else {
                440.0
            });
            hit
        })
        .collect()
}

#[test]
fn dense_single_lane_rolls_keep_visible_attacks_on_narrow_consoles() {
    let _symbols = crate::terminal::ForceSymbolsForTest::set(false);
    let state = playing(
        "$: s(\"sine*16\")._pianoroll()",
        repeated_roll_events(16, false),
        0.0,
    );
    for kind in ["pianoroll", "punchcard"] {
        for width in [8, 16, 32] {
            for flip in [0, 1] {
                let options = format!("{{cycles: 1, playhead: 0, flipTime: {flip}}}");
                let buffer = draw(kind, &options, &state, Rect::new(0, 0, width, 6));
                let text = rows(&buffer);
                assert!(
                    text.chars()
                        .all(|c| matches!(c, ' ' | '\n' | '|' | '█' | '▌' | '▐')),
                    "{text}"
                );
                let attacks = text
                    .lines()
                    .map(|row| {
                        row.chars()
                            .filter(|c| {
                                if width == 8 {
                                    *c == '|'
                                } else {
                                    matches!(c, '▌' | '▐')
                                }
                            })
                            .count()
                    })
                    .max()
                    .unwrap();
                assert!(
                    attacks >= usize::from(width.min(16)) - 2,
                    "{kind} width={width} flip={flip}:\n{text}"
                );
                assert!(!text.contains("████"), "separate hits merged: {text}");
            }
        }
    }
}

#[test]
fn compressed_attack_ticks_do_not_overwrite_separate_pitch_lanes() {
    let state = playing(
        "$: note(\"a4 a5\")._pianoroll()",
        repeated_roll_events(32, true),
        0.0,
    );
    for tier in [crate::graphics::Tier::Cells, crate::graphics::Tier::Fine] {
        let buffer = draw_at(
            tier,
            "pianoroll",
            "{cycles: 1, playhead: 0}",
            &state,
            Rect::new(0, 0, 8, 1),
        );
        assert!(
            !symbols(&buffer).contains('|'),
            "whole-cell ticks erase half-row lanes"
        );
        assert!(
            buffer
                .content
                .iter()
                .any(|cell| !matches!(cell.symbol(), " " | "▏"))
        );
    }
}

#[test]
fn sustained_clipped_notes_keep_their_body_and_dense_labels_and_playhead_win() {
    let mut held = event(1, "-1/1", "2/1", 9.0);
    held.duration_seconds = 3.0;
    let state = playing("$: s(\"sine\")._pianoroll()", vec![held], 0.0);
    for flip in [0, 1] {
        let options = format!("{{cycles: 1, playhead: 0, flipTime: {flip}}}");
        let buffer = draw("pianoroll", &options, &state, Rect::new(0, 0, 8, 6));
        let text = rows(&buffer);
        assert!(text.contains("███████"), "sustain lost its body: {text}");
        assert!(!text.contains('|'), "offscreen onset became a tick: {text}");
    }
    let mut hits = repeated_roll_events(16, false);
    for hit in &mut hits {
        hit.label = Some("n".into());
    }
    let state = playing("$: s(\"sine*16\")._pianoroll()", hits, 0.0);
    let buffer = draw(
        "pianoroll",
        "{cycles: 1, playhead: 0, labels: 1}",
        &state,
        Rect::new(0, 0, 8, 6),
    );
    assert!(symbols(&buffer).contains('n'), "labels survive ticks");
    for y in 0..6 {
        let cell = buffer.cell((0, y)).unwrap();
        assert_eq!(cell.symbol(), "▏");
        assert_eq!(cell.fg, theme().playhead);
    }
    for area in [Rect::new(0, 0, 0, 6), Rect::new(0, 0, 8, 0)] {
        assert!(draw("pianoroll", "", &state, area).content.is_empty());
    }
}

/// The graphics tier is a process-wide setting and the tests run in
/// parallel: a test that draws at the default tier (Cells) holds this
/// for reading, one that switches tiers holds it for writing and
/// switches back before letting go.
static TIER_GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// Run `body` with the tier set to `tier`, alone, and restore Cells.
fn at_tier<T>(tier: crate::graphics::Tier, body: impl FnOnce() -> T) -> T {
    /// Puts Cells back when the body is done - or when it panics, so a
    /// failing test does not leave the tier changed for the next one.
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            crate::graphics::set_tier(crate::graphics::Tier::Cells);
        }
    }
    let _gate = TIER_GATE
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    let _restore = Restore;
    crate::graphics::set_tier(tier);
    body()
}

fn draw_at(
    tier: crate::graphics::Tier,
    kind: &str,
    options: &str,
    state: &VisualState,
    area: Rect,
) -> Buffer {
    at_tier(tier, || render_now(kind, options, state, area))
}

/// Pin the tier to Cells - the tests' baseline, whatever the process
/// default is - for as long as the guard lives.
fn cells_tier() -> std::sync::RwLockWriteGuard<'static, ()> {
    let gate = TIER_GATE
        .write()
        .unwrap_or_else(|poison| poison.into_inner());
    crate::graphics::set_tier(crate::graphics::Tier::Cells);
    gate
}

fn draw(kind: &str, options: &str, state: &VisualState, area: Rect) -> Buffer {
    let _gate = cells_tier();
    render_now(kind, options, state, area)
}

fn render_now(kind: &str, options: &str, state: &VisualState, area: Rect) -> Buffer {
    let theme = theme();
    let parsed = VisualOptions::parse(options);
    let mut buffer = Buffer::empty(area);
    render(
        VisualRequest {
            kind,
            slot: None,
            options: &parsed,
            state,
            theme: &theme,
            background: theme.background,
            inline: true,
        },
        area,
        &mut buffer,
    );
    buffer
}

/// The same two notes as above, on their side: lanes stand next to
/// each other, time falls from the top, the playhead is a line across.
#[test]
fn vertical_lays_the_lanes_side_by_side_with_time_falling_down() {
    let mut events = Vec::new();
    for (index, (midi, name)) in [(60.0, "c4"), (67.0, "g4")].iter().enumerate() {
        let mut event = event(
            index as u64,
            &format!("{index}/2"),
            &format!("{}/2", index + 1),
            10.0 + index as f64,
        );
        event.frequency_hz = Some(440.0 * 2f32.powf((midi - 69.0) / 12.0));
        event.label = Some((*name).to_owned());
        event.value = Some((*name).to_owned());
        events.push(event);
    }
    let state = playing("$: note(\"c4 g4\")._pianoroll()", events, 0.25);
    let text = rows(&draw(
        "pianoroll",
        "{cycles: 1, playhead: 0.25, vertical: 1}",
        &state,
        Rect::new(0, 0, 20, 8),
    ));
    let lines: Vec<&str> = text.lines().collect();
    let blocks = |line: &str, from: usize, to: usize| {
        line.chars()
            .skip(from)
            .take(to - from)
            .filter(|glyph| matches!(glyph, '█' | '▀' | '▄'))
            .count()
    };
    // c4 (lane 0, left; sounding, cycle 0..0.5 = the bottom half) is a
    // wide bar at the bottom left; g4 (lane 1, right; silent, 0.5..1 =
    // the top half) a narrower stroke at the top right.
    assert!(
        blocks(lines[7], 0, 10) >= 4,
        "c4 fills its lane at the bottom:\n{text}"
    );
    assert_eq!(
        blocks(lines[7], 10, 20),
        0,
        "nothing of g4 at the bottom:\n{text}"
    );
    assert!(
        blocks(lines[0], 10, 20) >= 2,
        "g4 is a stroke at the top right:\n{text}"
    );
    assert!(
        blocks(lines[0], 10, 20) < blocks(lines[7], 0, 10),
        "the silent note is the narrower one:\n{text}"
    );
    assert_eq!(
        blocks(lines[0], 0, 10),
        0,
        "nothing of c4 at the top:\n{text}"
    );
    // The playhead lies across the lanes, a quarter of the way up.
    assert!(
        lines[5].chars().skip(10).any(|glyph| glyph == '▄'),
        "the playhead runs across the lanes:\n{text}"
    );

    // `wordfall` is the same roll on its side with labels on.
    let fall = rows(&draw(
        "wordfall",
        "{cycles: 1, playhead: 0.25}",
        &state,
        Rect::new(0, 0, 20, 8),
    ));
    assert!(
        fall.contains("c4") && fall.contains("g4"),
        "wordfall labels:\n{fall}"
    );
    let c4_row = fall.lines().position(|line| line.contains("c4")).unwrap();
    let g4_row = fall.lines().position(|line| line.contains("g4")).unwrap();
    assert!(c4_row > g4_row, "the sooner note sits lower:\n{fall}");
}

/// `flipTime` turns time around on either axis.
#[test]
fn flip_time_runs_the_roll_backwards() {
    let mut event = event(0, "0/1", "1/2", 10.0);
    event.frequency_hz = Some(261.6);
    let state = playing("$: note(\"c4\")._pianoroll()", vec![event], 0.25);
    let blocks_at = |options: &str| {
        let text = rows(&draw("pianoroll", options, &state, Rect::new(0, 0, 20, 2)));
        let line = text
            .lines()
            .find(|line| line.contains('█'))
            .unwrap_or("")
            .to_owned();
        (
            line.find('█').unwrap_or(usize::MAX),
            line.rfind('█').unwrap_or(0),
        )
    };
    let (left, _) = blocks_at("{cycles: 1, playhead: 0}");
    let (_, right) = blocks_at("{cycles: 1, playhead: 0, flipTime: 1}");
    assert!(
        left < 10,
        "the note begins at the left when time runs right"
    );
    assert!(right >= 10, "flipped, the note begins at the right");
}

/// Every audio tap keeps a column history whether or not a spectrogram
/// draws it, so a full history must hold its size: pushing before
/// popping made each full ring grow to twice the columns it keeps.
#[test]
fn a_full_spectrogram_history_keeps_its_size() {
    let mut state = playing("$: s(\"bd\")._spectrum()", Vec::new(), 0.0);
    let frames = SPECTROGRAM_COLUMNS as u64 + 300;
    for sequence in 1..=frames {
        let mut spectrum = [-120.0; UI_SPECTRUM_BINS];
        spectrum[0] = -((sequence % 100) as f32);
        assert!(state.install_audio(
            UiAudioMetadata {
                sequence,
                generation: 1,
                device_time: 0.01 * sequence as f64,
                stream_id: 1,
                epoch: 1,
                end_frame: 480 * sequence,
                sample_rate: 48_000,
            },
            UiAudioAnalysisSet {
                master: UiAudioAnalysisFrame {
                    scope: [0.0; UI_SCOPE_SAMPLES],
                    spectrum,
                },
                visuals: Vec::new(),
                sides: Vec::new(),
            },
        ));
    }
    let ring = state.spectrogram(None).expect("the master's history");
    assert_eq!(ring.len(), SPECTROGRAM_COLUMNS);
    assert!(
        ring.capacity() < 2 * SPECTROGRAM_COLUMNS,
        "a history of {SPECTROGRAM_COLUMNS} columns holds room for {}",
        ring.capacity()
    );
    let newest = spectrogram_column(&UiAudioAnalysisFrame {
        scope: [0.0; UI_SCOPE_SAMPLES],
        spectrum: {
            let mut spectrum = [-120.0; UI_SPECTRUM_BINS];
            spectrum[0] = -((frames % 100) as f32);
            spectrum
        },
    });
    assert_eq!(ring.back(), Some(&newest), "the newest column is last");
    // What the memory breakdown reads is the room the ring holds, not
    // the columns in it.
    assert_eq!(
        state.history_bytes(),
        ring.capacity() * SPECTROGRAM_BANDS * std::mem::size_of::<f32>()
    );
}

/// strudel.cc's spectrum is a spectrogram: each audio frame is a column,
/// the newest at the right edge, low frequencies at the bottom.
#[test]
fn the_spectrum_scrolls_frames_in_from_the_right_low_bands_at_the_bottom() {
    let mut state = playing("$: s(\"bd\")._spectrum()", Vec::new(), 0.0);
    let mut install = |sequence: u64, spectrum: [f32; UI_SPECTRUM_BINS]| {
        state.install_audio(
            UiAudioMetadata {
                sequence,
                generation: 1,
                device_time: 0.5 * sequence as f64,
                stream_id: 1,
                epoch: 1,
                end_frame: 24_000 * sequence,
                sample_rate: 48_000,
            },
            UiAudioAnalysisSet {
                master: UiAudioAnalysisFrame {
                    scope: [0.0; UI_SCOPE_SAMPLES],
                    spectrum,
                },
                visuals: Vec::new(),
                sides: Vec::new(),
            },
        )
    };
    assert!(install(1, [-120.0; UI_SPECTRUM_BINS]));
    let mut loud_low = [-120.0; UI_SPECTRUM_BINS];
    for bin in loud_low.iter_mut().take(4) {
        *bin = -6.0;
    }
    assert!(install(2, loud_low));
    let area = Rect::new(0, 0, 20, 4);
    // The picture is a ground with light on it: every cell it reaches
    // is drawn, and a quiet one is drawn in the ground's own colour.
    // So "lit" is a colour, not a glyph.
    let ground = theme().background;
    let energised = |colour: Color| colour != ground && colour != Color::Reset;
    let lit = |buffer: &Buffer, x: u16, y: u16| {
        buffer
            .cell((x, y))
            .is_some_and(|cell| energised(cell.fg) || energised(cell.bg))
    };
    let picture = draw("spectrum", "{ scroll: 1 }", &state, area);
    assert!(
        lit(&picture, 19, 3),
        "the newest frame lights the bottom right:\n{}",
        rows(&picture)
    );
    assert!(
        !lit(&picture, 19, 0),
        "only the low bands are loud:\n{}",
        rows(&picture)
    );
    assert!(
        !lit(&picture, 18, 3),
        "the quiet frame before it is dark:\n{}",
        rows(&picture)
    );
    assert!(
        picture
            .cell((0, 0))
            .is_some_and(|cell| cell.symbol() == " "),
        "and the pane is left alone where the ring does not reach:\n{}",
        rows(&picture)
    );
    // `speed` is how many columns a frame advances.
    let wide = draw("spectrum", "{ scroll: 1, speed: 2 }", &state, area);
    assert!(
        lit(&wide, 18, 3) && lit(&wide, 19, 3),
        "speed 2 makes a frame two columns wide:\n{}",
        rows(&wide)
    );
    assert!(!lit(&wide, 17, 3), "{}", rows(&wide));
}

fn pitched(index: u64, begin: &str, end: &str, hertz: f32, at: f64) -> UiScheduledEvent {
    let mut event = event(index, begin, end, at);
    event.frequency_hz = Some(hertz);
    event
}

fn cells_in(buffer: &Buffer, color: Color) -> Vec<(u16, u16)> {
    let mut cells = Vec::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            if buffer.cell((x, y)).is_some_and(|cell| cell.fg == color) {
                cells.push((x, y));
            }
        }
    }
    cells
}

fn painted(buffer: &Buffer) -> usize {
    buffer
        .content
        .iter()
        .filter(|cell| cell.symbol() != " ")
        .count()
}

/// strudel.cc's spiral units: with `steady` (the default) the track
/// turns with the clock so the playhead tick moves; `steady: 0` keeps
/// it put. `stretch` is turns per cycle, so the track grows with it.
#[test]
fn the_spiral_turns_with_the_clock_unless_told_not_to_and_stretch_is_turns_per_cycle() {
    let theme = theme();
    let area = Rect::new(0, 0, 24, 12);
    let events = || vec![pitched(1, "0/1", "1/2", 261.6, 10.0)];
    let tick = |options: &str, cycle: f64| {
        let state = playing("$: note(\"c4\")._spiral()", events(), cycle);
        cells_in(&draw("spiral", options, &state, area), theme.playhead)
    };
    assert!(!tick("", 0.0).is_empty(), "the playhead tick is drawn");
    assert_ne!(
        tick("", 0.0),
        tick("", 0.3),
        "steady: the tick orbits as the clock turns"
    );
    assert_eq!(
        tick("{steady: 0}", 0.0),
        tick("{steady: 0}", 0.3),
        "steady 0: the tick stays put"
    );

    let state = playing("$: note(\"c4\")._spiral()", events(), 0.0);
    let track = |options: &str| cells_in(&draw("spiral", options, &state, area), theme.grid).len();
    assert!(
        track("{stretch: 2}") > track("{stretch: 1}"),
        "two turns a cycle is a longer track than one"
    );
}

/// An arc fades with its distance from now; `fade: 0` keeps every arc
/// at full strength, and `colorizeInactive` lets a silent arc keep the
/// pattern's colour instead of the inactive one.
#[test]
fn spiral_arcs_fade_with_distance_and_keep_their_colour_only_when_asked() {
    let theme = theme();
    let area = Rect::new(0, 0, 24, 12);
    // Two silent notes: one a tenth of a cycle ahead, one nearly two.
    let near = pitched(1, "1/10", "1/5", 261.6, 30.0);
    let mut far = pitched(2, "19/10", "2/1", 261.6, 40.0);
    far.color = Some("red".into());
    let state = playing("$: note(\"c4\")._spiral()", vec![near, far], 0.0);
    let inactive = dim(theme.event_inactive, &theme);
    let full = cells_in(&draw("spiral", "{fade: 0}", &state, area), inactive).len();
    let faded = cells_in(&draw("spiral", "", &state, area), inactive).len();
    assert!(
        faded < full,
        "the far arc is mixed toward the background ({faded} < {full})"
    );
    let red = dim(parse_color("red").unwrap(), &theme);
    assert!(cells_in(&draw("spiral", "{fade: 0}", &state, area), red).is_empty());
    assert!(
        !cells_in(
            &draw("spiral", "{fade: 0, colorizeInactive: 1}", &state, area),
            red
        )
        .is_empty(),
        "colorizeInactive keeps the pattern's colour on a silent arc"
    );
}

/// strudel.cc's `root` is a frequency: `root: 440` puts A at twelve
/// o'clock; with the default C root the same A sits on the left.
#[test]
fn the_pitch_wheel_root_is_a_frequency_at_twelve_o_clock() {
    let theme = theme();
    let area = Rect::new(0, 0, 60, 12);
    let state = playing(
        "$: note(\"a4\")._pitchwheel()",
        vec![pitched(1, "0/1", "1/1", 440.0, 10.0)],
        0.0,
    );
    let disc = |options: &str| {
        // The wheel is 24 cells wide; the legend names the note to
        // its right in the same colour and is not the disc.
        let mut cells = cells_in(
            &draw("pitchwheel", options, &state, area),
            brighten(theme.event),
        );
        cells.retain(|(x, _)| *x < 24);
        assert!(!cells.is_empty(), "the sounding note is drawn: {options}");
        let n = cells.len() as f32;
        (
            cells.iter().map(|(x, _)| f32::from(*x)).sum::<f32>() / n,
            cells.iter().map(|(_, y)| f32::from(*y)).sum::<f32>() / n,
        )
    };
    // The wheel is 12 rows tall at the left; its centre is near (6, 5.5).
    let (_, y_at_a_root) = disc("{root: 440}");
    assert!(
        y_at_a_root < 4.0,
        "A at the top with root 440: y {y_at_a_root}"
    );
    let (x_default, _) = disc("");
    assert!(x_default < 5.0, "A on the left of a C wheel: x {x_default}");
    let (_, y_named) = disc("{root: 'a'}");
    assert!(
        y_named < 4.0,
        "a note name is accepted as the root: y {y_named}"
    );
}

/// `hapcircles: 0` drops the discs, `circle: 1` draws the ring, and
/// `mode: 'polygon'` joins the sounding notes instead of drawing hands.
#[test]
fn the_pitch_wheel_honours_hapcircles_circle_and_polygon() {
    let area = Rect::new(0, 0, 60, 12);
    let chord = vec![
        pitched(1, "0/1", "1/1", 261.6, 10.0),
        pitched(2, "0/1", "1/1", 329.6, 10.0),
        pitched(3, "0/1", "1/1", 392.0, 10.0),
    ];
    let state = playing("$: note(\"c4 e4 g4\")._pitchwheel()", chord, 0.0);
    let count = |options: &str| painted(&draw("pitchwheel", options, &state, area));
    assert!(count("{hapcircles: 0}") < count(""), "no discs is less ink");
    assert!(count("{circle: 1}") > count(""), "the ring is more ink");
    let none = count("{mode: 'none', hapcircles: 0}");
    assert!(
        count("{mode: 'polygon', hapcircles: 0}") > none,
        "the polygon joins the notes"
    );
    assert!(
        count("{mode: 'flake', hapcircles: 0}") > none,
        "the hands reach the notes"
    );
}

/// `scope` and `tscope` are one aligned scope: a shifted buffer of the
/// same tone draws the same picture, `align: 0` shows it as it came,
/// `trigger` is the level the trace starts at, and `pos` places it.
#[test]
fn the_scope_fills_its_pane_unless_a_score_names_a_scale() {
    // A tone at a twelfth of full scale: a point or two tall in four
    // rows, and within the gain a fit is allowed.
    let mut quiet = [0.0f32; UI_SCOPE_SAMPLES];
    for (index, sample) in quiet.iter_mut().enumerate() {
        *sample =
            (std::f32::consts::TAU * 4.0 * index as f32 / UI_SCOPE_SAMPLES as f32).sin() * 0.08;
    }
    let mut state = playing("$: s(\"bd\")._scope()", Vec::new(), 0.0);
    audio(&mut state, quiet);
    let area = Rect::new(0, 0, 30, 4);
    let rows_used = |options: &str| {
        let buffer = draw("scope", options, &state, area);
        (0..area.height)
            .filter(|y| {
                (0..area.width).any(|x| buffer.cell((x, *y)).is_some_and(|c| c.symbol() != " "))
            })
            .count()
    };
    // Fitted by default: the trace is brought up to the pane.
    assert!(rows_used("") >= 3, "the quiet tone fills its rows");
    // A scale named turns the fitting off, and the tone lies flat.
    assert!(
        rows_used("{scale: 1}") <= 2,
        "a named scale is the scale asked for"
    );
    assert!(rows_used("{fit: 0}") <= 2, "and fit says so outright");
    assert!(rows_used("{scale: 1, fit: 1}") >= 3, "either way round");

    // The gain has a ceiling, and silence is left flat rather than
    // magnified into a picture of the noise floor.
    assert_eq!(fit_scale(&[0.0, 0.0, 0.0]), 1.0);
    assert_eq!(fit_scale(&[0.0, 0.0005, -0.001]), 1.0, "silence is silence");
    assert_eq!(fit_scale(&[0.5, -0.25]), FIT_HEADROOM / 0.5);
    assert_eq!(fit_scale(&[0.01, -0.004]), FIT_MOST, "no further than this");

    // Logarithmic amplitude: full scale at the edge, the floor on the
    // centre line, the sign kept.
    assert_eq!(decibel_amplitude(1.0), 1.0);
    assert_eq!(decibel_amplitude(0.0), 0.0);
    assert_eq!(decibel_amplitude(-1.0), -1.0);
    assert!(
        (decibel_amplitude(0.001) - 0.0).abs() < 1e-6,
        "-60 dB is the floor"
    );
    let half = decibel_amplitude(0.5);
    assert!(
        (half - 0.8996).abs() < 0.001,
        "-6 dB is most of the way out: {half}"
    );
    assert!(decibel_amplitude(-0.5) < 0.0, "the sign is kept");
    // Drawn, a quiet tone reaches further in decibels than straight.
    let straight = rows_used("{scale: 1}");
    assert!(
        rows_used("{scale: 1, log: 1}") > straight,
        "log lifts what linear leaves flat"
    );
    assert!(
        rows_used("{scale: 1, db: 1}") > straight,
        "db is the same word"
    );
}

#[test]
fn the_scope_aligns_by_default_on_a_falling_crossing_and_honours_trigger_and_pos() {
    let mut tone = [0.0f32; UI_SCOPE_SAMPLES];
    for (index, sample) in tone.iter_mut().enumerate() {
        *sample = (std::f32::consts::TAU * 4.0 * index as f32 / UI_SCOPE_SAMPLES as f32).sin();
    }
    let mut shifted = tone;
    shifted.rotate_left(37);
    let start = falling_crossing(&shifted, 0.0);
    assert!(
        shifted[start - 1] > 0.0 && shifted[start] <= 0.0,
        "a falling crossing"
    );
    let start = falling_crossing(&shifted, 0.5);
    assert!(
        shifted[start - 1] > -0.5 && shifted[start] <= -0.5,
        "trigger is a level"
    );

    let mut straight = playing("$: s(\"bd\")._scope()", Vec::new(), 0.0);
    audio(&mut straight, tone);
    let mut rotated = playing("$: s(\"bd\")._scope()", Vec::new(), 0.0);
    audio(&mut rotated, shifted);
    let area = Rect::new(0, 0, 30, 4);
    // Aligned traces start at the same phase; they end where their
    // data ends, so only the left of the picture is compared.
    let left = |buffer: &Buffer| {
        rows(buffer)
            .lines()
            .map(|line| line.chars().take(20).collect::<String>())
            .collect::<Vec<_>>()
    };
    let picture = |state: &VisualState, options: &str| left(&draw("scope", options, state, area));
    assert_eq!(
        picture(&straight, ""),
        picture(&rotated, ""),
        "aligned, the tone stands still"
    );
    assert_eq!(
        picture(&straight, ""),
        left(&draw("tscope", "", &straight, area))
    );
    assert_ne!(
        picture(&straight, "{align: 0}"),
        picture(&rotated, "{align: 0}"),
        "unaligned, the shift shows"
    );
    assert_ne!(picture(&straight, ""), picture(&straight, "{trigger: 0.5}"));

    let rows_used = |options: &str| {
        let buffer = draw("scope", options, &straight, area);
        (0..area.height)
            .filter(|y| {
                (0..area.width).any(|x| buffer.cell((x, *y)).is_some_and(|c| c.symbol() != " "))
            })
            .collect::<Vec<_>>()
    };
    assert!(
        !rows_used("{pos: 0.05, scale: 0.1}").contains(&3),
        "pos near 0 keeps off the bottom row"
    );
    assert!(
        !rows_used("{pos: 0.95, scale: 0.1}").contains(&0),
        "pos near 1 keeps off the top row"
    );
}

/// The spectrogram is half blocks on the Fine tier too (a sextant cell
/// keeps one colour), a row pools every band it covers, and it draws in
/// the pattern's own colour when the pattern set one.
#[test]
fn the_spectrogram_keeps_its_shades_on_fine_pools_its_rows_and_takes_the_pattern_colour() {
    let theme = theme();
    let mut state = playing("$: s(\"bd\")._spectrum()", Vec::new(), 0.0);
    let mut spectrum = [-120.0; UI_SPECTRUM_BINS];
    // One narrow peak, in bins no single band row would sample alone.
    for bin in spectrum.iter_mut().skip(39).take(5) {
        *bin = -6.0;
    }
    assert!(state.install_audio(
        UiAudioMetadata {
            sequence: 1,
            generation: 1,
            device_time: 0.5,
            stream_id: 1,
            epoch: 1,
            end_frame: 24_000,
            sample_rate: 48_000,
        },
        UiAudioAnalysisSet {
            master: UiAudioAnalysisFrame {
                scope: [0.0; UI_SCOPE_SAMPLES],
                spectrum,
            },
            visuals: Vec::new(),
            sides: Vec::new(),
        },
    ));
    let area = Rect::new(0, 0, 20, 4);
    let fine = draw_at(
        crate::graphics::Tier::Fine,
        "spectrum",
        "{ scroll: 1 }",
        &state,
        area,
    );
    let glyphs = symbols(&fine);
    assert!(
        glyphs.chars().any(|glyph| matches!(glyph, '▀' | '▄' | '█')),
        "half blocks on Fine: {glyphs:?}"
    );
    assert!(
        !glyphs
            .chars()
            .any(|glyph| ('\u{1fb00}'..='\u{1fbff}').contains(&glyph)),
        "no sextants: {glyphs:?}"
    );
    assert!(
        fine.cell((19, 1)).is_some_and(|cell| cell.symbol() != " "),
        "the peak lights its row:\n{}",
        rows(&fine)
    );

    // The pattern's colour wins over the accent.
    let plain = draw("spectrum", "{ scroll: 1 }", &state, area);
    let mut red = event(1, "0/1", "1/1", 10.0);
    red.color = Some("red".into());
    let mut coloured = playing("$: s(\"bd\")._spectrum()", vec![red], 0.0);
    assert!(coloured.install_audio(
        UiAudioMetadata {
            sequence: 1,
            generation: 1,
            device_time: 0.5,
            stream_id: 1,
            epoch: 1,
            end_frame: 24_000,
            sample_rate: 48_000,
        },
        UiAudioAnalysisSet {
            master: UiAudioAnalysisFrame {
                scope: [0.0; UI_SCOPE_SAMPLES],
                spectrum,
            },
            visuals: Vec::new(),
            sides: Vec::new(),
        },
    ));
    let tinted = draw("spectrum", "{ scroll: 1 }", &coloured, area);
    let lit = |buffer: &Buffer| buffer.cell((19, 1)).map(|cell| (cell.fg, cell.bg)).unwrap();
    assert_ne!(
        lit(&plain),
        lit(&tinted),
        "the pattern's .color() tints the spectrogram"
    );
    let _ = theme;
}

fn analyser_state(frames: &[[f32; UI_SPECTRUM_BINS]]) -> VisualState {
    let mut state = playing("$: s(\"bd\")._spectrum()", Vec::new(), 0.0);
    for (index, spectrum) in frames.iter().enumerate() {
        let sequence = index as u64 + 1;
        assert!(state.install_audio(
            UiAudioMetadata {
                sequence,
                generation: 1,
                device_time: 0.5 * sequence as f64,
                stream_id: 1,
                epoch: 1,
                end_frame: 24_000 * sequence,
                sample_rate: 48_000,
            },
            UiAudioAnalysisSet {
                master: UiAudioAnalysisFrame {
                    scope: [0.0; UI_SCOPE_SAMPLES],
                    spectrum: *spectrum,
                },
                visuals: Vec::new(),
                sides: Vec::new(),
            },
        ));
    }
    state
}

fn column_height(buffer: &Buffer, x: u16) -> usize {
    (0..buffer.area.height)
        .filter(|y| {
            buffer
                .cell((x, *y))
                .is_some_and(|cell| cell.symbol() != " ")
        })
        .count()
}

/// The spectrum is an analyser: bars across the whole width, low
/// frequencies at the left, tall where the sound is and empty where it
/// is not - whatever the pane's width.
#[test]
fn the_spectrum_is_bars_that_fill_the_width_low_on_the_left() {
    let mut low = [-120.0; UI_SPECTRUM_BINS];
    for bin in low.iter_mut().take(3) {
        *bin = -3.0;
    }
    let state = analyser_state(&[low]);
    for width in [24_u16, 80, 200] {
        let area = Rect::new(0, 0, width, 4);
        let picture = draw("spectrum", "", &state, area);
        assert!(
            column_height(&picture, 0) >= 3,
            "the low bar stands at the left of a {width}-wide pane:\n{}",
            rows(&picture)
        );
        assert_eq!(
            column_height(&picture, width - 1),
            0,
            "nothing sounds up top, so the right stays empty:\n{}",
            rows(&picture)
        );
    }
    // Every band loud: bars reach the right edge of any width.
    let loud = [-3.0; UI_SPECTRUM_BINS];
    let state = analyser_state(&[loud]);
    for width in [24_u16, 80, 200] {
        let picture = draw("spectrum", "", &state, Rect::new(0, 0, width, 4));
        assert!(
            (0..width).all(|x| column_height(&picture, x) == 4),
            "the bars fill a {width}-wide pane without gaps:\n{}",
            rows(&picture)
        );
    }
}

/// The spectrogram paints its quiet level, so its lowest colour must
/// be one the terminal can show. A reset ground would paint black or
/// the default foreground, and the picture would open on a slab.
#[cfg(feature = "themes")]
#[test]
fn a_spectrum_ramp_on_a_terminal_ground_starts_visible() {
    let theme = Theme::built_in("terminal").expect("terminal ships");
    let ramp = SpectrogramRamp::new(&theme, theme.background, theme.accent);
    for step in 0..=100 {
        let level = step as f32 / 100.0;
        let colour = ramp.at(level);
        assert_ne!(colour, Color::Reset, "level {level} has no colour");
        assert_ne!(colour, Color::Black, "level {level} paints black");
    }
}

/// A silent note is the case the reports showed as black bars. The
/// whole painter path runs under the terminal theme: no cell that
/// carries a glyph may come back `Reset`, which the pixel raster
/// paints as plain black, and the bars wear the palette's own slots.
#[cfg(feature = "themes")]
#[test]
fn a_roll_under_the_terminal_theme_paints_no_black_bars() {
    let state = playing(
        "$: s(\"bd sd\")._pianoroll()",
        vec![event(1, "0/1", "1/2", 10.0), event(2, "1/2", "1/1", 10.5)],
        0.75,
    );
    let theme = Theme::built_in("terminal").expect("terminal ships");
    let parsed = VisualOptions::parse("");
    let area = Rect::new(0, 0, 40, 6);
    let mut buffer = Buffer::empty(area);
    render(
        VisualRequest {
            kind: "pianoroll",
            slot: None,
            options: &parsed,
            state: &state,
            theme: &theme,
            background: theme.background,
            inline: true,
        },
        area,
        &mut buffer,
    );
    let painted = buffer
        .content
        .iter()
        .filter(|cell| cell.symbol() != " ")
        .collect::<Vec<_>>();
    assert!(!painted.is_empty(), "the roll drew nothing");
    for cell in painted {
        assert_ne!(
            cell.fg,
            Color::Reset,
            "a painted cell fell back to the terminal's ground"
        );
        // Silent notes wear slot 8, sounding ones slot 14, and the
        // playhead crossing a bar recolours that cell with slot 3.
        assert!(
            matches!(
                cell.fg,
                Color::Indexed(3) | Color::Indexed(8) | Color::Indexed(14)
            ),
            "a bar wore {} instead of the palette's slots",
            cell.fg
        );
    }
}

#[test]
fn spectrum_colors_follow_frequency_and_theme() {
    let _gate = cells_tier();
    let mut indexed = theme();
    indexed.syntax.punctuation = Color::Indexed(5);
    indexed.accent = Color::Indexed(6);
    indexed.syntax.string = Color::Indexed(2);
    indexed.syntax.number = Color::Indexed(3);
    indexed.meter.peak = Color::Indexed(1);
    #[cfg(feature = "themes")]
    let themes = vec![
        theme(),
        Theme::built_in("rustel-light").expect("rustel-light"),
        Theme::built_in("mono").expect("mono"),
        indexed,
    ];
    #[cfg(not(feature = "themes"))]
    let themes = vec![theme(), indexed];
    for theme in themes {
        for level in [-8.0, -32.0] {
            let state = analyser_state(&[[level; UI_SPECTRUM_BINS]]);
            let options = VisualOptions::parse("");
            let request = VisualRequest {
                kind: "spectrum",
                slot: None,
                options: &options,
                state: &state,
                theme: &theme,
                background: theme.background,
                inline: true,
            };
            let area = Rect::new(0, 0, 9, 4);
            let mut buffer = Buffer::empty(area);
            render(request, area, &mut buffer);
            for (x, expected) in [
                (0, theme.syntax.punctuation),
                (1, mix(theme.syntax.punctuation, theme.accent, 0.5)),
                (2, theme.accent),
                (4, theme.syntax.string),
                (6, theme.syntax.number),
                (8, theme.meter.peak),
            ] {
                for y in [2, 3] {
                    let cell = &buffer[(x, y)];
                    assert_eq!(cell.symbol(), "⣿");
                    assert_eq!(cell.fg, expected, "{} at {x},{y}", theme.name);
                }
            }
        }
    }
}

#[test]
fn spectrum_explicit_colors_override_the_theme_gradient() {
    let mut state = analyser_state(&[[-8.0; UI_SPECTRUM_BINS]]);
    let area = Rect::new(0, 0, 9, 4);
    for color in ["#123456", "#55d6e8"] {
        let picture = draw("spectrum", &format!("{{ color: '{color}' }}"), &state, area);
        for x in 0..area.width {
            assert_eq!(picture[(x, 3)].fg, parse_color(color).unwrap());
        }
    }
    let mut red = event(1, "0/1", "1/1", 10.0);
    red.color = Some("red".into());
    state.events.push_back(TimelineEvent::new(red, 1.0));
    let picture = draw("spectrum", "{ color: '#123456' }", &state, area);
    for x in 0..area.width {
        assert_eq!(picture[(x, 3)].fg, parse_color("red").unwrap());
    }
}

#[test]
fn the_spectrum_bars_decay_and_hold_their_peaks() {
    let loud = [-3.0; UI_SPECTRUM_BINS];
    let quiet = [-120.0; UI_SPECTRUM_BINS];
    let area = Rect::new(0, 0, 40, 8);
    let up = draw("spectrum", "", &analyser_state(&[loud]), area);
    let state = analyser_state(&[loud, quiet, quiet, quiet]);
    let falling = draw("spectrum", "", &state, area);
    let dots = |buffer: &Buffer| {
        (0..7)
            .flat_map(|y| {
                let symbol = buffer
                    .cell((0, y))
                    .unwrap()
                    .symbol()
                    .chars()
                    .next()
                    .unwrap();
                let bits = u32::from(symbol).saturating_sub(0x2800) as u8;
                BRAILLE_BITS[0].map(|mask| bits & mask != 0)
            })
            .collect::<Vec<_>>()
    };
    let full = dots(&up);
    let later = dots(&falling);
    assert_eq!(full.iter().filter(|dot| **dot).count(), 27);
    assert_eq!(later.iter().filter(|dot| **dot).count(), 26);
    assert!(later[1], "the peak stays at its original height");
    assert!(!later[2], "the bar falls below the peak");
    assert!(later[3..].iter().all(|dot| *dot));
    let bands = state.analyser(None).unwrap();
    assert_eq!(bands.levels[0], -9.0);
    assert_eq!(bands.peaks[0], -3.0);

    let mut frames = vec![loud];
    frames.extend([quiet; 16]);
    let released = analyser_state(&frames);
    assert_eq!(released.analyser(None).unwrap().peaks[0], -4.0);
}

/// With a row to spare the analyser writes its frequency marks.
#[test]
fn the_spectrum_marks_its_frequencies_when_it_has_the_room() {
    let state = analyser_state(&[[-3.0; UI_SPECTRUM_BINS]]);
    let tall = rows(&draw("spectrum", "", &state, Rect::new(0, 0, 60, 6)));
    assert!(tall.contains("1k") && tall.contains("10k"), "{tall}");
    let short = rows(&draw("spectrum", "", &state, Rect::new(0, 0, 60, 3)));
    assert!(
        !short.contains("1k"),
        "no room for marks in three rows:\n{short}"
    );
}

#[test]
fn the_spectrum_honours_its_decibel_window() {
    let mut state = playing("$: s(\"bd\")._spectrum()", Vec::new(), 0.0);
    let metadata = UiAudioMetadata {
        sequence: 1,
        generation: 1,
        device_time: 0.5,
        stream_id: 1,
        epoch: 1,
        end_frame: 24_000,
        sample_rate: 48_000,
    };
    assert!(state.install_audio(
        metadata,
        UiAudioAnalysisSet {
            master: UiAudioAnalysisFrame {
                scope: [0.0; UI_SCOPE_SAMPLES],
                spectrum: [-40.0; UI_SPECTRUM_BINS],
            },
            visuals: Vec::new(),
            sides: Vec::new(),
        },
    ));
    let area = Rect::new(0, 0, 20, 4);
    let filled = |options: &str| {
        draw("spectrum", options, &state, area)
            .content
            .iter()
            .filter(|cell| cell.symbol() != " ")
            .count()
    };
    // The analyser's bars, not the spectrogram: a window whose floor sits
    // above -40 dB draws nothing, one that puts -40 dB near its top
    // lights every band.
    assert_eq!(
        filled("{ min: -30, max: 0 }"),
        0,
        "a level under the floor was drawn"
    );
    assert!(
        filled("{ min: -50, max: -38 }") > filled("{ min: -30, max: 0 }"),
        "the decibel window was ignored"
    );

    // The spectrogram reads the same window by its own route, and
    // nothing else proves it does. A floor above the signal leaves the
    // picture at the ground; a window that puts -40 dB near its top
    // lights it.
    let ground = theme().background;
    let energised = |colour: Color| colour != ground && colour != Color::Reset;
    let scrolled = |options: &str| {
        draw("spectrum", options, &state, area)
            .content
            .iter()
            .filter(|cell| energised(cell.fg) || energised(cell.bg))
            .count()
    };
    assert_eq!(
        scrolled("{ scroll: 1, min: -30, max: 0 }"),
        0,
        "a level under the floor lit the spectrogram"
    );
    assert!(
        scrolled("{ scroll: 1, min: -50, max: -38 }") > 0,
        "the spectrogram ignored its decibel window"
    );
}

#[test]
fn an_unsupported_kind_explains_itself() {
    let state = playing("$: s(\"bd\")._pianoroll()", Vec::new(), 0.0);
    let text = symbols(&draw("markcss", "", &state, Rect::new(0, 0, 40, 2)));
    assert!(
        text.contains("no terminal renderer for _markcss()"),
        "{text:?}"
    );
}

#[test]
fn stopped_visual_state_rejects_queued_audio_from_the_old_stream() {
    let mut visual = VisualState::default();
    visual
        .install_layout(rustel_runtime::ui_events::visual_layout("note(60)._scope()", 3).unwrap());
    let metadata = UiAudioMetadata {
        sequence: 1,
        generation: 3,
        device_time: 0.5,
        stream_id: 8,
        epoch: 1,
        end_frame: 24_000,
        sample_rate: 48_000,
    };
    let analysis = UiAudioAnalysisSet {
        master: UiAudioAnalysisFrame {
            scope: [0.0; UI_SCOPE_SAMPLES],
            spectrum: [-120.0; UI_SPECTRUM_BINS],
        },
        visuals: Vec::new(),
        sides: Vec::new(),
    };

    assert!(!visual.install_audio(metadata, analysis.clone()));
    visual.start();
    assert!(visual.install_audio(metadata, analysis.clone()));
    visual.stop();
    assert!(!visual.install_audio(
        UiAudioMetadata {
            sequence: 2,
            ..metadata
        },
        analysis
    ));
    assert!(
        visual.audio().is_some(),
        "the last frame stays on screen after a stop"
    );
}

/// A redraw after an update reads the evaluated score behind the
/// playhead as well as ahead, and what it drew there stands under the
/// look-aheads that follow: each of those replaces the previews from
/// its own cycle on, not the past.
#[test]
fn a_redraw_behind_the_playhead_stands_under_later_look_aheads() {
    let mut state = playing("$: s(\"bd\")._pianoroll()", Vec::new(), 4.0);
    let coming = |begin: &str, end: &str, at: f64| {
        let mut event = event(0, begin, end, at);
        event.ui_visuals = 1;
        event
    };
    assert!(state.install_preview(
        preview_batch(
            &state,
            vec![
                coming("2/1", "5/2", 8.0),
                coming("3/1", "7/2", 9.0),
                coming("5/1", "11/2", 11.0),
            ]
        ),
        1.5,
    ));
    assert_eq!(state.events().count(), 3, "the redraw covers the window");

    // The next look-ahead starts where the audio's schedule ends.
    assert!(state.install_preview(
        preview_batch(&state, vec![coming("6/1", "13/2", 12.0)]),
        4.5,
    ));
    let onsets = state
        .events()
        .map(|event| event.whole_begin.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        onsets,
        ["2/1", "3/1", "6/1"],
        "behind the playhead stays; from the look-ahead's start on is replaced"
    );
}

#[test]
fn repeated_stops_never_advance_the_frozen_cycle() {
    let mut visual = VisualState::default();
    visual.install_layout(
        rustel_runtime::ui_events::visual_layout("s('sine')._pianoroll()", 3).unwrap(),
    );
    visual.start();
    visual.clock = Some(ClockAnchor {
        generation: 3,
        wall: Instant::now(),
        device_time: 3.84,
        cycle: 1.92,
        cps: 0.5,
    });
    visual.stop();
    let frozen = visual.frozen_at;
    let held = visual.current_clock().unwrap();
    let (_, draining_later, _) = visual
        .transport_clock_at(frozen.unwrap() + std::time::Duration::from_secs(2))
        .unwrap();
    assert!(
        draining_later > held.1,
        "the header clock keeps moving while the visual canvas stays held"
    );
    for _ in 0..32 {
        visual.stop();
        assert_eq!(visual.frozen_at, frozen);
        assert_eq!(visual.current_clock(), Some(held));
    }
    visual.start();
    assert!(visual.frozen_at.is_none());
    visual.stop();
    assert!(visual.frozen_at.unwrap() >= frozen.unwrap());
}

#[test]
fn synth_pianoroll_previews_and_audio_onsets_share_one_lane() {
    use rustel_runtime::ui_events::{UiAcceptedOnset, correlate_submitted_traces};
    for (source, accepted_frequency, pitched) in [
        ("$: s(\"sine*16\")._pianoroll()", 440.0, false),
        ("$: s(\"piano*16\")._pianoroll()", 0.0, false),
        ("$: s(\"sine*16\").freq(220)._pianoroll()", 220.0, true),
        ("$: note(\"a3*16\").s(\"sine\")._pianoroll()", 220.0, true),
    ] {
        let mut session = rustel_runtime::Session::new().unwrap();
        session.evaluate(source).unwrap();
        let traces = session
            .preview_traces(0.0, 1.0, session.generation())
            .unwrap();
        assert_eq!(traces.len(), 16, "{source}");
        let mut lanes = Vec::new();
        for trace in traces {
            let preview = UiScheduledEvent::from_trace(&trace, session.cps()).unwrap();
            let accepted = UiAcceptedOnset {
                generation: trace.generation,
                onset_id: trace.onset_id,
                frequency_hz: Some(accepted_frequency),
                gain: Some(1.0),
                sample: None,
            };
            let mut pending = std::collections::HashMap::from([(trace.onset_id, trace)]);
            let real = correlate_submitted_traces(&mut pending, [accepted])
                .ready
                .pop()
                .unwrap();
            let real = UiScheduledEvent::from_owned_trace(real, session.cps()).unwrap();
            lanes.extend([Lane::of(&preview), Lane::of(&real)]);
        }
        lanes.sort_by(Lane::compare);
        lanes.dedup();
        assert_eq!(lanes.len(), 1, "{source}: {lanes:?}");
        assert_eq!(matches!(lanes[0], Lane::Pitch(_)), pitched, "{source}");
    }
}

#[test]
fn a_missing_slot_update_keeps_its_last_complete_visual_frame() {
    let mut visual = VisualState::default();
    visual
        .install_layout(rustel_runtime::ui_events::visual_layout("note(60)._scope()", 3).unwrap());
    visual.start();
    let metadata = UiAudioMetadata {
        sequence: 1,
        generation: 3,
        device_time: 0.5,
        stream_id: 8,
        epoch: 1,
        end_frame: 24_000,
        sample_rate: 48_000,
    };
    let first_visual = UiAudioAnalysisFrame {
        scope: [0.25; UI_SCOPE_SAMPLES],
        spectrum: [-30.0; UI_SPECTRUM_BINS],
    };
    assert!(visual.install_audio(
        metadata,
        UiAudioAnalysisSet {
            master: UiAudioAnalysisFrame {
                scope: [0.5; UI_SCOPE_SAMPLES],
                spectrum: [-20.0; UI_SPECTRUM_BINS],
            },
            visuals: vec![(0, first_visual.clone())],
            sides: Vec::new(),
        },
    ));

    assert!(visual.install_audio(
        UiAudioMetadata {
            sequence: 2,
            end_frame: 24_128,
            ..metadata
        },
        UiAudioAnalysisSet {
            master: UiAudioAnalysisFrame {
                scope: [0.75; UI_SCOPE_SAMPLES],
                spectrum: [-10.0; UI_SPECTRUM_BINS],
            },
            visuals: Vec::new(),
            sides: Vec::new(),
        },
    ));
    assert_eq!(visual.audio_for(Some(0)), Some(&first_visual));
    assert_eq!(
        visual.audio_for(None).expect("master").scope[0],
        0.75,
        "the footer master should still advance"
    );
}

/// An eval does not reset the spectrogram: the columns of the score
/// before stay in the scroll, the frames of the new score follow them,
/// and a tap the new score has not - a painter that went - loses its
/// ring.
#[test]
fn a_new_score_merges_into_the_spectrograms_history() {
    let source = "note(60)._scope()._spectrum()";
    let mut visual = VisualState::default();
    visual.install_layout(rustel_runtime::ui_events::visual_layout(source, 7).unwrap());
    visual.start();
    let frame = |bins: f32| UiAudioAnalysisSet {
        master: UiAudioAnalysisFrame {
            scope: [0.5; UI_SCOPE_SAMPLES],
            spectrum: [bins; UI_SPECTRUM_BINS],
        },
        visuals: vec![(
            0,
            UiAudioAnalysisFrame {
                scope: [0.5; UI_SCOPE_SAMPLES],
                spectrum: [bins; UI_SPECTRUM_BINS],
            },
        )],
        sides: Vec::new(),
    };
    let feed = |visual: &mut VisualState, generation: u64, sequence: u64, bins: f32| {
        visual.install_audio(
            UiAudioMetadata {
                sequence,
                generation,
                device_time: 0.5,
                stream_id: 1,
                epoch: 1,
                end_frame: 24_000,
                sample_rate: 48_000,
            },
            frame(bins),
        );
    };
    feed(&mut visual, 7, 1, -40.0);
    feed(&mut visual, 7, 2, -20.0);
    assert_eq!(visual.spectrogram(None).expect("the master").len(), 2);
    assert_eq!(visual.spectrogram(Some(0)).expect("the tap").len(), 2);

    // The new score: the columns of the old one stay at the front of
    // the scroll and the new ones follow them.
    visual.install_layout(rustel_runtime::ui_events::visual_layout(source, 8).unwrap());
    feed(&mut visual, 8, 3, -30.0);
    let columns = visual.spectrogram(None).expect("the master");
    assert_eq!(columns.len(), 3);
    assert_eq!(
        columns.front(),
        Some(&spectrogram_column(&UiAudioAnalysisFrame {
            scope: [0.5; UI_SCOPE_SAMPLES],
            spectrum: [-40.0; UI_SPECTRUM_BINS],
        })),
        "the oldest column of the score before leads the scroll"
    );

    // A score with no painter: the tap's ring goes, the master stays.
    visual.install_layout(rustel_runtime::ui_events::visual_layout("note(62)", 9).unwrap());
    assert!(visual.spectrogram(None).is_some());
    assert!(visual.spectrogram(Some(0)).is_none());
}

/// A painter's slot counts the painters above it. An edit above moves
/// the slots, and each painter takes its own history to its new slot.
/// A painter that went leaves nothing behind for another to show.
#[test]
fn a_painter_keeps_its_own_history_when_the_painters_above_it_change() {
    let tap = |bins: f32| UiAudioAnalysisFrame {
        scope: [0.5; UI_SCOPE_SAMPLES],
        spectrum: [bins; UI_SPECTRUM_BINS],
    };
    let mut visual = VisualState::default();
    let install = |visual: &mut VisualState, source: &str, generation: u64| {
        visual.install_layout_of(
            rustel_runtime::ui_events::visual_layout(source, generation).unwrap(),
            std::sync::Arc::from(source),
        );
    };
    install(&mut visual, "note(60)._spectrum()\nnote(72)._spectrum()", 7);
    visual.start();
    visual.install_audio(
        UiAudioMetadata {
            sequence: 1,
            generation: 7,
            device_time: 0.5,
            stream_id: 1,
            epoch: 1,
            end_frame: 24_000,
            sample_rate: 48_000,
        },
        UiAudioAnalysisSet {
            master: tap(-30.0),
            visuals: vec![(0, tap(-40.0)), (1, tap(-20.0))],
            sides: Vec::new(),
        },
    );
    let history = |visual: &VisualState, slot: u8| {
        visual
            .spectrogram(Some(slot))
            .and_then(|ring| ring.back().copied())
    };
    let (first, second) = (
        Some(spectrogram_column(&tap(-40.0))),
        Some(spectrogram_column(&tap(-20.0))),
    );

    // An edit in the first line moves both painters by one byte.
    install(
        &mut visual,
        "note(600)._spectrum()\nnote(72)._spectrum()",
        8,
    );
    assert_eq!(history(&visual, 0), first);
    assert_eq!(history(&visual, 1), second);

    // The first painter goes: the second takes its own history to slot 0.
    install(&mut visual, "note(72)._spectrum()", 9);
    assert_eq!(history(&visual, 0), second, "the painter's own history");
    assert_eq!(history(&visual, 1), None);
}

#[test]
fn silent_generation_cutover_replaces_the_old_visual_clock() {
    let first_layout =
        rustel_runtime::ui_events::visual_layout("note(60)._pianoroll()", 7).unwrap();
    let first_revision = first_layout.ui_layout.source_revision.clone();
    let mut visual = VisualState::default();
    visual.install_layout(first_layout);
    visual.start();

    let first_snapshot = StudioSnapshot {
        playing: true,
        preview_alone: false,
        stopping: false,
        session_generation: 7,
        audible_generation: Some(7),
        confirmed_audio_generation: Some(7),
        source_revision: Some(first_revision),
        csound: Default::default(),
        cps: 0.5,
        device_time: 10.0,
        cycle: 4.0,
        device: None,
        input_device: None,
        input_channels: 0,
        input_lag_frames: 0,
        input_peak: 0.0,
        recording: None,
        launch: None,
        orbits: Vec::new(),
        output_pairs: 1,
        clock: ClockStatus {
            out_port: None,
            in_port: None,
            external_bpm: None,
            locked: false,
            link: None,
        },
        pressure: None,
        audition_loading: None,
        loading: None,
        sample_memory: Default::default(),
        script_heap_bytes: 0,
        score_engine: None,
        score_theme: None,
        #[cfg(feature = "supercollider")]
        supercollider_post: std::sync::Arc::from([]),
        #[cfg(feature = "supercollider")]
        supercollider_presets: std::sync::Arc::from([]),
        audio_memory: None,
    };
    let first_wall = Instant::now();
    assert!(visual.install_snapshot_clock_at(&first_snapshot, first_wall));
    assert_eq!(
        visual.clock_at(first_wall + std::time::Duration::from_secs(2)),
        Some((12.0, 5.0, 0.5))
    );

    // No trace batch follows this silent layout. Installing it must stop
    // the preceding generation's 0.5-CPS anchor immediately.
    let silent_layout =
        rustel_runtime::ui_events::visual_layout("silence._pianoroll()", 8).unwrap();
    let silent_revision = silent_layout.ui_layout.source_revision.clone();
    visual.install_layout(silent_layout);
    assert_eq!(visual.clock_at(first_wall), None);
    assert!(!visual.install_snapshot_clock_at(&first_snapshot, first_wall));

    let silent_snapshot = StudioSnapshot {
        playing: true,
        preview_alone: false,
        stopping: false,
        session_generation: 8,
        audible_generation: Some(8),
        confirmed_audio_generation: Some(7),
        source_revision: Some(silent_revision),
        csound: Default::default(),
        cps: 2.0,
        device_time: 20.0,
        cycle: 40.0,
        device: None,
        input_device: None,
        input_channels: 0,
        input_lag_frames: 0,
        input_peak: 0.0,
        recording: None,
        launch: None,
        orbits: Vec::new(),
        output_pairs: 1,
        clock: ClockStatus {
            out_port: None,
            in_port: None,
            external_bpm: None,
            locked: false,
            link: None,
        },
        pressure: None,
        audition_loading: None,
        loading: None,
        sample_memory: Default::default(),
        script_heap_bytes: 0,
        score_engine: None,
        score_theme: None,
        #[cfg(feature = "supercollider")]
        supercollider_post: std::sync::Arc::from([]),
        #[cfg(feature = "supercollider")]
        supercollider_presets: std::sync::Arc::from([]),
        audio_memory: None,
    };
    let cutover_wall = first_wall + std::time::Duration::from_secs(10);
    assert!(visual.install_snapshot_clock_at(&silent_snapshot, cutover_wall));
    assert_eq!(
        visual.clock_at(cutover_wall + std::time::Duration::from_secs(3)),
        Some((23.0, 46.0, 2.0))
    );
}

/// The terminal's own defaults are the values its painters take: an
/// option written at its terminal default draws what no option draws,
/// so a knob that comes on at it changes nothing on the screen. A scope
/// that names its scale is no longer fitted to its pane, which is the
/// one difference the picture shows.
#[test]
fn a_terminal_default_draws_what_no_option_draws() {
    let area = Rect::new(0, 0, 32, 10);
    let notes = || {
        vec![
            pitched(1, "0/1", "1/2", 261.6, 10.0),
            pitched(2, "1/2", "1/1", 523.2, 20.0),
        ]
    };
    let mut checked = 0;
    for painter in PAINTER_TERMINAL {
        for number in painter.numbers {
            if (painter.painter, number.option) == ("scope", "scale") {
                continue;
            }
            let source = format!("$: note(\"c4 c5\")._{}()", painter.painter);
            let mut state = playing(&source, notes(), 0.2);
            let mut scope = [0.0f32; UI_SCOPE_SAMPLES];
            for (index, sample) in scope.iter_mut().enumerate() {
                *sample =
                    (std::f32::consts::TAU * 3.0 * index as f32 / UI_SCOPE_SAMPLES as f32).sin();
            }
            let mut spectrum = [0.0f32; UI_SPECTRUM_BINS];
            for (index, bin) in spectrum.iter_mut().enumerate() {
                *bin = -110.0 + 100.0 * index as f32 / UI_SPECTRUM_BINS as f32;
            }
            assert!(state.install_audio(
                UiAudioMetadata {
                    sequence: 1,
                    generation: 1,
                    device_time: 0.5,
                    stream_id: 1,
                    epoch: 1,
                    end_frame: 24_000,
                    sample_rate: 48_000,
                },
                UiAudioAnalysisSet {
                    master: UiAudioAnalysisFrame { scope, spectrum },
                    visuals: Vec::new(),
                    sides: Vec::new(),
                },
            ));
            // A stopped clock holds the picture still between the
            // two draws.
            state.stop();
            let written = format!("{{{}: {}}}", number.option, number.default);
            let plain = draw(painter.painter, "", &state, area);
            assert!(painted(&plain) > 0, "{} draws", painter.painter);
            assert_eq!(
                rows(&plain),
                rows(&draw(painter.painter, &written, &state, area)),
                "{} {written}",
                painter.painter
            );
            assert!(
                (number.min..=number.max).contains(&number.default),
                "{} {written} is inside its bounds",
                painter.painter
            );
            checked += 1;
        }
    }
    assert!(checked >= 8, "every terminal number is drawn");
}

#[cfg(feature = "video")]
mod video {
    //! The video painter: the clip a lane's sound names, its frame
    //! following the clock, and the poll that asks for each strip once.

    use super::super::*;
    use super::{Rect, draw, event, playing, rows};

    /// A two-frame strip: all red, then all blue.
    fn strip() -> rustel_runtime::video::VideoThumbnails {
        let red = [255, 0, 0, 255].repeat(4);
        let blue = [0, 0, 255, 255].repeat(4);
        rustel_runtime::video::VideoThumbnails::from_frames(2, 2, vec![(0.0, red), (0.5, blue)])
            .expect("strip")
    }

    fn clip_event(target_time: f64) -> UiScheduledEvent {
        let mut event = event(1, "0/1", "1/2", target_time);
        event.value = Some("s:clip.webm note:60".to_owned());
        event.label = None;
        // The lane's one visual is slot 0, the transpiler's first.
        event.ui_visuals = 1;
        event
    }

    /// The walk a voice resolved: `rate` seconds of the clip a second,
    /// from `begin` of it, to its end.
    fn walk(rate: f32, begin: f32) -> rustel_scheduler::TraceSampleWalk {
        rustel_scheduler::TraceSampleWalk {
            rate,
            begin,
            end: None,
            reversed: false,
            loop_secs: None,
            nudge_secs: 0.0,
        }
    }

    #[test]
    fn an_event_names_the_sound_its_chain_carries() {
        let mut event = clip_event(10.0);
        assert_eq!(event_clip_name(&event), Some("clip.webm".to_owned()));
        event.value = Some("note:60 gain:1".to_owned());
        assert_eq!(event_clip_name(&event), None, "no sound, no clip");
        event.value = Some("speed:2 s:loop.mkv s:again.webm".to_owned());
        assert_eq!(
            event_clip_name(&event),
            Some("loop.mkv".to_owned()),
            "the first sound"
        );
        // The pick the voice plays names the file the picture shows.
        event.value = Some("s:clips n:2 note:60".to_owned());
        assert_eq!(
            event_clip_name(&event),
            Some("clips:2".to_owned()),
            "n(2) is the third file, the name:2 spelling"
        );
        event.value = Some("s:clips n:2.5".to_owned());
        assert_eq!(
            event_clip_name(&event),
            Some("clips".to_owned()),
            "a fractional pick is no file index"
        );
        event.value = Some("s:take bank:reels n:1".to_owned());
        assert_eq!(
            event_clip_name(&event),
            Some("reels_take:1".to_owned()),
            "the voice plays `reels_take` of `.bank(\"reels\")`"
        );
    }

    #[test]
    fn a_bank_keyed_by_note_shows_the_clip_each_note_picks() {
        let at = |note: f64, time: f64| {
            let mut event = clip_event(time);
            event.onset_id = note as u64;
            event.value = Some(format!("s:keys note:{note}"));
            event.frequency_hz = Some(rustel_core::util::midi_to_freq(note) as f32);
            event
        };
        let mut state = playing(
            "$: note(\"48 50 60\").s(\"keys\")._video()",
            vec![at(48.0, 10.0), at(50.0, 10.2), at(60.0, 10.4)],
            0.0,
        );
        assert_eq!(state.video_names_to_ask(), vec!["keys".to_owned()]);
        // The library says the bank picks by note. Keys 52 and 48 are
        // as near to 50, and the first listed wins, as in the voice.
        assert!(state.install_video("keys", VideoEntry::ByNote(vec![52.0, 48.0, 60.0])));
        assert_eq!(
            state.video_names_to_ask(),
            vec!["keys note:48", "keys note:52", "keys note:60"]
        );
        assert!(
            state.video_feeds().is_empty(),
            "the bank is no clip, and no key has answered yet"
        );
        for key in ["keys note:48", "keys note:52", "keys note:60"] {
            assert!(state.install_video(key, VideoEntry::Ready(std::sync::Arc::new(strip()))));
        }
        assert_eq!(
            state.video_feeds(),
            vec!["keys note:48", "keys note:52", "keys note:60"]
        );
        assert!(state.video_feed_frame("keys note:52").is_some());

        // With no note, a `gm_` name plays at the voice's MIDI 48.
        let mut noteless = clip_event(10.0);
        noteless.value = Some("s:gm_keys".to_owned());
        let mut state = playing("$: s(\"gm_keys\")._video()", vec![noteless], 0.0);
        assert!(state.install_video("gm_keys", VideoEntry::ByNote(vec![36.0, 52.0])));
        assert_eq!(state.video_names_to_ask(), vec!["gm_keys note:52"]);
    }

    #[test]
    fn a_picture_larger_than_its_rows_still_fills_them() {
        // A real clip keeps up to 160 px on its long edge, while the
        // band's rows hold a fraction of that in points. The frame
        // must shrink into them, not collapse to a single cell.
        let frame = [80, 40, 160, 255].repeat(160 * 90);
        let wide = rustel_runtime::video::VideoThumbnails::from_frames(160, 90, vec![(0.0, frame)])
            .expect("strip");
        let mut state = playing("$: s(\"clip.webm\")._video()", vec![clip_event(10.0)], 0.0);
        assert!(state.install_video("clip.webm", VideoEntry::Ready(std::sync::Arc::new(wide))));
        let picture = draw("video", "", &state, Rect::new(0, 0, 80, 8));
        let painted = picture
            .content
            .iter()
            .filter(|cell| cell.fg == Color::Rgb(80, 40, 160))
            .count();
        assert!(
            painted > 100,
            "the shrunken frame filled the band: {painted} cells"
        );
    }

    /// The picture walks the way the voice resolved it, not the way
    /// the chain's text reads: a note or `loopAt` that speeds the sound
    /// speeds the picture, a reversed voice counts its `begin` from the
    /// clip's end, a slice holds where it stops the sound, a loop wraps
    /// where the voice's does, and a nudge waits.
    #[test]
    fn the_picture_follows_the_walk_the_voice_resolved() {
        use rustel_scheduler::TraceSampleWalk;
        let at = |walk: TraceSampleWalk, elapsed: f64| {
            let mut event = clip_event(10.0);
            event.sample = Some(walk);
            clip_position(&event, 10.0 + elapsed, 2.0)
        };
        let near = |shown: f64, expected: f64, what: &str| {
            assert!(
                (shown - expected).abs() < 1e-6,
                "{what}: {shown}, not {expected}"
            );
        };
        // The chain's text says no speed, and the voice walks at twice
        // the rate: half a second in is a second into the clip.
        near(at(walk(2.0, 0.0), 0.5), 1.0, "a note an octave up");
        let reversed = TraceSampleWalk {
            reversed: true,
            ..walk(1.0, 0.5)
        };
        near(
            at(reversed, 0.0),
            1.0,
            "a reversed begin(0.5) starts mid-clip",
        );
        near(at(reversed, 0.5), 0.5, "and walks back");
        let sliced = TraceSampleWalk {
            end: Some(0.25),
            ..walk(1.0, 0.0)
        };
        near(
            at(sliced, 1.5),
            0.5,
            "end(0.25) holds where the sound stops",
        );
        let looped = TraceSampleWalk {
            loop_secs: Some((0.5, 1.5)),
            ..walk(1.0, 0.0)
        };
        near(at(looped, 1.75), 0.75, "the loop wraps at its own end");
        let nudged = TraceSampleWalk {
            nudge_secs: 0.25,
            ..walk(1.0, 0.0)
        };
        near(at(nudged, 0.5), 0.25, "a nudge holds the start");
        near(at(walk(0.0, 0.5), 3.0), 1.0, "speed(0) stays at its begin");
    }

    /// A sound of a video lane with no picture is no clip: the dock
    /// does not list it, and while it plays the painter keeps the
    /// lane's clip, not a note about the drum.
    #[test]
    fn a_sound_with_no_picture_is_no_feed() {
        // The clip began 0.6 s ago, on its blue frame, and a drum of
        // the same lane sounds now.
        let mut drum = clip_event(10.0);
        drum.onset_id = 2;
        drum.value = Some("s:bd".to_owned());
        let mut state = playing(
            "$: s(\"clip.webm bd\")._video()",
            vec![clip_event(9.4), drum],
            0.0,
        );
        assert!(state.install_video("clip.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        assert!(state.install_video("bd", VideoEntry::NotVideo));
        assert_eq!(state.video_feeds(), ["clip.webm"]);
        assert!(
            state.video_names_to_ask().is_empty(),
            "no name is asked again"
        );
        let picture = draw("video", "", &state, Rect::new(0, 0, 20, 8));
        let blue = picture
            .content
            .iter()
            .filter(|cell| cell.fg == Color::Rgb(0, 0, 255))
            .count();
        assert!(blue > 100, "the clip shows while the drum plays: {blue}");
    }

    #[test]
    fn the_last_frame_stays_while_the_painter_has_nothing_newer() {
        // The blue frame shows 0.6 s into the clip.
        let mut state = playing("$: s(\"clip.webm\")._video()", vec![clip_event(9.4)], 0.0);
        assert!(state.install_video("clip.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        let blue = |state: &VisualState| {
            draw("video", "", state, Rect::new(0, 0, 20, 8))
                .content
                .iter()
                .filter(|cell| cell.fg == Color::Rgb(0, 0, 255))
                .count()
        };
        assert!(blue(&state) > 100, "the frame the clock shows");
        let place = |state: &VisualState| {
            state
                .video_feed_frame("clip.webm")
                .map(|(position, _)| position)
        };
        // Past the clip's last frame, at its end.
        let shown = place(&state);
        assert_eq!(shown, Some(0.5), "the dock's widget is at the same frame");
        // The events go, as they do between an edit and the new
        // score's first events, and the clip is asked for again.
        state.events.clear();
        state.videos.clear();
        assert!(blue(&state) > 100, "the frame stays, not a blank");
        assert_eq!(
            place(&state),
            None,
            "a feed with no strip has nothing to show"
        );
        assert!(state.install_video("clip.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        assert_eq!(
            place(&state),
            shown,
            "the widget holds its place too, not the poster"
        );
    }

    #[test]
    fn a_clip_that_has_not_decoded_says_so_and_a_refusal_names_itself() {
        let state = playing("$: s(\"clip.webm\")._video()", vec![clip_event(10.0)], 0.0);
        let waiting = draw("video", "", &state, Rect::new(0, 0, 40, 8));
        assert!(
            rows(&waiting).contains("waiting for clip.webm"),
            "says the clip is on its way"
        );
        let mut refused = playing("$: s(\"clip.webm\")._video()", vec![clip_event(10.0)], 0.0);
        assert!(refused.install_video(
            "clip.webm",
            VideoEntry::Failed("the picture is H.264".to_owned())
        ));
        let picture = draw("video", "", &refused, Rect::new(0, 0, 40, 8));
        assert!(
            rows(&picture).contains("H.264"),
            "the refusal is the note: {}",
            rows(&picture)
        );
    }

    #[test]
    fn the_poll_names_each_clip_once_and_stops_at_its_strip() {
        let mut state = playing("$: s(\"clip.webm\")._video()", vec![clip_event(10.0)], 0.0);
        let asks = state.video_names_to_ask();
        assert_eq!(asks, vec!["clip.webm".to_owned()]);
        // Another lane's sound is not this painter's to ask for: the
        // spiral's lane is slot 1.
        let mut other = clip_event(10.2);
        other.onset_id = 2;
        other.ui_visuals = 1_u64 << 1;
        other.value = Some("s:other.webm".to_owned());
        let wider = playing(
            "stack(s('clip.webm')._video(), s('other.webm')._spiral())",
            vec![clip_event(10.0), other],
            0.0,
        );
        assert_eq!(
            wider.video_names_to_ask(),
            vec!["clip.webm".to_owned()],
            "the spiral's sound is not asked for"
        );
        // The dock's widget lists what the painters asked for: the
        // spiral's lane is not a video lane, so its sound is no feed.
        let mut wider = wider;
        for name in wider.video_names_to_ask() {
            wider.note_video_ask(&name, false);
        }
        assert_eq!(wider.video_feeds(), vec!["clip.webm".to_owned()]);
        state.note_video_ask("clip.webm", false);
        assert_eq!(
            state.video_names_to_ask(),
            vec!["clip.webm".to_owned()],
            "an unanswered ask is asked again"
        );
        assert!(state.install_video("clip.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        assert!(
            state.video_names_to_ask().is_empty(),
            "a strip answers the ask"
        );
    }

    #[test]
    fn a_whole_stack_painter_asks_for_every_lane_s_clip() {
        // `all(video)` tags no event, so an untagged sound is its clip.
        let mut plain = clip_event(10.0);
        plain.ui_visuals = 0;
        let mut state = playing("$: s(\"clip.webm\")\nall(video)", vec![plain], 0.0);
        assert_eq!(state.video_names_to_ask(), vec!["clip.webm".to_owned()]);
        state.note_video_ask("clip.webm", false);
        assert_eq!(state.video_feeds(), vec!["clip.webm".to_owned()]);
        assert!(state.install_video("clip.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        assert!(state.video_feed_frame("clip.webm").is_some());
    }

    #[test]
    fn a_named_feed_shows_its_own_event_s_place_in_the_clip() {
        // The dock's widget and the detached window ask by name: the
        // position is the named clip's own event, not another's.
        let mut a_event = clip_event(10.0);
        a_event.value = Some("s:a.webm".to_owned());
        let mut state = playing(
            "stack(s('a.webm')._video(), s('b.webm')._video())",
            vec![a_event],
            0.0,
        );
        assert!(state.install_video("a.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        assert!(state.install_video("b.webm", VideoEntry::Ready(std::sync::Arc::new(strip()))));
        // `a.webm` has its event sounding now; `b.webm` has none, and
        // shows its poster frame - the clip's first.
        assert!(state.video_feed_frame("a.webm").is_some());
        let (position, _) = state
            .video_feed_frame("b.webm")
            .expect("a landed strip always has a frame to show");
        assert_eq!(position, 0.0, "the poster is the clip's first frame");
        assert_eq!(state.video_feeds(), vec!["a.webm", "b.webm"]);
    }

    #[test]
    fn a_clip_that_never_answers_is_said_so_and_left_alone() {
        let mut state = playing("$: s(\"clip.webm\")._video()", vec![clip_event(10.0)], 0.0);
        // A clip that decodes is not given up on, however long it takes.
        for _ in 0..=2 * u16::from(VIDEO_ASK_LIMIT) {
            assert!(!state.note_video_ask("clip.webm", true));
        }
        assert!(matches!(
            state.video_for("clip.webm"),
            Some(VideoEntry::Asking(_))
        ));
        let mut ran_out = false;
        for _ in 0..=VIDEO_ASK_LIMIT {
            ran_out = state.note_video_ask("clip.webm", false);
        }
        assert!(ran_out, "the last ask says the asking ran out");
        assert!(
            matches!(state.video_for("clip.webm"), Some(VideoEntry::Failed(_))),
            "the asking ran out"
        );
        assert!(
            state.video_names_to_ask().is_empty(),
            "a failed clip is not asked for again"
        );
        // A new score gives the clip its chance back: the failed note
        // is gone, and the next events ask again. A strip that lands
        // meanwhile comes straight from the library's own table.
        state.install_layout(
            rustel_runtime::ui_events::visual_layout("$: s(\"clip.webm\")._video().slow(2)", 2)
                .expect("layout"),
        );
        assert!(
            state.video_for("clip.webm").is_none(),
            "the new score holds no stale refusal"
        );
    }

    /// A video painter holds its last frame across an edit at its new
    /// slot. When a painter above it goes, it does not take that
    /// painter's frame.
    #[test]
    fn a_held_frame_follows_its_painter_to_its_new_slot() {
        let mut state = VisualState::default();
        let install = |state: &mut VisualState, source: &str, generation: u64| {
            state.install_layout_of(
                rustel_runtime::ui_events::visual_layout(source, generation).expect("layout"),
                std::sync::Arc::from(source),
            );
        };
        install(
            &mut state,
            "$: s(\"a.webm\")._video()\n$: s(\"b.webm\")._video()",
            1,
        );
        let strip = std::sync::Arc::new(strip());
        for (slot, name) in [(0, "a.webm"), (1, "b.webm")] {
            let frame = HeldFrame {
                name: name.to_owned(),
                strip: std::sync::Arc::clone(&strip),
                position: 0.0,
            };
            state.held_videos.get_mut().insert(Some(slot), frame);
        }
        install(&mut state, "$: s(\"b.webm\")._video()", 2);
        let held = state.held_videos.get_mut();
        let names: Vec<_> = held
            .iter()
            .map(|(slot, held)| (*slot, held.name.as_str()))
            .collect();
        assert_eq!(names, [(Some(0), "b.webm")]);
    }
}

#[test]
fn fscope_renders_frequency_bars_and_active_theme_tracks_triggered_events() {
    let mut state = VisualState::default();
    let layout =
        rustel_runtime::ui_events::visual_layout(r#"s("sawtooth")._fscope()"#, 1).expect("layout");
    state.install_layout(layout);
    state.start();

    let mut spectrum = [-100.0_f32; UI_SPECTRUM_BINS];
    for bin in &mut spectrum[UI_SPECTRUM_BINS / 4..UI_SPECTRUM_BINS / 2] {
        *bin = -6.0;
    }
    let frame = UiAudioAnalysisFrame {
        scope: [0.0; UI_SCOPE_SAMPLES],
        spectrum,
    };
    assert!(state.install_audio(
        UiAudioMetadata {
            sequence: 1,
            generation: 1,
            device_time: 1.0,
            stream_id: 1,
            epoch: 1,
            end_frame: 24_000,
            sample_rate: 48_000,
        },
        UiAudioAnalysisSet {
            master: frame.clone(),
            visuals: vec![(0, frame)],
            sides: Vec::new(),
        },
    ));

    let theme = Theme::built_in_default();
    let buffer = draw(
        "fscope",
        "{ scale: 0.9, pos: 0.5, lean: 0.5 }",
        &state,
        Rect::new(0, 0, 40, 6),
    );
    let drawn_cells = buffer
        .content
        .iter()
        .filter(|cell| cell.fg == theme.accent || cell.bg == theme.accent)
        .count();
    assert!(
        drawn_cells > 20,
        "expected fscope to draw spectrum bars, drew {drawn_cells} accent cells"
    );

    let mut e0 = event(1, "0/1", "1/2", 10.0);
    e0.theme = Some("night".to_owned());
    let mut e1 = event(2, "1/1", "3/2", 11.0);
    e1.theme = Some("paper".to_owned());
    let mut themed = playing(r#"s("bd sd").theme("<night paper>")"#, vec![e0, e1], 0.0);
    assert_eq!(themed.active_theme(), Some("night"));
    themed.stop();
    assert_eq!(themed.active_theme(), None);
}
