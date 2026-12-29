use super::*;

/// Where the chips rest and how many are off each end of the strip.
pub struct SceneStripLayout {
    pub hits: Vec<Rect>,
    /// Chips before the first one drawn, and after the last.
    pub before: usize,
    pub after: usize,
}

impl SceneStripLayout {
    /// A counter's number and arrow share the same target.
    pub(crate) fn counter_step(&self, area: Rect, x: u16, y: u16) -> Option<isize> {
        if y != area.y || !area.contains((x, y).into()) {
            return None;
        }
        if self.before > 0 && x - area.x < STRIP_MARKER {
            Some(-1)
        } else if self.after > 0 && area.right() - x <= STRIP_MARKER {
            Some(1)
        } else {
            None
        }
    }

    fn visible(&self, index: usize) -> Option<Rect> {
        self.hits.get(index).copied().filter(|hit| !hit.is_empty())
    }

    /// Cross a neighbour's original midpoint to displace it. Its animation
    /// must never change the drop target under a stationary pointer.
    pub(crate) fn drop_index(&self, from: usize, x: u16) -> Option<usize> {
        self.visible(from)?;
        let mut target = from;
        for (index, hit) in self.hits.iter().enumerate() {
            if hit.is_empty() {
                continue;
            }
            let middle = hit.x + hit.width / 2;
            if index < from && x <= middle {
                return Some(index);
            }
            if index > from && x >= middle {
                target = index;
            }
        }
        Some(target)
    }
}

/// One frame of a drag preview or a keyboard move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabSlide {
    /// The original slot of the tab.
    pub from: usize,
    /// The previous drop target, initially the original slot.
    pub previous: usize,
    /// The new slot of the tab.
    pub to: usize,
    /// Linear progress from zero to one.
    pub progress: f32,
    /// The held tab's left column during a drag. A keyboard move has
    /// already changed the chip order and leaves this empty.
    pub grab_x: Option<u16>,
}

/// Ease out on the terminal cell grid.
fn slide_cell(start: u16, end: u16, progress: f32) -> u16 {
    let t = 1.0 - (1.0 - progress.clamp(0.0, 1.0)).powi(2);
    (f32::from(start) + t * (f32::from(end) - f32::from(start))).round() as u16
}

impl TabSlide {
    /// Move only this frame's rectangles. Paint the moving chip last.
    fn place(self, layout: &mut SceneStripLayout, returning: f32) -> Option<usize> {
        let held = if self.grab_x.is_some() {
            self.from
        } else {
            self.to
        };
        let tab = layout.visible(held)?;
        let previous = layout.visible(self.previous)?;
        layout.visible(self.to)?;
        let hits = &mut layout.hits;

        let glide = |start, end| slide_cell(start, end, self.progress);
        hits[held].x = if let Some(x) = self.grab_x {
            let left = hits.iter().find(|hit| !hit.is_empty())?.x;
            let right = hits.iter().rfind(|hit| !hit.is_empty())?.right();
            x.clamp(left, right - tab.width)
        } else {
            let start = if self.previous > held {
                previous.right() - tab.width
            } else {
                previous.x
            };
            glide(start, tab.x)
        };

        // Every crossed neighbour moves by the width of the held tab,
        // even when the neighbours have different widths.
        let distance = tab.width + STRIP_SEPARATOR;
        for (index, hit) in hits.iter_mut().enumerate() {
            if hit.is_empty() || index == held {
                continue;
            }
            let at = |slot| {
                if held < index && index <= slot {
                    hit.x - distance
                } else if slot <= index && index < held {
                    hit.x + distance
                } else {
                    hit.x
                }
            };
            let displaced = glide(at(self.previous), at(self.to));
            hit.x = slide_cell(displaced, hit.x, returning);
        }
        Some(held)
    }
}

/// Columns kept at each end for the `‹2` and `3›` counters.
const STRIP_MARKER: u16 = 3;

/// One dim separator cell between adjacent chips.
const STRIP_SEPARATOR: u16 = 1;

/// Leave a cell on each side of the close mark, even while it is hidden.
const TAB_TAIL: &str = "   ";

/// How much of its own colour the fill behind a held tab takes.
const HELD_FILL: f32 = 0.22;

/// How a tab, and the title of its pane, read in `colour`: filled where the
/// caret is, and a dim fill of the same colour where it is not. A theme with
/// no ground of its own has nothing to tint, so the dim one keeps the colour
/// alone. The tab and the title both come here, so the two always match.
pub(super) fn pane_style(theme: &Theme, colour: Color, focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(theme.fill_text())
            .bg(colour)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(colour)
            .bg(crate::theme::mix(theme.surface, colour, HELD_FILL))
    }
}

/// Where each chip of the strip lands, computed the same way it is drawn.
/// A chip is `▶1 name ♪c1/10 ●` followed by the close mark's padding.
///
/// By default the strip follows the current chip, without clipping any tab.
pub fn scene_strip_layout(area: Rect, chips: &[SceneChip]) -> SceneStripLayout {
    scene_strip_layout_from(area, chips, None)
}

