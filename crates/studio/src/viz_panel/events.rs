//! The events widget: every event as it is queued to sound, read as a
//! chain of what it carries.

use std::collections::VecDeque;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    widgets::Widget,
};
use unicode_width::UnicodeWidthChar;

use super::super::theme::{Theme, wash};
use super::super::visuals::VisualState;

/// Active SuperCollider Post Window state passed when the current scene is `.scd`.
#[derive(Clone, Copy, Debug)]
pub struct SuperColliderPost<'a> {
    pub lines: &'a VecDeque<String>,
    pub presets: &'a [String],
    pub playing: bool,
    pub evaluate_hint: &'a str,
}

/// The events as they are queued to sound, newest at the bottom, each a
/// chain of what it carries - the sound first, then its bank, then the
/// controls, abbreviated - wrapped onto the next row when the column is
/// too narrow. The newest event stays visible even in a short viewport:
/// what has sounded dim, what is sounding lit,
/// what is coming fainter still.
///
/// In SuperCollider mode (`sc_post.is_some()`), switches into a SuperCollider
/// Post Window displaying `.postln`/`.postf` output, server/interpreter
/// confirmations (`-> a SynthDef(...)`, `-> Ndef(...)`), errors, and live
/// firing `Synth(\name, [...])` events.
pub struct EventsView<'a> {
    pub state: &'a VisualState,
    pub theme: &'a Theme,
    pub sc_post: Option<SuperColliderPost<'a>>,
}

/// One event's chain, in cells: the head, then the rest as links.
fn event_chain(event: &rustel_runtime::ui_events::UiScheduledEvent) -> (String, Vec<String>) {
    // The controls in the order the pipeline set them - the value keeps
    // its keys as they were added, so `s("bd").bank("tr808").dec(.4)`
    // reads bd ▸ tr808 ▸ dec .4 and a chain written the other way round
    // reads the other way round: the order is the point, it says why a
    // chain does what it does.
    let links: Vec<String> = event
        .value
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|token| token.split_once(':'))
        .filter_map(|(key, value)| match key {
            // The desk's own bookkeeping is nothing to look at, and the
            // label heads the chain.
            "label" | "activeLabel" | "ui_visuals" | "analyze" => None,
            key if key.starts_with('_') => None,
            "s" | "bank" => Some(value.to_owned()),
            "note" | "n" => Some(format!("{key} {}", trim_number(value))),
            _ => Some(format!("{} {}", short_key(key), trim_number(value))),
        })
        .collect();
    let label = event
        .active_label
        .as_deref()
        .or(event.label.as_deref())
        .map(str::to_owned);
    match label {
        Some(label) => (label, links),
        None => {
            let mut links = links.into_iter();
            let head = links.next().unwrap_or_else(|| "·".to_owned());
            (head, links.collect())
        }
    }
}

/// Returns the `sc_synth` preset ID if `event` is an internal persistent SC keepalive ping.
fn sc_persistent_key(event: &rustel_runtime::ui_events::UiScheduledEvent) -> Option<String> {
    let mut is_persistent = false;
    let mut preset = None;
    for token in event.value.as_deref()?.split_whitespace() {
        let Some((key, value)) = token.split_once(':') else {
            continue;
        };
        if key == "_sc_persistent" {
            is_persistent = true;
        } else if key == "sc_synth" {
            preset = Some(value.to_owned());
        }
    }
    if is_persistent { preset } else { None }
}

/// A control's name the way a desk labels it.
fn short_key(key: &str) -> &str {
    match key {
        "decay" => "dec",
        "release" => "rel",
        "attack" => "atk",
        "sustain" => "sus",
        "gain" => "g",
        "speed" => "spd",
        "velocity" => "vel",
        "cutoff" => "lpf",
        "hcutoff" => "hpf",
        "resonance" => "res",
        "delay" => "dly",
        "delaytime" => "dlyt",
        "delayfeedback" => "dlyfb",
        "distort" => "dist",
        "orbit" => "o",
        "begin" => "beg",
        "legato" => "leg",
        other => other,
    }
}

