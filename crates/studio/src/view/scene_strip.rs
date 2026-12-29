use super::*;

/// How many chips are off each end of the strip, and where the ones on it
/// land. Rendering and hit-testing both read this, so a chip is clickable
/// exactly where it is drawn.
pub struct SceneStripLayout {
    pub hits: Vec<Rect>,
    /// Chips before the first one drawn, and after the last.
    pub before: usize,
    pub after: usize,
}

/// Columns kept at each end for the `‹2` and `3›` counters.
const STRIP_MARKER: u16 = 3;

/// One dim separator cell between adjacent chips.
const STRIP_SEPARATOR: u16 = 1;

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
/// A chip is `▶1 name ♪c1/10 ●` with a space of padding either side.
///
/// Sixteen scenes need over two hundred columns, so on any ordinary
/// terminal the strip cannot show them all. It scrolls rather than
/// clipping, and what it scrolls to is the chip you are on: the whole
/// point of the strip is to say which scene is lit, and a lit chip that
/// has fallen off the end says nothing.
///
/// The window is derived from the chips themselves rather than kept as
/// state, so there is nothing to invalidate when a scene is added, closed
/// or renamed - and a rename that grows a chip cannot leave the strip
/// scrolled somewhere stale.
pub fn scene_strip_layout(area: Rect, chips: &[SceneChip]) -> SceneStripLayout {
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
            if x.saturating_add(*width) > area.right().saturating_sub(right) {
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
    let mut first = 0usize;
    loop {
        let left = if first == 0 { 0 } else { STRIP_MARKER };
        let (hits, last) = seat(first, left, STRIP_MARKER);
        let seated_all = last + 1 == chips.len() && !hits[chips.len() - 1].is_empty();
        if !hits[current].is_empty() || first >= current {
            let right = if seated_all { 0 } else { STRIP_MARKER };
            // Re-seat without reserving the right marker when nothing is
            // after the last chip, so the final chip is not dropped to
            // make room for a counter of zero.
            let (hits, last) = if seated_all {
                (hits, last)
            } else {
                seat(first, left, right)
            };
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
    let errors = if chip.errors { " ✗" } else { "" };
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
    format!("{marker}{number} {name}{badge}{rewind}{pad}{dirty}{errors}{armed} ")
}

/// The scene strip: one chip per scene, the current one lit, the sounding
/// one marked, and the chords that drive it at the right.
pub(super) struct SceneStrip<'a> {
    pub keybinds: &'a crate::keybinds::Keybinds,
    pub(super) chips: &'a [SceneChip],
    pub(super) mode: &'a SceneStripMode,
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
        let SceneStripLayout {
            hits,
            before,
            after,
        } = scene_strip_layout(area, self.chips);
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
        let mut preceding_chip = false;
        for (index, (chip, hit)) in self.chips.iter().zip(&hits).enumerate() {
            if hit.is_empty() {
                continue;
            }
            if preceding_chip {
                buffer.set_string(hit.x - STRIP_SEPARATOR, hit.y, "│", counter);
            }
            preceding_chip = true;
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
            let width = UnicodeWidthStr::width(text.as_str()) as u16;
            buffer.set_stringn(
                hit.x,
                hit.y,
                text,
                usize::from(area.right().saturating_sub(hit.x).min(width)),
                style,
            );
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
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Idle,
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
        assert_eq!(read(hits[1]).trim(), "2 drop ● ✗");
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
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Renaming("dr".into()),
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
        let mut buffer = Buffer::empty(area);
        SceneStrip {
            keybinds: &crate::keybinds::Keybinds::default(),
            chips,
            mode: &SceneStripMode::Idle,
            split: true,
            capabilities: KeyboardCapabilities::enhanced(),
            theme,
        }
        .render(area, &mut buffer);
        (buffer, scene_strip_hits(area, chips))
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
                keybinds: &crate::keybinds::Keybinds::default(),
                chips: &chips,
                mode: &SceneStripMode::Idle,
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
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Idle,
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
            keybinds: &bindings,
            chips: &chips,
            mode: &SceneStripMode::Idle,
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
            keybinds: &bindings,
            chips: &chips,
            mode: &SceneStripMode::Idle,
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
            keybinds: &crate::keybinds::Keybinds::default(),
            chips: &chips,
            mode: &SceneStripMode::Idle,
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