/// While browsing, start at the requested tab even if that puts the
/// current score off the strip. Drawing, clicking and dragging all use it.
pub(crate) fn scene_strip_layout_from(
    area: Rect,
    chips: &[SceneChip],
    start: Option<usize>,
) -> SceneStripLayout {
    let empty = || SceneStripLayout {
        hits: vec![Rect::default(); chips.len()],
        before: 0,
        after: 0,
    };
    if area.is_empty() || chips.is_empty() {
        return empty();
    }
    let widths: Vec<u16> = chips
        .iter()
        .enumerate()
        .map(|(index, chip)| UnicodeWidthStr::width(chip_text(index, chip, None).as_str()) as u16)
        .collect();
    let current = chips.iter().position(|chip| chip.current).unwrap_or(0);

    // Seat as many as fit from `first`, and say whether `current` is among
    // them. Padding precedes the first chip; separators sit between chips.
    let seat = |first: usize, left: u16, right: u16| {
        let mut hits = vec![Rect::default(); chips.len()];
        let mut x = area.x.saturating_add(1).saturating_add(left);
        let mut last = first;
        for (index, width) in widths.iter().enumerate().skip(first) {
            if *width > area.right().saturating_sub(right).saturating_sub(x) {
                break;
            }
            hits[index] = Rect::new(x, area.y, *width, 1);
            x = x.saturating_add(*width).saturating_add(STRIP_SEPARATOR);
            last = index;
        }
        (hits, last)
    };

    // Everything at once, if it fits.
    let (hits, last) = seat(0, 0, 0);
    if last + 1 == chips.len() && !hits[chips.len() - 1].is_empty() {
        return SceneStripLayout {
            hits,
            before: 0,
            after: 0,
        };
    }

    // Otherwise scroll the least that keeps the current chip on screen,
    // so the strip only moves when it has to and the chips before the
    // current one stay put as long as they can.
    let mut first = start.unwrap_or(0).min(chips.len() - 1);
    loop {
        let left = if first == 0 { 0 } else { STRIP_MARKER };
        let (hits, last) = seat(first, left, STRIP_MARKER);
        if start.is_some() || !hits[current].is_empty() || first >= current {
            return SceneStripLayout {
                hits,
                before: first,
                after: chips.len().saturating_sub(last + 1),
            };
        }
        first += 1;
    }
}

/// The chip rectangles alone, for callers that only hit-test.
pub fn scene_strip_hits(area: Rect, chips: &[SceneChip]) -> Vec<Rect> {
    scene_strip_layout(area, chips).hits
}

fn chip_text(index: usize, chip: &SceneChip, renaming: Option<&str>) -> String {
    // A prebake wears its own mark and no number: it is not one of the
    // sixteen, and there is no key that plays it.
    let (marker, number) = match chip.prebake {
        Some(_) => (PREBAKE_GLYPH.to_string(), String::new()),
        None if chip.replay => (REPLAY_GLYPH.to_string(), String::new()),
        None => {
            let marker = if chip.armed.is_some() {
                "»"
            } else if chip.playing {
                "▶"
            } else {
                " "
            };
            (marker.to_owned(), (index + 1).to_string())
        }
    };
    let name = match (renaming, &chip.collab) {
        (Some(draft), _) => format!("{draft}{}", crate::terminal::symbol("▏")),
        (None, Some(collab)) => format!("{} · {}", chip.name, collab.target),
        (None, None) => chip.name.clone(),
    };
    let pad = chip
        .pad
        .as_deref()
        .map(|pad| format!(" ♪{pad}"))
        .unwrap_or_default();
    let dirty = if chip.dirty {
        format!(" {}", crate::terminal::symbol("●"))
    } else {
        String::new()
    };
    let errors = if chip.errors { " !" } else { "" };
    let rewind = if chip.rewind {
        format!(" {}", crate::terminal::symbol("⟲"))
    } else {
        String::new()
    };
    let armed = chip
        .armed
        .map(|cycles| format!(" in {cycles:.1}"))
        .unwrap_or_default();
    let badge = if let Some(collab) = &chip.collab {
        let icon = crate::terminal::symbol("◆");
        if collab.connected {
            format!(" {icon}{}", collab.people)
        } else {
            format!(" {icon}…")
        }
    } else if chip.web_compat {
        " WEB".to_owned()
    } else {
        String::new()
    };
    format!("{marker}{number} {name}{badge}{rewind}{pad}{dirty}{armed}{errors}{TAB_TAIL}")
}

/// One chip follows the pointer above all panels. The release point stays
/// fixed while the chip returns to the strip or the original pane title.
#[derive(Clone, Copy)]
pub(crate) struct LiftedTab {
    pub index: usize,
    pub pointer: (u16, u16),
    pub offset: u16,
    pub home: (u16, u16),
    pub progress: f32,
}