/// `0.4` as `.4`, `1.0` as `1`, `0.250000` as `.25`; words as they are.
fn trim_number(value: &str) -> String {
    let Ok(number) = value.parse::<f64>() else {
        return value.to_owned();
    };
    if number.fract() == 0.0 && number.abs() < 1e9 {
        return format!("{}", number as i64);
    }
    let text = format!("{number:.3}");
    let text = text.trim_end_matches('0').trim_end_matches('.').to_owned();
    match text.strip_prefix("0.") {
        Some(rest) => format!(".{rest}"),
        None => match text.strip_prefix("-0.") {
            Some(rest) => format!("-.{rest}"),
            None => text,
        },
    }
}

/// The chain as rows of `width` cells: the head and as many links as fit
/// on the first row, the rest on rows under it, marked as a turn.
fn wrap_chain(head: &str, links: &[String], width: usize) -> Vec<String> {
    // Not a `const`: what this spells depends on the terminal, and a
    // console that cannot draw the arrow would print a row of boxes
    // between every link of the chain.
    let arrow = format!(" {} ", crate::terminal::symbol("▸"));
    let arrow = arrow.as_str();
    let turn = format!("  {} ", crate::terminal::symbol("↳"));
    let width = width.max(8);
    let mut rows = vec![head.chars().take(width).collect::<String>()];
    for link in links {
        let last = rows.last_mut().expect("a row");
        let joined = format!("{last}{arrow}{link}");
        if joined.chars().count() <= width {
            *last = joined;
        } else {
            let start = format!("{turn}{link}");
            rows.push(start.chars().take(width).collect());
        }
    }
    rows
}

impl Widget for EventsView<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        if let Some(post) = self.sc_post {
            render_supercollider_post(post, self.state, self.theme, area, buffer);
            return;
        }
        let theme = self.theme;
        let Some((now, _, _)) = self.state.current_clock() else {
            buffer.set_stringn(
                area.x,
                area.y,
                "…",
                usize::from(area.width),
                Style::default().fg(theme.muted),
            );
            return;
        };
        let mut events: Vec<_> = self
            .state
            .events()
            .filter(|event| event.target_time <= now + 0.25)
            .collect();
        events.sort_by(|a, b| {
            a.target_time
                .partial_cmp(&b.target_time)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let width = usize::from(area.width);
        let rows = usize::from(area.height);
        // Prefer whole events. The newest event must remain visible even
        // when its controls wrap beyond the entire viewport.
        let mut lines: Vec<(String, Style)> = Vec::new();
        let mut seen_sc_persistent: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for event in events.iter().rev() {
            if let Some(sc_id) = sc_persistent_key(event)
                && !seen_sc_persistent.insert(sc_id)
            {
                continue;
            }
            let (head, links) = event_chain(event);
            let mut chain = wrap_chain(&head, &links, width);
            if lines.len() + chain.len() > rows {
                if !lines.is_empty() {
                    break;
                }
                chain.truncate(rows);
                if let Some(last) = chain.last_mut() {
                    *last = format!(
                        "{}…",
                        last.chars()
                            .take(width.saturating_sub(1))
                            .collect::<String>()
                    );
                }
            }
            let colour = event
                .color
                .as_deref()
                .and_then(super::super::theme::parse_color)
                .unwrap_or_else(|| theme.label_colour(head.as_str()));
            let sounding = event.target_time <= now
                && now < event.target_time + event.duration_seconds.max(0.05);
            let style = if sounding {
                Style::default().fg(colour).add_modifier(Modifier::BOLD)
            } else if event.target_time > now {
                Style::default().fg(wash(theme.background, colour, 0.45))
            } else {
                Style::default().fg(wash(theme.background, colour, 0.7))
            };
            for row in chain.into_iter().rev() {
                lines.push((row, style));
            }
        }
        for (offset, (text, style)) in lines.iter().enumerate() {
            let y = area.bottom() - 1 - offset as u16;
            buffer.set_stringn(area.x, y, text, width, *style);
        }
    }
}

/// Format a queued SuperCollider hap cleanly as `Synth(\name, [\note, 60, \amp, .25])`.
fn format_sc_event(
    event: &rustel_runtime::ui_events::UiScheduledEvent,
    presets: &[String],
) -> Option<String> {
    let raw = event.value.as_deref()?;
    let mut synth_name: Option<String> = None;
    let mut is_persistent = false;
    let mut pairs: Vec<String> = Vec::new();
    let mut sc_pan: Option<String> = None;
    let mut orbit_pan: Option<String> = None;
    for token in raw.split_whitespace() {
        let Some((key, value)) = token.split_once(':') else {
            continue;
        };
        match key {
            "sc_synth" => {
                if let Ok(idx) = value.parse::<f64>() {
                    let i = idx.max(0.0) as usize;
                    synth_name = presets
                        .get(i)
                        .cloned()
                        .or_else(|| Some(format!("synth{i}")));
                }
            }
            "_sc_persistent" => is_persistent = true,
            "_sc_fx_keepalive" => return None,
            "note" => pairs.push(format!("\\note, {}", trim_number(value))),
            "freq" => pairs.push(format!("\\freq, {}", trim_number(value))),
            "gain" => pairs.push(format!("\\amp, {}", trim_number(value))),
            "_sc_pan" => sc_pan = Some(trim_number(value)),
            "pan" => {
                if let Ok(p) = value.parse::<f64>() {
                    let bipolar = ((p * 2.0) - 1.0).clamp(-1.0, 1.0);
                    orbit_pan = Some(trim_number(&format!("{bipolar:.3}")));
                }
            }
            "legato" => pairs.push(format!("\\legato, {}", trim_number(value))),
            _ => {}
        }
    }
    if let Some(pan) = sc_pan.or(orbit_pan) {
        pairs.push(format!("\\pan, {pan}"));
    }
    let name = synth_name?;
    if is_persistent {
        return Some(format!("-> running '{name}'"));
    }
    if let Some(ndef_name) = name.strip_prefix("__ndef_") {
        return if pairs.is_empty() {
            Some(format!("Ndef(\\{ndef_name})"))
        } else {
            Some(format!("Ndef(\\{ndef_name}).set({})", pairs.join(", ")))
        };
    }
    if pairs.is_empty() {
        Some(format!("Synth(\\{name})"))
    } else {
        Some(format!("Synth(\\{name}, [{}])", pairs.join(", ")))
    }
}

fn wrap_display_width(line: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    if line.is_empty() {
        return vec![String::new()];
    }
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut col = 0usize;
    for ch in line.chars() {
        let ch_width = ch.width().unwrap_or(0);
        if col > 0 && col + ch_width > width {
            rows.push(std::mem::take(&mut current));
            col = 0;
        }
        current.push(ch);
        col += ch_width;
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current);
    }
    rows
}

fn post_line_style(line: &str, theme: &Theme) -> Style {
    if line.starts_with("ERROR:") {
        Style::default()
            .fg(theme.error)
            .add_modifier(Modifier::BOLD)
    } else if line.starts_with("-> ") {
        Style::default().fg(theme.accent)
    } else if line.starts_with("Booting ") {
        Style::default().fg(theme.ok)
    } else {
        Style::default().fg(theme.foreground)
    }
}