impl LiftedTab {
    pub(crate) fn paint(self, buffer: &mut Buffer, chips: &[SceneChip], theme: &Theme) {
        let Some(chip) = chips.get(self.index) else {
            return;
        };
        let area = buffer.area;
        if area.is_empty() {
            return;
        }
        let text = chip_text(self.index, chip, None);
        let width = text.width().min(usize::from(area.width)) as u16;
        // A title can be much wider than its tab. Keep the mouse over
        // the name even if the press landed in the blank part of the title.
        let offset = if self.offset < width {
            self.offset
        } else {
            width / 2
        };
        let x = slide_cell(
            self.pointer.0.saturating_sub(offset),
            self.home.0,
            self.progress,
        )
        .clamp(area.x, area.right() - width);
        let y =
            slide_cell(self.pointer.1, self.home.1, self.progress).clamp(area.y, area.bottom() - 1);
        let colour = chip
            .pane
            .map_or(theme.accent, |pane| theme.pane_colour(pane));
        let style = pane_style(theme, colour, true);
        // Clear the lead cell if a wide glyph crosses the chip's left edge.
        if x > area.x && buffer[(x - 1, y)].symbol().width() > 1 {
            buffer[(x - 1, y)].set_symbol(" ");
        }
        let rect = Rect::new(x, y, width, 1);
        clear_overlay(buffer, rect, style);
        buffer.set_stringn(x, y, text, usize::from(width), style);
    }
}

/// The scene strip: one chip per scene, the current one lit, the sounding
/// one marked, and the chords that drive it at the right.
pub(super) struct SceneStrip<'a> {
    pub keybinds: &'a crate::keybinds::Keybinds,
    pub(super) first: Option<usize>,
    pub(super) chips: &'a [SceneChip],
    pub(super) mode: &'a SceneStripMode,
    pub(super) slide: Option<TabSlide>,
    pub(super) lifted: Option<LiftedTab>,
    pub(super) split: bool,
    pub(super) capabilities: KeyboardCapabilities,
    pub(super) theme: &'a Theme,
}