fn render_supercollider_post(
    post: SuperColliderPost<'_>,
    state: &VisualState,
    theme: &Theme,
    area: Rect,
    buffer: &mut Buffer,
) {
    let width = usize::from(area.width);
    let max_rows = usize::from(area.height);
    if max_rows == 0 {
        return;
    }

    // Collect rows from the bottom up so we stop wrapping as soon as `max_rows`
    // rows are filled, keeping trailing `ERROR:` lines pinned at the bottom.
    let mut bottom_up: Vec<(String, Style)> = Vec::with_capacity(max_rows);
    let push_wrapped_bottom_up = |line: &str, style: Style, out: &mut Vec<(String, Style)>| {
        for wrapped in wrap_display_width(line, width).into_iter().rev() {
            if out.len() >= max_rows {
                break;
            }
            out.push((wrapped, style));
        }
    };

    let trailing_errors = post
        .lines
        .iter()
        .rev()
        .take_while(|line| line.starts_with("ERROR:"))
        .count();
    let split = post.lines.len().saturating_sub(trailing_errors);

    // 1. Trailing `ERROR:` lines anchored at the very bottom.
    for line in post.lines.iter().skip(split).rev() {
        if bottom_up.len() >= max_rows {
            break;
        }
        push_wrapped_bottom_up(line, post_line_style(line, theme), &mut bottom_up);
    }

    // 2. Live firing SuperCollider synth events while transport is running.
    let mut had_live = false;
    if bottom_up.len() < max_rows
        && post.playing
        && let Some((now, _, _)) = state.current_clock()
    {
        let mut live: Vec<_> = state
            .events()
            .filter(|ev| ev.target_time <= now + 0.25)
            .collect();
        live.sort_by(|a, b| a.target_time.total_cmp(&b.target_time));
        let recent = &live[live.len().saturating_sub(6)..];
        let mut formatted_live: Vec<(String, Style)> = Vec::new();
        for ev in recent {
            if let Some(line) = format_sc_event(ev, post.presets) {
                let sounding =
                    ev.target_time <= now && now < ev.target_time + ev.duration_seconds.max(0.05);
                let style = if sounding {
                    Style::default().fg(theme.ok).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(wash(theme.background, theme.foreground, 0.6))
                };
                if line.starts_with("-> running ")
                    && let Some(existing) =
                        formatted_live.iter_mut().find(|(prev, _)| prev == &line)
                {
                    existing.1 = style;
                    continue;
                }
                formatted_live.push((line, style));
            }
        }
        if !formatted_live.is_empty() {
            had_live = true;
            for (line, style) in formatted_live.into_iter().rev() {
                if bottom_up.len() >= max_rows {
                    break;
                }
                push_wrapped_bottom_up(&line, style, &mut bottom_up);
            }
            if split > 0 && bottom_up.len() < max_rows {
                let rule = "─".repeat(width.min(16));
                bottom_up.push((rule, Style::default().fg(theme.muted)));
            }
        }
    }

    // 3. Interpreter & server post lines (`.postln`, `.postf`, `-> a SynthDef(...)`).
    for line in post.lines.iter().take(split).rev() {
        if bottom_up.len() >= max_rows {
            break;
        }
        push_wrapped_bottom_up(line, post_line_style(line, theme), &mut bottom_up);
    }

    if bottom_up.is_empty() && !had_live {
        buffer.set_stringn(
            area.x,
            area.y,
            "SuperCollider Post Window",
            width,
            Style::default().fg(theme.accent),
        );
        if max_rows > 1 {
            let hint = if post.evaluate_hint.is_empty() {
                "Evaluate to run".to_owned()
            } else {
                format!("{} to evaluate", post.evaluate_hint)
            };
            buffer.set_stringn(
                area.x,
                area.y + 1,
                &hint,
                width,
                Style::default().fg(theme.muted),
            );
        }
        return;
    }

    bottom_up.reverse();
    for (idx, (text, style)) in bottom_up.iter().enumerate() {
        let y = area.y + idx as u16;
        if y >= area.bottom() {
            break;
        }
        buffer.set_stringn(area.x, y, text, width, *style);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event_with(value: &str) -> rustel_runtime::ui_events::UiScheduledEvent {
        rustel_runtime::ui_events::UiScheduledEvent {
            onset_id: 1,
            generation: 1,
            whole_begin: "0".into(),
            whole_end: "1".into(),
            part_begin: "0".into(),
            part_end: "1".into(),
            target_time: 0.0,
            duration_seconds: 0.5,
            value: Some(value.to_owned()),
            color: None,
            label: None,
            active_label: None,
            theme: None,
            group_update: false,
            scale: None,
            frequency_hz: None,
            gain: None,
            sample: None,
            lane: None,
            score_part: None,
            sound: None,
            ui_visuals: 0,
            context: Vec::new(),
        }
    }

    #[test]
    fn long_event_controls_remain_visible_in_a_vertical_viewport() {
        use rustel_runtime::ui_events::{UiEventBatch, UiScheduledEvent};
        let source = r#"$: note(`< [e5@2 d5 e5 g5@2 e5 d5] [c5 d5 e5 g5 a5@2 g5 e5] [e5 g5 a5@2 g5 e5 d5 c5] [g5@2 e5 d5 c5@2 d5 e5] >`)
            .s("supersaw").unison(6).detune(0.28).spread(0.9)
            .lpf(sine.range(1800,5200).slow(16))
            .attack(0.02).decay(0.25).sustain(0.45).release(0.35)
            .gain(0.38).delay(0.5).delaytime(0.375).delayfeedback(0.38)
            .room(0.55).vib(4).vibmod(0.12).orbit(4)._pitchwheel()"#;
        let mut session = rustel_runtime::Session::new().unwrap();
        session.evaluate(source).unwrap();
        let generation = session.generation();
        let envelope = rustel_runtime::ui_events::visual_layout(source, generation).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let events = session
            .preview_traces(0.0, 1.0, generation)
            .unwrap()
            .iter()
            .map(|trace| UiScheduledEvent::from_trace(trace, session.cps()).unwrap())
            .collect();
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(state.install_batch(
            UiEventBatch::new(0.0, 0.0, session.cps(), generation, revision, events, 0).unwrap()
        ));
        state.stop();
        for (width, height) in [(24, 36), (24, 5), (120, 6)] {
            let area = Rect::new(3, 2, width, height);
            let mut buffer = Buffer::empty(area);
            EventsView {
                state: &state,
                theme: &Theme::default(),
                sc_post: None,
            }
            .render(area, &mut buffer);
            let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(text.contains("supersaw"), "{width}x{height}: {text}");
            if height == 5 {
                assert!(text.contains('…'));
            }
            if height == 36 {
                assert!(text.contains("o 4"), "the whole event fits: {text}");
            }
        }
    }

    #[test]
    fn wrapped_events_use_same_width_ascii_arrows_on_conhost() {
        use rustel_runtime::ui_events::UiEventBatch;

        let envelope = rustel_runtime::ui_events::visual_layout("$: s(\"bd\")", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let event = event_with("s:bd bank:tr808 decay:0.4 gain:1.0 orbit:0 cutoff:1200.5");
        let (head, links) = event_chain(&event);
        let modern = wrap_chain(&head, &links, 22);
        let _symbols = crate::terminal::ForceSymbolsForTest::set(false);
        let plain = wrap_chain(&head, &links, 22);
        assert_eq!(
            plain,
            ["bd > tr808 > dec .4", "  > g 1 > o 0", "  > lpf 1200.5"]
        );
        assert_eq!(
            plain
                .iter()
                .map(|row| row.chars().count())
                .collect::<Vec<_>>(),
            modern
                .iter()
                .map(|row| row.chars().count())
                .collect::<Vec<_>>()
        );

        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(
            state.install_batch(
                UiEventBatch::new(0.0, 0.0, 1.0, 1, revision, vec![event], 0).unwrap()
            )
        );
        state.stop();
        let area = Rect::new(3, 2, 22, 3);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::default(),
            sc_post: None,
        }
        .render(area, &mut buffer);
        let rendered: Vec<String> = buffer
            .content
            .chunks(usize::from(area.width))
            .map(|row| {
                row.iter()
                    .map(|cell| cell.symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect();
        assert_eq!(rendered, plain);
        assert!(rendered.iter().all(|row| row.is_ascii()));
    }

    /// An event's value text becomes a chain: the sound first, the bank
    /// next, the controls abbreviated with their numbers trimmed, and the
    /// desk's own keys left out; the chain wraps at the arrows and never
    /// cuts a link.
    #[test]
    fn an_event_reads_as_a_wrapped_chain() {
        let mut event =
            event_with("s:bd bank:tr808 decay:0.4 gain:1.0 _pianoroll:1 orbit:0 cutoff:1200.5");
        let (head, links) = event_chain(&event);
        assert_eq!(head, "bd");
        assert_eq!(links, ["tr808", "dec .4", "g 1", "o 0", "lpf 1200.5"]);
        let rows = wrap_chain(&head, &links, 22);
        assert_eq!(
            rows,
            ["bd ▸ tr808 ▸ dec .4", "  ↳ g 1 ▸ o 0", "  ↳ lpf 1200.5"]
        );
        // The pipeline's order is kept: a sound set after its controls
        // comes after them, which is what the chain is for.
        event.value = Some("decay:0.4 note:c3 s:sawtooth release:0.25".to_owned());
        let (head, links) = event_chain(&event);
        assert_eq!(head, "dec .4");
        assert_eq!(links, ["note c3", "sawtooth", "rel .25"]);
        // A label the score gave heads the chain instead.
        event.label = Some("lead".to_owned());
        let (head, links) = event_chain(&event);
        assert_eq!(head, "lead");
        assert_eq!(links.len(), 4);
        assert_eq!(trim_number("0.250000"), ".25");
        assert_eq!(trim_number("-0.5"), "-.5");
        assert_eq!(trim_number("bd"), "bd");
    }

    #[test]
    fn events_pane_keeps_a_monochrome_theme_monochrome() {
        use ratatui::style::Color;
        use rustel_runtime::ui_events::UiEventBatch;

        #[cfg(feature = "themes")]
        let mono = Theme::built_in("mono").expect("bundled mono theme");
        #[cfg(not(feature = "themes"))]
        let mono = {
            let mut theme = Theme::default();
            theme.background = Color::Rgb(0, 0, 0);
            theme.foreground = Color::Rgb(255, 255, 255);
            theme.accent = Color::Rgb(255, 255, 255);
            theme.ok = Color::Rgb(255, 255, 255);
            theme.event = Color::Rgb(255, 255, 255);
            theme.syntax.text = Color::Rgb(255, 255, 255);
            theme.syntax.string = Color::Rgb(224, 224, 224);
            theme.syntax.number = Color::Rgb(255, 255, 255);
            theme.syntax.punctuation = Color::Rgb(176, 176, 176);
            theme.syntax.keyword = None;
            theme.syntax.function = None;
            theme
        };

        let envelope = rustel_runtime::ui_events::visual_layout("$: s(\"bd sd\")", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        // Cover past, sounding, and upcoming events across several sound names.
        let mut past = event_with("s:bd");
        past.onset_id = 1;
        past.target_time = -1.0;
        let mut sounding = event_with("s:sd");
        sounding.onset_id = 2;
        sounding.target_time = 0.0;
        let mut upcoming = event_with("s:hh");
        upcoming.onset_id = 3;
        upcoming.target_time = 0.1;
        let mut explicit = event_with("s:cp");
        explicit.onset_id = 4;
        explicit.generation = 2;
        explicit.target_time = 0.0;
        explicit.color = Some("red".to_owned());

        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(
            state.install_batch(
                UiEventBatch::new(
                    0.0,
                    0.0,
                    1.0,
                    1,
                    revision,
                    vec![past, sounding, upcoming],
                    0
                )
                .unwrap()
            )
        );
        state.stop();

        let area = Rect::new(0, 0, 16, 4);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &mono,
            sc_post: None,
        }
        .render(area, &mut buffer);

        let painted: Vec<_> = buffer
            .content
            .iter()
            .filter(|cell| !cell.symbol().trim().is_empty())
            .collect();
        assert!(!painted.is_empty());
        for cell in painted {
            match cell.fg {
                Color::Rgb(r, g, b) => {
                    assert_eq!(
                        (r, g, b),
                        (r, r, r),
                        "mono events cell {:?} had chromatic fg {:?}",
                        cell.symbol(),
                        cell.fg
                    );
                }
                other => panic!("unexpected non-RGB fg on mono theme: {other:?}"),
            }
        }

        // An explicit `.color(...)` in the score still applies.
        let envelope =
            rustel_runtime::ui_events::visual_layout("$: s(\"cp\").color(\"red\")", 2).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(state.install_batch(
            UiEventBatch::new(0.0, 0.0, 1.0, 2, revision, vec![explicit], 0).unwrap()
        ));
        state.stop();
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &mono,
            sc_post: None,
        }
        .render(area, &mut buffer);
        let red = crate::theme::parse_color("red").expect("named red");
        assert!(
            buffer
                .content
                .iter()
                .any(|cell| cell.symbol() == "c" && cell.fg == red),
            "explicit event color should remain honoured"
        );
    }

    #[cfg(feature = "themes")]
    #[test]
    fn events_pane_keeps_terminal_theme_on_terminal_palette() {
        use ratatui::style::Color;
        use rustel_runtime::ui_events::UiEventBatch;

        let terminal = Theme::built_in("terminal").expect("bundled terminal theme");
        let envelope = rustel_runtime::ui_events::visual_layout("$: s(\"bd sd\")", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let mut bd = event_with("s:bd");
        bd.onset_id = 1;
        let mut sd = event_with("s:sd");
        sd.onset_id = 2;
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(state.install_batch(
            UiEventBatch::new(0.0, 0.0, 1.0, 1, revision, vec![bd, sd], 0).unwrap()
        ));
        state.stop();

        let area = Rect::new(0, 0, 16, 4);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &terminal,
            sc_post: None,
        }
        .render(area, &mut buffer);

        let painted: Vec<_> = buffer
            .content
            .iter()
            .filter(|cell| !cell.symbol().trim().is_empty())
            .collect();
        assert!(!painted.is_empty());
        for cell in painted {
            assert!(
                !matches!(cell.fg, Color::Rgb(_, _, _)),
                "terminal theme invented truecolour fg {:?} for {:?}",
                cell.fg,
                cell.symbol()
            );
        }
    }

    #[test]
    fn supercollider_post_window_renders_post_lines_and_live_synth_events() {
        use rustel_runtime::ui_events::UiEventBatch;

        let envelope = rustel_runtime::ui_events::visual_layout("// sc", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let ev = event_with("sc_synth:0 note:60 freq:261.626 gain:0.25");
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(
            state
                .install_batch(UiEventBatch::new(0.0, 0.0, 0.5, 1, revision, vec![ev], 0).unwrap())
        );
        state.stop();

        let post_lines = VecDeque::from(vec![
            "Booting server 'localhost' (Rustel native DSP)".to_owned(),
            "hello post window".to_owned(),
            "-> a SynthDef('gabberkick')".to_owned(),
        ]);
        let presets = vec!["gabberkick".to_owned()];
        let area = Rect::new(0, 0, 56, 8);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::built_in_default(),
            sc_post: Some(SuperColliderPost {
                lines: &post_lines,
                presets: &presets,
                playing: true,
                evaluate_hint: "Ctrl+Enter",
            }),
        }
        .render(area, &mut buffer);

        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("Booting server"), "missing boot line: {text}");
        assert!(text.contains("hello post window"), "missing postln: {text}");
        assert!(
            text.contains("-> a SynthDef('gabberkick')"),
            "missing SynthDef post: {text}"
        );
        assert!(
            text.contains("Synth(\\gabberkick,"),
            "missing resolved SC live event: {text}"
        );
    }

    #[test]
    fn supercollider_post_window_deduplicates_persistent_running_lines() {
        use rustel_runtime::ui_events::UiEventBatch;

        let envelope = rustel_runtime::ui_events::visual_layout("// sc", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let mut ev1 = event_with("sc_synth:0 _sc_persistent:1");
        ev1.onset_id = 1;
        ev1.target_time = -1.0;
        let mut ev2 = event_with("sc_synth:0 _sc_persistent:1");
        ev2.onset_id = 2;
        ev2.target_time = 0.0;
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(state.install_batch(
            UiEventBatch::new(0.0, 0.0, 0.5, 1, revision, vec![ev1, ev2], 0).unwrap()
        ));
        state.stop();

        let post_lines = VecDeque::from(vec!["-> Ndef('drone')".to_owned()]);
        let presets = vec!["drone".to_owned()];
        let area = Rect::new(0, 0, 48, 8);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::built_in_default(),
            sc_post: Some(SuperColliderPost {
                lines: &post_lines,
                presets: &presets,
                playing: true,
                evaluate_hint: "Ctrl+Enter",
            }),
        }
        .render(area, &mut buffer);

        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert_eq!(
            text.matches("-> running 'drone'").count(),
            1,
            "duplicate persistent ping lines should collapse to one: {text}"
        );
    }

    #[test]
    fn strudel_events_view_deduplicates_sc_persistent_keepalives() {
        use rustel_runtime::ui_events::UiEventBatch;

        let envelope = rustel_runtime::ui_events::visual_layout("s(\"bd\")", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let mut ev1 = event_with("sc_synth:3 _sc_persistent:1 gain:1 sustain:1");
        ev1.onset_id = 1;
        ev1.target_time = -0.5;
        let mut ev2 = event_with("sc_synth:3 _sc_persistent:1 gain:1 sustain:1");
        ev2.onset_id = 2;
        ev2.target_time = 0.0;
        let mut ev3 = event_with("s:bd gain:0.7");
        ev3.onset_id = 3;
        ev3.target_time = 0.0;
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(state.install_batch(
            UiEventBatch::new(0.0, 0.0, 0.5, 1, revision, vec![ev1, ev2, ev3], 0).unwrap()
        ));
        state.stop();

        let area = Rect::new(0, 0, 48, 8);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::built_in_default(),
            sc_post: None,
        }
        .render(area, &mut buffer);

        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert_eq!(
            text.matches("sc_synth 3").count(),
            1,
            "persistent SC keepalives should collapse to one in Strudel Events view: {text}"
        );
    }

    #[test]
    fn supercollider_post_window_pins_trailing_error_above_live_event_scroll() {
        use rustel_runtime::ui_events::UiEventBatch;

        let envelope = rustel_runtime::ui_events::visual_layout("// sc", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let events: Vec<_> = (0..6)
            .map(|i| {
                let mut ev = event_with("sc_synth:0 note:60 freq:261.626 gain:0.25");
                ev.onset_id = i + 1;
                ev.target_time = -0.1 * (6 - i) as f64;
                ev
            })
            .collect();
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(
            state.install_batch(UiEventBatch::new(0.0, 0.0, 0.5, 1, revision, events, 0).unwrap())
        );
        state.stop();

        let post_lines = VecDeque::from(vec![
            "-> a SynthDef('arp')".to_owned(),
            "ERROR: supercollider: expected ')'".to_owned(),
        ]);
        let presets = vec!["arp".to_owned()];
        let area = Rect::new(0, 0, 44, 4);
        let mut buffer = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::built_in_default(),
            sc_post: Some(SuperColliderPost {
                lines: &post_lines,
                presets: &presets,
                playing: true,
                evaluate_hint: "Ctrl+Enter",
            }),
        }
        .render(area, &mut buffer);

        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(
            text.contains("ERROR: supercollider:"),
            "trailing ERROR must remain visible in short viewport: {text}"
        );
    }

    #[test]
    fn supercollider_post_window_hides_live_events_when_stopped_and_formats_bipolar_pan() {
        use rustel_runtime::ui_events::UiEventBatch;

        let envelope = rustel_runtime::ui_events::visual_layout("// sc", 1).unwrap();
        let revision = envelope.ui_layout.source_revision.clone();
        let ev = event_with("sc_synth:0 note:60 freq:261.626 gain:0.25 _sc_pan:-0.35");
        let mut state = VisualState::default();
        state.install_layout(envelope);
        state.start();
        assert!(
            state
                .install_batch(UiEventBatch::new(0.0, 0.0, 0.5, 1, revision, vec![ev], 0).unwrap())
        );

        let post_lines = VecDeque::from(vec!["-> Pdef('bass')".to_owned()]);
        let presets = vec!["bass".to_owned()];
        let area = Rect::new(0, 0, 64, 6);

        // Playing: shows live Synth event with native SC bipolar pan (`-.35`).
        let mut playing_buf = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::built_in_default(),
            sc_post: Some(SuperColliderPost {
                lines: &post_lines,
                presets: &presets,
                playing: true,
                evaluate_hint: "Ctrl+Enter",
            }),
        }
        .render(area, &mut playing_buf);
        let playing_text: String = playing_buf.content.iter().map(|c| c.symbol()).collect();
        assert!(
            playing_text.contains(r"\pan, -.35"),
            "expected native SC bipolar pan in Post Window: {playing_text}"
        );

        // Stopped: hides stale live traffic while keeping post log lines.
        let mut stopped_buf = Buffer::empty(area);
        EventsView {
            state: &state,
            theme: &Theme::built_in_default(),
            sc_post: Some(SuperColliderPost {
                lines: &post_lines,
                presets: &presets,
                playing: false,
                evaluate_hint: "Ctrl+Enter",
            }),
        }
        .render(area, &mut stopped_buf);
        let stopped_text: String = stopped_buf.content.iter().map(|c| c.symbol()).collect();
        assert!(stopped_text.contains("-> Pdef('bass')"));
        assert!(
            !stopped_text.contains("Synth("),
            "stopped Post Window must hide stale live Synth rows: {stopped_text}"
        );
    }
}