impl Widget for SceneStrip<'_> {
    fn render(self, area: Rect, buffer: &mut Buffer) {
        if area.is_empty() {
            return;
        }
        let theme = self.theme;
        clear_surface(
            buffer,
            area,
            Style::default().bg(theme.surface).fg(theme.muted),
        );
        // A split gives the strip a second row: a dim rule that ends the
        // tabs, so the pane titles under it read as titles rather than as
        // more tabs. The chips keep the first row, and every hit test is
        // measured against it.
        if area.height > 1 {
            let rule = "\u{2500}".repeat(usize::from(area.width));
            buffer.set_stringn(
                area.x,
                area.bottom() - 1,
                rule,
                usize::from(area.width),
                Style::default().fg(theme.rule).bg(theme.surface),
            );
        }
        let area = Rect::new(area.x, area.y, area.width, 1);
        let mut layout = scene_strip_layout_from(area, self.chips, self.first);
        let returning = self.lifted.map_or(0.0, |tab| tab.progress);
        let mut moving = self
            .slide
            .and_then(|slide| slide.place(&mut layout, returning));
        if let Some(tab) = self.lifted
            && let Some(hit) = layout.hits.get_mut(tab.index)
        {
            *hit = Rect::default();
            moving = None;
        }
        let SceneStripLayout {
            hits,
            before,
            after,
        } = layout;
        // What is off each end, said rather than left to be discovered.
        // The counters sit in the muted colour so they read as chrome
        // beside the chips rather than as another scene.
        let counter = Style::default().fg(theme.muted).bg(theme.surface);
        if before > 0 {
            buffer.set_stringn(area.x, area.y, format!("‹{before}"), 3, counter);
        }
        if after > 0 {
            let text = format!("{after}›");
            let at = area
                .right()
                .saturating_sub(UnicodeWidthStr::width(text.as_str()) as u16);
            buffer.set_stringn(at, area.y, text, 3, counter);
        }
        let mut preceding = None;
        let order = (0..hits.len())
            .filter(|&index| Some(index) != moving)
            .chain(moving);
        for index in order {
            let chip = &self.chips[index];
            let hit = hits[index];
            if hit.is_empty() {
                continue;
            }
            let separator = hit.x.saturating_sub(STRIP_SEPARATOR);
            let adjacent = if moving == Some(index) {
                // A wide character underneath can straddle the left edge.
                let mut cover = hit;
                if hit.x > area.x && buffer[(separator, hit.y)].symbol().width() > 1 {
                    cover.x -= 1;
                    cover.width += 1;
                }
                clear_surface(buffer, cover, counter);
                hits.iter()
                    .any(|other| !other.is_empty() && other.right() == separator)
            } else {
                preceding == Some(separator)
                    || moving.is_some_and(|held| hits[held].right() == separator)
            };
            if adjacent {
                buffer.set_string(separator, hit.y, "│", counter);
            }
            preceding = Some(hit.right());
            let renaming = match self.mode {
                SceneStripMode::Renaming(draft) if chip.current => Some(draft.as_str()),
                _ => None,
            };
            let text = chip_text(index, chip, renaming);
            // Setup and tapes keep their own colour wherever they sit, so a
            // glance at the strip never mistakes them for a scene. A score
            // tab wears the colour of the pane that shows it, the same
            // whichever pane has the caret: filled where it is, dim where
            // it is not. The tab the caret is on always belongs to a pane.
            let own = if chip.prebake.is_some() {
                Some(theme.mini)
            } else if chip.replay {
                Some(theme.replay_colour())
            } else if chip.collab.is_some() || chip.web_compat {
                Some(theme.collab_colour())
            } else {
                None
            };
            let pane = chip.pane.or(chip.current.then_some(0));
            let style = match own.or_else(|| pane.map(|pane| theme.pane_colour(pane))) {
                Some(colour) if chip.current => pane_style(theme, colour, true),
                Some(colour) if pane.is_some() => pane_style(theme, colour, false),
                Some(colour) => Style::default().fg(colour),
                // A pane's colour wins over playing: the `▶` still says it.
                None if chip.playing => Style::default().fg(theme.ok),
                // Quieter than the text under it. A tab nobody is on is
                // somewhere to go, not something to read. The strip sits
                // one row above a pane's own title, which names the scene
                // you are on, so the muted colour keeps the two rows apart.
                None => Style::default().fg(theme.muted),
            };
            // A rename draft may be wider than the chip the hits were
            // measured for; it simply runs on to the right.
            let width = UnicodeWidthStr::width(text.as_str());
            let room = usize::from(area.right().saturating_sub(hit.x));
            buffer.set_stringn(hit.x, hit.y, text, room.min(width), style);
            if chip.errors && width <= room {
                let x = hit.x + (width - TAB_TAIL.len() - 1) as u16;
                buffer[(x, hit.y)].set_style(pane_style(theme, theme.error, chip.current));
            }
            // The number is dimmed so it reads apart from a name that ends
            // in one, as in `1 scene 1`. It follows the one-cell marker.
            if chip.prebake.is_none() && !chip.replay {
                let digits = (index + 1).ilog10() as u16 + 1;
                let number = Rect::new(hit.x + 1, hit.y, digits, 1).intersection(area);
                buffer.set_style(number, style.add_modifier(Modifier::DIM));
            }
        }
        let used = hits
            .iter()
            .filter(|hit| !hit.is_empty())
            .map(|hit| hit.right())
            .max()
            .unwrap_or(area.x);

        // The hint shrinks before it disappears: the full form on a wide
        // terminal, the chords alone on a narrower one.
        use crate::keybinds::BindAction;
        let previous_scene = menu::scene_shortcut_hint(
            self.keybinds,
            self.capabilities,
            BindAction::PreviousScene,
            self.split,
        );
        let next_scene = menu::scene_shortcut_hint(
            self.keybinds,
            self.capabilities,
            BindAction::NextScene,
            self.split,
        );
        let update = self.keybinds.hint(BindAction::Evaluate);
        let close = self.keybinds.hint(BindAction::CloseScene);
        let settings = self.keybinds.hint(BindAction::Settings);
        let hints: Vec<String> = match self.mode {
            SceneStripMode::Renaming(_) => vec!["Enter renames · Esc cancels".to_owned()],
            SceneStripMode::Learning => {
                vec!["hit a pad on your controller · Esc cancels".to_owned()]
            }
            // On a prebake tab the scene chords are the wrong advice:
            // there is nothing here to rename, launch or learn.
            SceneStripMode::Idle
                if self
                    .chips
                    .iter()
                    .any(|chip| chip.current && chip.prebake.is_some()) =>
            {
                let switch = [previous_scene.as_str(), next_scene.as_str()]
                    .into_iter()
                    .filter(|hint| !hint.is_empty())
                    .collect::<Vec<_>>()
                    .join("/");
                let keys = [
                    switch.as_str(),
                    update.as_str(),
                    close.as_str(),
                    settings.as_str(),
                ];
                let row = |labels: [&str; 4]| {
                    keys.into_iter()
                        .zip(labels)
                        .filter(|(key, _)| !key.is_empty())
                        .map(|(key, label)| {
                            if label.is_empty() {
                                key.to_owned()
                            } else {
                                format!("{key} {label}")
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" · ")
                };
                [
                    row(["switch", "applies the prebake", "closes it", "reopens it"]),
                    row(["", "applies", "closes", "reopens"]),
                    row(["", "", "", ""]),
                ]
                .into_iter()
                .filter(|hint| !hint.is_empty())
                .collect()
            }
            // Nothing at rest: the Scene menu holds every scene chord, with
            // its accelerator beside it. What stays here is what the menu
            // cannot say: the modes above, where the keyboard means
            // something it does not otherwise mean.
            SceneStripMode::Idle => Vec::new(),
        };
        let Some(hint) = hints.into_iter().find(|hint| {
            let width = UnicodeWidthStr::width(hint.as_str()) as u16;
            area.right().saturating_sub(width + 1) > used + 2
        }) else {
            return;
        };
        let hint_width = UnicodeWidthStr::width(hint.as_str()) as u16;
        let hint_x = area.right().saturating_sub(hint_width + 1);
        {
            buffer.set_stringn(
                hint_x,
                area.y,
                hint,
                usize::from(hint_width),
                Style::default().fg(match self.mode {
                    SceneStripMode::Idle => theme.muted,
                    _ => theme.warn,
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::*;

    #[test]
    fn a_rewind_scene_chip_uses_a_conhost_safe_marker() {
        let mut chip = strip_chip("score", true);
        chip.rewind = true;
        chip.dirty = true;
        let fancy = {
            let _symbols = crate::terminal::ForceSymbolsForTest::set(true);
            chip_text(0, &chip, None)
        };
        let plain = {
            let _symbols = crate::terminal::ForceSymbolsForTest::set(false);
            chip_text(0, &chip, None)
        };
        assert!(fancy.contains(" ⟲"));
        assert!(fancy.contains(" ●"));
        assert!(plain.contains(" <"));
        assert!(plain.contains(" ·"));
        assert!(!plain.contains('⟲'));
        assert!(!plain.contains('●'));
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(fancy.as_str()),
            unicode_width::UnicodeWidthStr::width(plain.as_str())
        );
    }

    fn strip_chip(name: &str, current: bool) -> SceneChip {
        SceneChip {
            name: name.to_owned(),
            current,
            pane: None,
            playing: false,
            dirty: false,
            rewind: false,
            pad: None,
            errors: false,
            armed: None,
            prebake: None,
            replay: false,
            collab: None,
            web_compat: false,
        }
    }

    /// Sixteen scenes need over two hundred columns, so the strip scrolls,
    /// and it always keeps the current chip on screen.
    #[test]
    fn the_scene_strip_keeps_the_current_chip_on_screen() {
        let area = Rect::new(0, 0, 80, 1);
        for current in 0..16usize {
            let chips: Vec<SceneChip> = (0..16)
                .map(|index| strip_chip(&format!("scene {index}"), index == current))
                .collect();
            let layout = scene_strip_layout(area, &chips);
            assert!(
                !layout.hits[current].is_empty(),
                "chip {current} of 16 fell off the strip"
            );
            assert!(
                layout.hits[current].right() <= area.right(),
                "chip {current} runs past the edge"
            );
            // Everything drawn is inside the area and in order.
            let drawn: Vec<usize> = (0..chips.len())
                .filter(|index| !layout.hits[*index].is_empty())
                .collect();
            assert!(!drawn.is_empty());
            assert!(
                drawn.windows(2).all(|pair| pair[1] == pair[0] + 1),
                "the drawn chips are a run, not a scatter: {drawn:?}"
            );
            assert_eq!(layout.before, drawn[0], "the left counter counts the rest");
            assert_eq!(
                layout.after,
                chips.len() - 1 - drawn[drawn.len() - 1],
                "the right counter counts the rest"
            );
        }
    }

    #[test]
    fn the_scene_strip_draws_chips_where_it_hit_tests_them() {
        let theme = theme();
        let chips = vec![
            SceneChip {
                replay: false,
                prebake: None,
                name: "intro".into(),
                current: false,
                pane: None,
                playing: true,
                dirty: false,
                rewind: false,
                pad: Some("c1/10".into()),
                errors: false,
                armed: None,
                collab: None,
                web_compat: false,
            },
            SceneChip {
                replay: false,
                prebake: None,
                name: "drop".into(),
                current: true,
                pane: None,
                playing: false,
                dirty: true,
                rewind: false,
                pad: None,
                errors: true,
                armed: None,
                collab: None,
                web_compat: false,
            },
        ];
        let area = Rect::new(0, 1, 120, 1);
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Idle,
            slide: None,
            lifted: None,
            split: false,
            capabilities: KeyboardCapabilities::enhanced(),
            theme: &theme,
        }
        .render(area, &mut buffer);
        let hits = scene_strip_hits(area, &chips);
        let read = |rect: Rect| {
            (rect.x..rect.right())
                .filter_map(|x| buffer.cell((x, rect.y)))
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert_eq!(read(hits[0]).trim(), "▶1 intro ♪c1/10");
        assert_eq!(read(hits[1]).trim(), "2 drop ● !");
        let problem = &buffer[(hits[1].right() - 4, area.y)];
        assert_eq!(problem.symbol(), "!");
        assert_eq!(problem.bg, theme.error);
        let dimmed = |x| {
            buffer
                .cell((x, 1))
                .is_some_and(|cell| cell.modifier.contains(Modifier::DIM))
        };
        assert!(
            dimmed(hits[1].x + 1),
            "the number reads apart from the name"
        );
        assert!(!dimmed(hits[1].x + 3), "the name keeps its style");
        assert!(!hits[0].intersects(hits[1]));
        assert_eq!(buffer.cell((hits[1].x, 1)).unwrap().bg, theme.accent);
        // At rest the strip advertises nothing: those chords live in the
        // Scene menu, each with its accelerator beside it.
        let text = text_of(&buffer);
        assert!(!text.contains("^N new"), "{text}");
        assert!(!text.contains("^[/^]"), "{text}");

        let mut renaming = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Renaming("dr".into()),
            slide: None,
            lifted: None,
            split: false,
            capabilities: KeyboardCapabilities::enhanced(),
            theme: &theme,
        }
        .render(area, &mut renaming);
        let text = text_of(&renaming);
        assert!(text.contains("2 dr▏"), "{text}");
        assert!(text.contains("Enter renames"), "{text}");
    }

    /// Draw the strip and say where each chip landed.
    fn drawn(theme: &Theme, chips: &[SceneChip]) -> (Buffer, Vec<Rect>) {
        let area = Rect::new(0, 1, 120, 1);
        (
            draw_strip(theme, chips, area, None),
            scene_strip_hits(area, chips),
        )
    }

    fn draw_strip(
        theme: &Theme,
        chips: &[SceneChip],
        area: Rect,
        slide: Option<TabSlide>,
    ) -> Buffer {
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &crate::keybinds::Keybinds::default(),
            chips,
            mode: &SceneStripMode::Idle,
            slide,
            lifted: None,
            split: true,
            capabilities: KeyboardCapabilities::enhanced(),
            theme,
        }
        .render(area, &mut buffer);
        buffer
    }

    #[test]
    fn a_drag_slides_neighbours_without_moving_their_drop_thresholds() {
        let theme = theme();
        let area = Rect::new(3, 1, 60, 1);
        let chips = [
            strip_chip("A", true),
            strip_chip("lead 音楽", false),
            strip_chip("B", false),
        ];
        let layout = scene_strip_layout(area, &chips);
        let middle = layout.hits[1].x + layout.hits[1].width / 2;
        assert_eq!(layout.drop_index(0, middle - 1), Some(0));
        assert_eq!(layout.drop_index(0, middle), Some(1));
        assert_eq!(layout.drop_index(2, middle + 1), Some(2));
        assert_eq!(layout.drop_index(2, middle), Some(1));

        let slide = TabSlide {
            from: 0,
            previous: 0,
            to: 2,
            progress: 0.0,
            grab_x: Some(layout.hits[2].x),
        };
        let draw = |slide| draw_strip(&theme, &chips, area, Some(slide));
        let name_x = |progress| {
            let row = draw(TabSlide { progress, ..slide });
            assert!(text_of(&row).contains("1 A"));
            row.content
                .iter()
                .position(|cell| cell.symbol() == "l")
                .unwrap()
        };
        assert!(name_x(0.0) > name_x(0.5));
        assert!(name_x(0.5) > name_x(1.0));
        assert_eq!(name_x(1.0), usize::from(layout.hits[0].x + 3 - area.x));
        assert_eq!(
            draw(TabSlide {
                progress: 1.0,
                ..slide
            }),
            draw(TabSlide {
                previous: 2,
                to: 1,
                ..slide
            })
        );
        let x = layout.hits[1].right() - 4;
        let over_wide = draw(TabSlide {
            grab_x: Some(x),
            ..slide
        });
        assert_eq!(over_wide[(x - 1, area.y)].symbol(), " ");
        assert_eq!(over_wide[(x, area.y)].bg, theme.pane_colour(0));
    }

    #[test]
    fn keyboard_moves_slide_the_focused_tab_over_its_neighbour() {
        let theme = theme();
        let area = Rect::new(0, 0, 60, 1);
        let chips = [strip_chip("long name", true), strip_chip("B", false)];
        let draw = |progress| {
            draw_strip(
                &theme,
                &chips,
                area,
                Some(TabSlide {
                    from: 1,
                    previous: 1,
                    to: 0,
                    progress,
                    grab_x: None,
                }),
            )
        };
        let start = text_of(&draw(0.0));
        assert!(start.contains("2 B   │ 1 long name"), "{start}");
        let middle = draw(0.5);
        assert!(text_of(&middle).contains("1 long name"));
        assert_ne!(middle, draw(0.0));
        assert_ne!(middle, draw(1.0));
        assert_eq!(draw(1.0), draw_strip(&theme, &chips, area, None));
    }

    #[test]
    fn a_drag_stays_between_the_overflow_counters() {
        let theme = theme();
        let area = Rect::new(4, 3, 38, 2);
        let chips: Vec<_> = (0..16).map(|i| strip_chip("tab", i == 7)).collect();
        let layout = scene_strip_layout(area, &chips);
        assert!(layout.before > 0 && layout.after > 0);
        let last = chips.len() - layout.after - 1;
        assert_eq!(layout.drop_index(0, area.x), None);
        assert_eq!(layout.drop_index(7, 0), Some(layout.before));
        assert_eq!(layout.drop_index(7, u16::MAX), Some(last));
        let slide = TabSlide {
            from: 7,
            previous: 7,
            to: layout.before,
            progress: 1.0,
            grab_x: Some(0),
        };
        let row = draw_strip(&theme, &chips, area, Some(slide));
        let text = text_of(&row);
        assert!(
            text.starts_with(&format!("‹{}   8 tab", layout.before)),
            "{text}"
        );
        assert!(text.contains(&format!("{}›", layout.after)), "{text}");
        assert_eq!(row[(area.x, area.y + 1)].symbol(), "─");
    }

    /// A pane keeps its colour whichever pane has the caret: the first is the
    /// accent, the second its own. The caret decides only whether the tab is
    /// filled or dim. A tab no pane shows stays muted, on the plain strip.
    #[test]
    fn a_tab_wears_its_panes_colour_whichever_pane_has_the_caret() {
        let theme = theme();
        let dim = |colour| crate::theme::mix(theme.surface, colour, HELD_FILL);
        let (first, second) = (theme.pane_colour(0), theme.pane_colour(1));
        assert_ne!(first, second, "two panes, two colours");

        for caret in [0, 1] {
            let mut left = strip_chip("left", caret == 0);
            left.pane = Some(0);
            let mut right = strip_chip("right", caret == 1);
            right.pane = Some(1);
            let (buffer, hits) = drawn(&theme, &[left, right, strip_chip("away", false)]);
            let cell = |chip: usize| buffer.cell((hits[chip].x, 1)).unwrap();
            for (chip, colour) in [(0, first), (1, second)] {
                if chip == caret {
                    assert_eq!(cell(chip).bg, colour, "the caret's tab is filled");
                } else {
                    assert_eq!(cell(chip).fg, colour, "the other tab keeps its colour");
                    assert_eq!(cell(chip).bg, dim(colour), "on a dim fill");
                }
            }
            assert_eq!(cell(2).fg, theme.muted);
            assert_eq!(cell(2).bg, theme.surface);
        }
    }

    /// A tab that is playing and in a pane keeps the pane's colour: the `▶`
    /// says it plays, so the green is not needed.
    #[test]
    fn a_playing_tab_in_a_pane_keeps_the_panes_colour() {
        let theme = theme();
        let mut playing = strip_chip("playing", false);
        playing.pane = Some(1);
        playing.playing = true;
        let (buffer, hits) = drawn(&theme, &[strip_chip("now", true), playing]);
        assert_eq!(
            buffer.cell((hits[1].x, 1)).unwrap().fg,
            theme.pane_colour(1),
            "the pane's colour beats the playing green"
        );
    }

    /// A pane's title wears what its tab on the strip wears, filled or dim,
    /// so the two point at each other.
    #[test]
    fn a_pane_title_matches_its_tab() {
        let theme = theme();
        for (pane, focused) in [(0, true), (0, false), (1, true), (1, false)] {
            let mut tab = strip_chip("scene", focused);
            tab.pane = Some(pane);
            let (strip, hits) = drawn(&theme, &[tab]);
            let area = Rect::new(0, 1, 120, 1);
            let mut title = Buffer::empty(area);
            PaneTitle {
                index: pane,
                hidden: 0,
                text_width: area.width,
                row_grip_strength: 0.0,
                name: "scene",
                dirty: false,
                playing: false,
                focused,
                prebake: false,
                replay: false,
                theme: &theme,
            }
            .render(area, &mut title);

            let tab = strip.cell((hits[0].x, 1)).unwrap();
            let title = title.cell((area.x, 1)).unwrap();
            assert_eq!(
                (title.fg, title.bg),
                (tab.fg, tab.bg),
                "pane {pane}, caret {focused}"
            );
        }
    }
    #[cfg(test)]
    mod scene_separator_tests {
        use super::*;

        #[test]
        fn scene_markers_are_separated_without_moving_clicks_into_the_gap() {
            let chips: Vec<_> = ["intro", "breakdown"]
                .into_iter()
                .enumerate()
                .map(|(index, name)| SceneChip {
                    name: name.into(),
                    current: index == 1,
                    pane: None,
                    playing: index == 0,
                    dirty: true,
                    errors: true,
                    rewind: false,
                    pad: None,
                    armed: None,
                    prebake: None,
                    replay: false,
                    collab: None,
                    web_compat: false,
                })
                .collect();
            let theme = Theme::built_in_default();
            let area = Rect::new(3, 2, 80, 1);
            let mut buffer = Buffer::empty(area);
            SceneStrip {
                first: None,
                keybinds: &crate::keybinds::Keybinds::default(),
                chips: &chips,
                mode: &SceneStripMode::Idle,
                slide: None,
                lifted: None,
                split: false,
                capabilities: KeyboardCapabilities::enhanced(),
                theme: &theme,
            }
            .render(area, &mut buffer);
            let hits = scene_strip_hits(area, &chips);
            let separator = (hits[0].right(), area.y);
            assert_eq!(hits[1].x, separator.0 + 1);
            let cell = buffer.cell(separator).expect("separator cell");
            assert_eq!(cell.symbol(), "│");
            assert_eq!(cell.fg, theme.muted);
            assert!(!hits.iter().any(|hit| hit.contains(separator.into())));
            for (index, hit) in hits.iter().enumerate() {
                for x in hit.x..hit.right() {
                    assert_eq!(
                        hits.iter()
                            .position(|rect| rect.contains((x, area.y).into())),
                        Some(index)
                    );
                }
            }
        }
    }
    /// A prebake chip says what it is, wears no number, and takes its own
    /// colour - and the strip still draws chips where it hit-tests them.
    #[test]
    fn a_prebake_chip_is_marked_numberless_and_in_its_own_colour() {
        let theme = theme();
        let chips = vec![
            SceneChip {
                replay: false,
                prebake: None,
                name: "intro".into(),
                current: false,
                pane: None,
                playing: true,
                dirty: false,
                rewind: false,
                pad: None,
                errors: false,
                armed: None,
                collab: None,
                web_compat: false,
            },
            SceneChip {
                replay: false,
                prebake: Some(PrebakeScope::Global),
                name: PrebakeScope::Global.tab_name(),
                current: false,
                pane: None,
                playing: false,
                dirty: true,
                rewind: false,
                pad: None,
                errors: false,
                armed: None,
                collab: None,
                web_compat: false,
            },
            SceneChip {
                replay: false,
                prebake: Some(PrebakeScope::Local),
                name: PrebakeScope::Local.tab_name(),
                current: true,
                pane: None,
                playing: false,
                dirty: false,
                rewind: false,
                pad: None,
                errors: false,
                armed: None,
                collab: None,
                web_compat: false,
            },
        ];
        let area = Rect::new(0, 1, 120, 1);
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Idle,
            slide: None,
            lifted: None,
            split: false,
            capabilities: KeyboardCapabilities::enhanced(),
            theme: &theme,
        }
        .render(area, &mut buffer);

        let hits = scene_strip_hits(area, &chips);
        let read = |rect: Rect| {
            (rect.x..rect.right())
                .filter_map(|x| buffer.cell((x, rect.y)))
                .map(|cell| cell.symbol())
                .collect::<String>()
        };
        assert_eq!(read(hits[0]).trim(), "▶1 intro");
        assert_eq!(read(hits[1]).trim(), "⚙ prebake (global) ●");
        assert_eq!(read(hits[2]).trim(), "⚙ prebake (local)");
        assert!(!hits[1].intersects(hits[2]), "the chips overlap");
        assert_eq!(
            buffer.cell((hits[1].x, 1)).unwrap().fg,
            theme.mini,
            "a prebake chip is not in its own colour"
        );
        assert_eq!(buffer.cell((hits[2].x, 1)).unwrap().bg, theme.mini);

        let text = text_of(&buffer);
        assert!(text.contains("^Enter applies"), "{text}");
    }

    #[test]
    fn prebake_strip_uses_active_update_close_and_settings_bindings() {
        use crate::keybinds::{BindAction, KeyCombo, Keybinds};
        let theme = Theme::built_in_default();
        let chips = [SceneChip {
            replay: false,
            prebake: Some(PrebakeScope::Local),
            name: "prebake".into(),
            current: true,
            pane: None,
            playing: false,
            dirty: false,
            rewind: false,
            pad: None,
            errors: false,
            armed: None,
            collab: None,
            web_compat: false,
        }];
        let mut bindings = Keybinds::default();
        for (action, chord) in [
            (BindAction::Evaluate, "f2"),
            (BindAction::CloseScene, "f3"),
            (BindAction::Settings, "f4"),
        ] {
            bindings.learn(action, KeyCombo::parse(chord));
        }
        let area = Rect::new(0, 0, 200, 1);
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &bindings,
            chips: &chips,
            mode: &SceneStripMode::Idle,
            slide: None,
            lifted: None,
            split: false,
            capabilities: KeyboardCapabilities::enhanced(),
            theme: &theme,
        }
        .render(area, &mut buffer);
        let text = buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(text.contains("F2 applies"), "{text}");
        assert!(text.contains("F3 closes"), "{text}");
        assert!(text.contains("F4 reopens"), "{text}");
        for retired in ["^S", "^W", "^B"] {
            assert!(!text.contains(retired), "{text}");
        }

        for action in [
            BindAction::PreviousScene,
            BindAction::NextScene,
            BindAction::Evaluate,
            BindAction::CloseScene,
            BindAction::Settings,
        ] {
            bindings.unbind(action);
        }
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &bindings,
            chips: &chips,
            mode: &SceneStripMode::Idle,
            slide: None,
            lifted: None,
            split: false,
            capabilities: KeyboardCapabilities::enhanced(),
            theme: &theme,
        }
        .render(area, &mut buffer);
        let text = buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        for absent in ["switch", "applies", "closes", "reopens", "/", " · "] {
            assert!(
                !text.contains(absent),
                "unbound action advertised in {text}"
            );
        }
    }

    #[test]
    fn collab_and_web_compat_tabs_use_theme_aware_collab_colour_and_badges() {
        for name in Theme::available_names() {
            if let Some(theme) = Theme::built_in(&name) {
                let colour = theme.collab_colour();
                assert_ne!(
                    colour, theme.background,
                    "collab colour must contrast with background in theme {name}"
                );
            }
        }

        let theme = Theme::built_in_default();
        let chips = vec![
            SceneChip {
                collab: Some(crate::view::CollabChip {
                    target: "strudel".into(),
                    people: 2,
                    connected: true,
                }),
                web_compat: true,
                ..strip_chip("jam", true)
            },
            SceneChip {
                collab: None,
                web_compat: true,
                ..strip_chip("portable", false)
            },
        ];
        let area = Rect::new(0, 0, 120, 1);
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            first: None,
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Idle,
            slide: None,
            lifted: None,
            split: false,
            capabilities: KeyboardCapabilities::enhanced(),
            theme: &theme,
        }
        .render(area, &mut buffer);

        let hits = scene_strip_hits(area, &chips);
        let text = text_of(&buffer);
        assert!(
            text.contains("jam · strudel ◆2"),
            "expected target and room badge in {text}"
        );
        assert!(text.contains("WEB"), "expected WEB badge in {text}");
        assert_eq!(
            buffer.cell((hits[0].x, 0)).expect("collab tab cell").bg,
            theme.collab_colour(),
            "active collab tab should fill with theme.collab_colour()"
        );
        assert_eq!(
            buffer.cell((hits[1].x, 0)).expect("web compat tab cell").fg,
            theme.collab_colour(),
            "inactive web-compat tab should use theme.collab_colour()"
        );
    }
}
